mod components;
mod edit;
pub mod file;
pub mod node;
pub mod patch;
mod session;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;

use sha2::{Digest, Sha256};
use vello_gpu::kurbo::{Affine, Point, Rect, Vec2};

pub use edit::{DEEPEST, Fragment};
pub use node::*;
pub use session::Session;

/// A problem worth telling the user or an agent about, in plain words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem(pub String);

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Problem {}

pub fn problem<T>(message: impl Into<String>) -> Result<T, Problem> {
    Err(Problem(message.into()))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Asset {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// A whole design. Cloning is cheap: nodes and images are shared until changed.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    key: u64,
    pub pages: Vec<NodeId>,
    nodes: HashMap<NodeId, Arc<Node>>,
    next_id: u32,
    pub colors: BTreeMap<String, Color>,
    pub text_styles: BTreeMap<String, TextStyle>,
    pub assets: BTreeMap<String, Arc<Asset>>,
    /// Where the prototype begins.
    pub start: Option<NodeId>,
}

impl Default for Document {
    fn default() -> Self {
        let mut document = Self::blank();
        document.add_page("Page 1");
        document
    }
}

impl Document {
    /// Without even a page; a baseline to compare or load into.
    pub(crate) fn blank() -> Self {
        Self {
            key: RandomState::new().hash_one(0),
            pages: Vec::new(),
            nodes: HashMap::new(),
            next_id: 1,
            colors: BTreeMap::new(),
            text_styles: BTreeMap::new(),
            assets: BTreeMap::new(),
            start: None,
        }
    }

    /// Equality that skips shared nodes, so it stays quick on large documents.
    fn same(&self, other: &Self) -> bool {
        self.nodes.len() == other.nodes.len()
            && self.nodes.iter().all(|(id, node)| {
                other
                    .nodes
                    .get(id)
                    .is_some_and(|o| Arc::ptr_eq(node, o) || node == o)
            })
            && self.pages == other.pages
            && self.start == other.start
            && self.colors == other.colors
            && self.text_styles == other.text_styles
            && self.assets.len() == other.assets.len()
    }

    /// Nodes that were added, removed or changed since `before`.
    pub fn differing(&self, before: &Self) -> Vec<NodeId> {
        let gone = before
            .nodes
            .keys()
            .filter(|id| !self.nodes.contains_key(id));
        self.nodes
            .iter()
            .filter(|(id, node)| {
                !before
                    .nodes
                    .get(id)
                    .is_some_and(|old| Arc::ptr_eq(node, old) || **node == *old)
            })
            .map(|(id, _)| id)
            .chain(gone)
            .copied()
            .collect()
    }

    /// Whether a node and all it holds are untouched since `before`.
    pub fn looks_same(&self, before: &Self, id: NodeId) -> bool {
        let kept = |id: &NodeId| match (self.nodes.get(id), before.nodes.get(id)) {
            (Some(node), Some(old)) => Arc::ptr_eq(node, old),
            _ => false,
        };
        self.colors == before.colors
            && self.text_styles == before.text_styles
            && self.subtree(id).iter().all(kept)
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id).map(AsRef::as_ref)
    }

    pub fn get(&self, id: NodeId) -> Result<&Node, Problem> {
        self.node(id)
            .ok_or_else(|| Problem(format!("there is no node with id {id}")))
    }

    pub fn ids(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.nodes.keys().copied()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Direct access that skips override tracking. Only layout and syncing should need it.
    pub(crate) fn raw(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes.get_mut(&id).map(Arc::make_mut)
    }

    pub(crate) const fn fresh_id(&mut self) -> NodeId {
        let id = NodeId(self.next_id);
        self.next_id += 1;
        id
    }

    pub(crate) fn put(&mut self, node: Node) {
        self.nodes.insert(node.id, Arc::new(node));
    }

    pub(crate) fn drop_node(&mut self, id: NodeId) {
        self.nodes.remove(&id);
    }

    pub fn add_page(&mut self, name: &str) -> NodeId {
        let id = self.fresh_id();
        self.put(Node {
            id,
            fills: vec![Paint::Solid {
                color: Color([30, 30, 32, 255]),
            }],
            width: 0.0,
            height: 0.0,
            name: name.to_owned(),
            ..Node::new(Kind::Page)
        });
        self.pages.push(id);
        id
    }

    /// The node and everything inside it, parents before children.
    pub fn subtree(&self, id: NodeId) -> Vec<NodeId> {
        let mut found = Vec::new();
        let mut waiting = vec![id];
        while let Some(id) = waiting.pop() {
            if let Some(node) = self.node(id) {
                found.push(id);
                waiting.extend(node.children.iter().rev());
            }
        }
        found
    }

    pub(crate) fn shared_subtree(&self, id: NodeId) -> Vec<Arc<Node>> {
        self.subtree(id)
            .iter()
            .filter_map(|id| self.nodes.get(id))
            .map(Arc::clone)
            .collect()
    }

    /// Parents from the closest one up to the page.
    pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = &Node> + '_ {
        let up = |node: &Node| node.parent.and_then(|p| self.node(p));
        std::iter::successors(self.node(id).and_then(up), move |node| up(node))
    }

    /// What sits on a page, with sections replaced by what they hold.
    pub fn on_page(&self, page: NodeId) -> Vec<NodeId> {
        let children = self.node(page).map(|page| page.children.as_slice());
        children
            .unwrap_or_default()
            .iter()
            .flat_map(|id| match self.node(*id) {
                Some(node) if node.kind == Kind::Section => self.on_page(*id),
                _ => vec![*id],
            })
            .collect()
    }

    pub fn page_of(&self, id: NodeId) -> Option<NodeId> {
        let node = self.node(id)?;
        if node.kind == Kind::Page {
            return Some(id);
        }
        self.ancestors(id).last().map(|page| page.id)
    }

    pub fn contains(&self, outer: NodeId, inner: NodeId) -> bool {
        outer == inner || self.ancestors(inner).any(|node| node.id == outer)
    }

    /// The outermost instance this node belongs to, if any.
    pub fn owning_instance(&self, id: NodeId) -> Option<NodeId> {
        self.node(id)?.source?;
        self.ancestors(id)
            .filter(|node| node.kind == Kind::Instance)
            .last()
            .map(|node| node.id)
    }

    pub fn world(&self, id: NodeId) -> Affine {
        let Some(node) = self.node(id) else {
            return Affine::IDENTITY;
        };
        self.ancestors(id)
            .fold(local(node), |inner, parent| local(parent) * inner)
    }

    /// The upright box around a node on its page.
    pub fn bounds(&self, id: NodeId) -> Option<Rect> {
        let node = self.node(id)?;
        Some(
            self.world(id)
                .transform_rect_bbox(Rect::new(0.0, 0.0, node.width, node.height)),
        )
    }

    pub fn bounds_of(&self, ids: &[NodeId]) -> Option<Rect> {
        ids.iter()
            .filter_map(|id| self.bounds(*id))
            .reduce(|a, b| a.union(b))
    }

    pub fn color(&self, paint: &Paint) -> Option<Color> {
        match paint {
            Paint::Solid { color } => Some(*color),
            Paint::Saved { name } => Some(self.colors.get(name).copied().unwrap_or(Color::BLACK)),
            _ => None,
        }
    }

    pub fn text_style<'a>(&'a self, text: &'a Text) -> &'a TextStyle {
        text.saved_style
            .as_ref()
            .and_then(|name| self.text_styles.get(name))
            .unwrap_or(&text.style)
    }

    pub fn add_asset(&mut self, bytes: Vec<u8>) -> Result<String, Problem> {
        const LARGEST: u32 = 8192;
        let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .map_err(|e| Problem(format!("can't read the image: {e}")))?;
        let (width, height) = reader.into_dimensions().map_err(|e| {
            Problem(format!(
                "can't read the image, expected PNG, JPEG, WebP or GIF: {e}"
            ))
        })?;
        if width == 0 || height == 0 || width > LARGEST || height > LARGEST {
            return problem(format!(
                "the image is {width}x{height}, the largest supported side is {LARGEST}"
            ));
        }
        let hash = fingerprint(&bytes);
        self.assets.entry(hash.clone()).or_insert_with(|| {
            Arc::new(Asset {
                bytes,
                width,
                height,
            })
        });
        Ok(hash)
    }
}

/// Short name for some bytes, unique in practice.
pub(crate) fn fingerprint(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let start = digest.iter().take(16);
    format!(
        "{:032x}",
        start.fold(0_u128, |all, byte| (all << 8) | u128::from(*byte))
    )
}

/// From a node's own coordinates to its parent's.
pub fn local(node: &Node) -> Affine {
    let shift = Affine::translate(Vec2::new(node.x, node.y));
    if node.rotation == 0.0 {
        return shift;
    }
    let center = Point::new(node.width / 2.0, node.height / 2.0);
    shift * Affine::rotate_about(node.rotation.to_radians(), center)
}
