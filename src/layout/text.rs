use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use parley::{
    Alignment, AlignmentOptions, FontContext, FontFamily, FontStyle, FontWeight, Layout,
    LayoutContext, LineHeight, StyleProperty,
};

use crate::document::{Decoration, Node, NodeId, TextAlign, TextStyle};
use crate::geometry::Silhouette;

pub static INTER: &[u8] = include_bytes!("../../assets/fonts/InterVariable.ttf");

const REMEMBERED: usize = 20_000;

/// Shapes text and remembers the results, since the same labels are drawn every frame.
pub struct TextEngine {
    fonts: FontContext,
    context: LayoutContext<()>,
    shaped: HashMap<u64, Arc<Layout<()>>>,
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
    ) -> Arc<Layout<()>> {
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
        let layout = Arc::new(layout);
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
