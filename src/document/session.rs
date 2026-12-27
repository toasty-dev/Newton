use std::sync::Arc;

use super::{Document, Problem};
use crate::layout::text::TextEngine;

const HISTORY: usize = 200;

/// An open document with its undo history. Every change, by hand or by an agent, goes through
/// [`Session::edit`].
#[derive(Debug)]
pub struct Session {
    document: Arc<Document>,
    undo: Vec<Arc<Document>>,
    redo: Vec<Arc<Document>>,
    /// Edits sharing a key, such as one drag, collapse into a single undo step.
    merging: Option<String>,
    revision: u64,
    pub text: TextEngine,
}

impl Session {
    pub fn new(document: Document) -> Self {
        let mut session = Self {
            document: Arc::new(document),
            undo: Vec::new(),
            redo: Vec::new(),
            merging: None,
            revision: 0,
            text: TextEngine::new(),
        };
        // Files from elsewhere may have been laid out with fonts this machine lacks.
        let mut settled = (*session.document).clone();
        settled.settle(&Document::blank(), &mut session.text);
        session.document = Arc::new(settled);
        session
    }

    pub const fn document(&self) -> &Arc<Document> {
        &self.document
    }

    /// Goes up with every visible change, so views know when to redraw or save.
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Applies a change completely or not at all, as one undo step.
    pub fn edit<T>(
        &mut self,
        change: impl FnOnce(&mut Document) -> Result<T, Problem>,
    ) -> Result<T, Problem> {
        self.merging = None;
        self.apply(change, true)
    }

    /// Like [`Session::edit`], but repeated edits with the same key stay one undo step.
    pub fn edit_merged<T>(
        &mut self,
        key: &str,
        change: impl FnOnce(&mut Document) -> Result<T, Problem>,
    ) -> Result<T, Problem> {
        let first = self.merging.as_deref() != Some(key);
        let result = self.apply(change, first);
        if result.is_ok() {
            self.merging = Some(key.to_owned());
        }
        result
    }

    /// Ends a merged edit, so the next one with the same key starts a new undo step.
    pub fn end_merge(&mut self) {
        self.merging = None;
    }

    fn apply<T>(
        &mut self,
        change: impl FnOnce(&mut Document) -> Result<T, Problem>,
        remember: bool,
    ) -> Result<T, Problem> {
        let mut next = (*self.document).clone();
        let result = change(&mut next)?;
        next.settle(&self.document, &mut self.text);
        if next.same(&self.document) {
            return Ok(result);
        }
        let before = std::mem::replace(&mut self.document, Arc::new(next));
        if remember {
            self.undo.push(before);
            if self.undo.len() > HISTORY {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.revision += 1;
        Ok(result)
    }

    pub const fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub const fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        self.merging = None;
        let Some(before) = self.undo.pop() else {
            return false;
        };
        self.redo
            .push(std::mem::replace(&mut self.document, before));
        self.revision += 1;
        true
    }

    pub fn redo(&mut self) -> bool {
        self.merging = None;
        let Some(after) = self.redo.pop() else {
            return false;
        };
        self.undo.push(std::mem::replace(&mut self.document, after));
        self.revision += 1;
        true
    }
}
