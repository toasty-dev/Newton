use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::document::file::{self, Lock};
use crate::document::{Document, NodeId, Problem, Session, problem};

/// The document being worked on, by hand in the app or by an agent. Both go through this.
#[derive(Debug)]
pub struct Workspace {
    pub session: Session,
    pub path: Option<PathBuf>,
    pub page: NodeId,
    pub selection: Vec<NodeId>,
    saved: Arc<Document>,
    lock: Option<Lock>,
}

impl Workspace {
    pub fn new(document: Document) -> Self {
        let session = Session::new(document);
        Self {
            page: session.document().pages[0],
            saved: Arc::clone(session.document()),
            session,
            path: None,
            selection: Vec::new(),
            lock: None,
        }
    }

    pub fn open(path: &Path) -> Result<Self, Problem> {
        let Some(lock) = Lock::take(path)? else {
            return problem(format!("{} is already open somewhere else", path.display()));
        };
        let mut workspace = Self::new(file::load(path)?);
        workspace.path = Some(path.to_owned());
        workspace.lock = Some(lock);
        Ok(workspace)
    }

    pub fn is_saved(&self) -> bool {
        Arc::ptr_eq(&self.saved, self.session.document())
    }

    /// Notes that a copy written in the background reached the file.
    pub fn mark_saved(&mut self, written: Arc<Document>) {
        self.saved = written;
    }

    pub fn save(&mut self) -> Result<(), Problem> {
        let Some(path) = self.path.clone() else {
            return problem("this document has no file yet");
        };
        if self.is_saved() {
            return Ok(());
        }
        file::save(self.session.document(), &path)?;
        self.saved = Arc::clone(self.session.document());
        Ok(())
    }

    pub fn save_as(&mut self, path: &Path) -> Result<(), Problem> {
        let own = self.path.as_deref() == Some(path);
        let lock = if own { None } else { Some(Lock::take(path)?) };
        if matches!(lock, Some(None)) {
            return problem(format!("{} is open somewhere else", path.display()));
        }
        file::save(self.session.document(), path)?;
        if let Some(lock) = lock {
            self.lock = lock;
        }
        self.path = Some(path.to_owned());
        self.saved = Arc::clone(self.session.document());
        Ok(())
    }

    pub fn name(&self) -> String {
        self.path
            .as_ref()
            .and_then(|path| path.file_stem())
            .map_or_else(
                || "Untitled".to_owned(),
                |stem| stem.to_string_lossy().into_owned(),
            )
    }

    /// Drops references to nodes and pages that an edit or undo removed.
    pub fn tidy(&mut self) {
        let document = self.session.document();
        self.selection.retain(|id| document.node(*id).is_some());
        if document.node(self.page).is_none() {
            self.page = document.pages[0];
        }
    }
}
