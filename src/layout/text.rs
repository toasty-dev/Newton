use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use parley::{
    Alignment, AlignmentOptions, FontContext, FontData, FontFamily, FontStyle, FontWeight, Layout,
    LayoutContext, LineHeight, PositionedLayoutItem, StyleProperty,
};
use skrifa::{FontRef, MetadataProvider};
use vello_gpu::kurbo::Rect;

use crate::document::{Decoration, Node, NodeId, TextAlign, TextStyle};
use crate::geometry::{Silhouette, decorations};

pub static INTER: &[u8] = include_bytes!("../../assets/fonts/InterVariable.ttf");

const REMEMBERED: usize = 20_000;

/// Shaped text, with what drawing it needs worked out once.
pub struct Shaped {
    layout: Layout<()>,
    runs: OnceLock<Vec<Run>>,
}

/// Letters of one line that share a font.
pub struct Run {
    pub font: FontData,
    pub size: f32,
    pub coords: Vec<i16>,
    /// Tangent of a slant the font itself doesn't have.
    pub slant: Option<f64>,
    pub letters: Vec<Letter>,
    pub bars: Vec<Rect>,
    /// The box around every letter's starting point and advance.
    pub area: Rect,
}

#[derive(Clone, Copy)]
pub struct Letter {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
}

impl Deref for Shaped {
    type Target = Layout<()>;

    fn deref(&self) -> &Layout<()> {
        &self.layout
    }
}

impl Shaped {
    /// Everything that leaves ink. Text can be mostly spaces, and those cost as much to draw as
    /// letters do.
    pub fn runs(&self) -> &[Run] {
        self.runs.get_or_init(|| {
            self.layout
                .lines()
                .flat_map(|line| line.items().filter_map(run).collect::<Vec<_>>())
                .collect()
        })
    }
}

fn run(item: PositionedLayoutItem<'_, ()>) -> Option<Run> {
    let PositionedLayoutItem::GlyphRun(glyphs) = item else {
        return None;
    };
    let run = glyphs.run();
    let font = run.font();
    let space = FontRef::from_index(font.data.as_ref(), font.index)
        .ok()
        .and_then(|face| face.charmap().map(' '))
        .map(skrifa::GlyphId::to_u32);
    let letters: Vec<Letter> = glyphs
        .positioned_glyphs()
        .filter(|glyph| Some(glyph.id) != space)
        .map(|glyph| Letter {
            id: glyph.id,
            x: glyph.x,
            y: glyph.y,
            advance: glyph.advance,
        })
        .collect();
    let bars = decorations(&glyphs);
    let area = letters
        .iter()
        .map(|letter| {
            let (x, y) = (f64::from(letter.x), f64::from(letter.y));
            Rect::from_points((x, y), (x + f64::from(letter.advance), y))
        })
        .chain(bars.iter().copied())
        .reduce(|a, b| a.union(b))?;
    Some(Run {
        font: font.clone(),
        size: run.font_size(),
        coords: run
            .normalized_coords()
            .iter()
            .map(|c| c.to_bits())
            .collect(),
        slant: run
            .synthesis()
            .skew()
            .map(|angle| f64::from(angle).to_radians().tan()),
        letters,
        bars,
        area,
    })
}

/// Shapes text and remembers the results, since the same labels are drawn every frame.
pub struct TextEngine {
    fonts: FontContext,
    context: LayoutContext<()>,
    shaped: HashMap<u64, Arc<Shaped>>,
    families: Vec<String>,
    /// Boolean shapes already worked out, with the exact nodes they came from.
    pub(crate) booleans: HashMap<NodeId, (Vec<Arc<Node>>, Silhouette)>,
}

impl std::fmt::Debug for TextEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextEngine").finish_non_exhaustive()
    }
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TextEngine {
    pub fn new() -> Self {
        let mut fonts = FontContext::new();
        // Bundled so designs look the same on machines without Inter.
        fonts.collection.register_fonts(INTER.to_vec().into(), None);
        let mut families: Vec<String> =
            fonts.collection.family_names().map(str::to_owned).collect();
        if !families.iter().any(|f| f == "Inter") {
            families.push("Inter".to_owned());
        }
        families.sort_by_key(|name| name.to_lowercase());
        families.dedup();
        Self {
            fonts,
            context: LayoutContext::new(),
            shaped: HashMap::new(),
            families,
            booleans: HashMap::new(),
        }
    }

    pub fn families(&self) -> &[String] {
        &self.families
    }

    pub fn shape(
        &mut self,
        content: &str,
        style: &TextStyle,
        align: TextAlign,
        width: Option<f32>,
    ) -> Arc<Shaped> {
        let mut hasher = DefaultHasher::new();
        (content, &style.family, style.weight, style.italic).hash(&mut hasher);
        (style.size.to_bits(), style.line_height.to_bits()).hash(&mut hasher);
        (style.letter_spacing.to_bits(), width.map(f32::to_bits)).hash(&mut hasher);
        (style.decoration as u8, align as u8).hash(&mut hasher);
        let key = hasher.finish();
        if let Some(found) = self.shaped.get(&key) {
            return Arc::clone(found);
        }
        let mut builder = self
            .context
            .ranged_builder(&mut self.fonts, content, 1.0, false);
        let family = format!(
            "\"{}\", Inter, sans-serif",
            style.family.replace(['"', '\\'], "")
        );
        builder.push_default(FontFamily::from(family.as_str()));
        builder.push_default(StyleProperty::FontSize(style.size.max(1.0) as f32));
        builder.push_default(FontWeight::new(f32::from(style.weight)));
        if style.italic {
            builder.push_default(StyleProperty::FontStyle(FontStyle::Italic));
        }
        builder.push_default(LineHeight::FontSizeRelative(style.line_height as f32));
        builder.push_default(StyleProperty::LetterSpacing(style.letter_spacing as f32));
        match style.decoration {
            Decoration::None => {}
            Decoration::Underline => builder.push_default(StyleProperty::Underline(true)),
            Decoration::Strikethrough => builder.push_default(StyleProperty::Strikethrough(true)),
        }
        let mut layout = builder.build(content);
        layout.set_alignment(
            match align {
                TextAlign::Left => Alignment::Left,
                TextAlign::Center => Alignment::Center,
                TextAlign::Right => Alignment::Right,
                TextAlign::Justify => Alignment::Justify,
            },
            AlignmentOptions::default(),
        );
        layout.break_all_lines(width);
        let layout = Arc::new(Shaped {
            layout,
            runs: OnceLock::new(),
        });
        if self.shaped.len() >= REMEMBERED {
            self.shaped.clear();
        }
        self.shaped.insert(key, Arc::clone(&layout));
        layout
    }

    /// Size of the text, wrapped when a width is given. Rounded up so it never wraps early.
    pub fn measure(&mut self, content: &str, style: &TextStyle, width: Option<f64>) -> (f64, f64) {
        let shown = if content.is_empty() { " " } else { content };
        let layout = self.shape(shown, style, TextAlign::Left, width.map(|w| w as f32));
        (
            f64::from(layout.width()).ceil(),
            f64::from(layout.height()).ceil(),
        )
    }
}
