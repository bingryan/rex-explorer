use std::path::Path;

use uuid::Uuid;

use crate::error::{Error, Result};
use crate::{Project, Repository, Session};

/// Persistence boundary for the registry. The storage crate implements this
/// over SQLite; tests use in-memory stores.
pub trait ProjectStore: Send + Sync {
    fn insert(&self, p: &Project) -> Result<()>;
    fn get(&self, id: Uuid) -> Result<Option<Project>>;
    fn get_by_path(&self, path: &Path) -> Result<Option<Project>>;
    fn list(&self) -> Result<Vec<Project>>;
    fn update(&self, p: &Project) -> Result<()>;
    fn remove(&self, id: Uuid) -> Result<()>;

    fn repositories_for(&self, _project_id: Uuid) -> Result<Vec<Repository>> {
        Ok(Vec::new())
    }
    fn add_repository(&self, _project_id: Uuid, repository: &Repository) -> Result<Repository> {
        Ok(repository.clone())
    }
    fn remove_repository(&self, _project_id: Uuid, _repository_id: Uuid) -> Result<()> {
        Ok(())
    }
    fn sessions_for(&self, _project_id: Uuid) -> Result<Vec<Session>> {
        Ok(Vec::new())
    }
    fn record_session(&self, _session: &Session) -> Result<()> {
        Ok(())
    }
    fn mark_session_inactive(&self, _project_id: Uuid) -> Result<()> {
        Ok(())
    }
    fn resolve_active_session(&self, _project_id: Uuid) -> Result<Option<Session>> {
        Ok(None)
    }
}

pub struct Registry {
    store: Box<dyn ProjectStore>,
}

impl Registry {
    pub fn new(store: Box<dyn ProjectStore>) -> Self {
        Self { store }
    }

    /// Register a project at `path`. Duplicate paths return the existing
    /// project unchanged (spec §6.2 duplicate detection).
    pub fn register(&self, path: &Path, name: Option<String>) -> Result<Project> {
        if let Some(existing) = self.store.get_by_path(path)? {
            return Ok(existing);
        }
        let project = Project::new(path.to_path_buf(), name)?;
        match self.store.insert(&project) {
            Ok(()) => Ok(project),
            // Concurrent registration raced us: the winner holds the path.
            // Re-read and return the existing record (idempotent, spec §6.2).
            Err(Error::Conflict(_)) => match self.store.get_by_path(path)? {
                Some(existing) => Ok(existing),
                None => Err(Error::Conflict(path.to_string_lossy().to_string())),
            },
            Err(e) => Err(e),
        }
    }

    pub fn remove(&self, id: Uuid) -> Result<()> {
        self.store.remove(id)
    }

    /// Rename a project. The id, root path, and timestamps of creation stay
    /// stable (spec §6.1).
    pub fn rename(&self, id: Uuid, name: &str) -> Result<Project> {
        if name.trim().is_empty() {
            return Err(Error::Config("project name must not be empty".into()));
        }
        let mut project = self.get(id)?;
        project.rename(name.trim());
        self.store.update(&project)?;
        Ok(project)
    }

    pub fn set_favorite(&self, id: Uuid, favorite: bool) -> Result<()> {
        let mut p = self.get(id)?;
        p.favorite = favorite;
        p.updated_at = chrono::Utc::now();
        self.store.update(&p)
    }

    pub fn touch_opened(&self, id: Uuid) -> Result<()> {
        let mut p = self.get(id)?;
        p.mark_opened();
        self.store.update(&p)
    }

    pub fn get(&self, id: Uuid) -> Result<Project> {
        self.store
            .get(id)?
            .ok_or_else(|| Error::NotFound(id.to_string()))
    }

    pub fn repositories_for(&self, project_id: Uuid) -> Result<Vec<Repository>> {
        self.store.repositories_for(project_id)
    }

    /// Link a repository to a project and return the stored repository row.
    /// Re-adding an existing root path reuses its id; `None` metadata fields
    /// leave previously stored values untouched.
    pub fn add_repository(&self, project_id: Uuid, repository: &Repository) -> Result<Repository> {
        self.get(project_id)?;
        self.store.add_repository(project_id, repository)
    }

    pub fn remove_repository(&self, project_id: Uuid, repository_id: Uuid) -> Result<()> {
        self.store.remove_repository(project_id, repository_id)
    }

    pub fn sessions_for(&self, project_id: Uuid) -> Result<Vec<Session>> {
        self.store.sessions_for(project_id)
    }

    pub fn record_session(&self, session: &Session) -> Result<()> {
        self.store.record_session(session)
    }

    /// Record the Rex session `label` as the project's active session
    /// (spec §6.1 bookkeeping). Upsert semantics: a project has at most
    /// one active session row — recording again replaces (deactivates) the
    /// previous active row. Writes `kind = "rex"`, `external_id = <label>`.
    pub fn record_open(&self, project_id: Uuid, label: &str) -> Result<()> {
        self.get(project_id)?;
        let session = Session::new(
            project_id,
            label,
            Session::KIND_REX,
            Some(label.to_string()),
        );
        self.store.record_session(&session)
    }

    /// Mark the project's active session row inactive, if any. Idempotent:
    /// an unknown project or a project with no active session is not an
    /// error.
    pub fn mark_inactive(&self, project_id: Uuid) -> Result<()> {
        self.store.mark_session_inactive(project_id)
    }

    /// Resolve the project's stored active Rex session label.
    ///
    /// SNAPSHOT CONTRACT (spec §6.1): the returned label is a snapshot of
    /// a Rex-side fact recorded when the session was opened — it carries NO
    /// liveness claim. The Rex session may have been closed or its label
    /// reused by another session since the row was written. Callers must
    /// cross-check live state themselves (Lua does this via `session.list`
    /// at query time); an expired label means "treat the project as
    /// closed".
    pub fn resolve_active(&self, project_id: Uuid) -> Result<Option<String>> {
        Ok(self
            .store
            .resolve_active_session(project_id)?
            .and_then(|s| s.external_id))
    }

    pub fn list(&self) -> Result<Vec<Project>> {
        self.store.list()
    }

    /// Check every registered root path; mark missing ones unavailable,
    /// never delete (spec §6.3).
    pub fn refresh_availability(&self) -> Result<()> {
        for p in self.store.list()? {
            let available = p.root_path.is_dir();
            if available != p.available {
                let mut updated = p.clone();
                updated.available = available;
                updated.updated_at = chrono::Utc::now();
                self.store.update(&updated)?;
            }
        }
        Ok(())
    }
}
