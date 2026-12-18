use std::path::Path;
use std::sync::Mutex;

use rex_explorer_core::registry::ProjectStore;
use rex_explorer_core::{Error as CoreError, Project, Repository, Result, Session};
use uuid::Uuid;

use crate::Database;

/// ProjectStore implementation over SQLite. `Connection` is `Send` but not
/// `Sync`, so it sits behind a `Mutex` to satisfy the trait's `Sync` bound.
pub struct SqliteStore {
    db: Mutex<Database>,
}

impl SqliteStore {
    pub fn new(db: Database) -> Self {
        Self { db: Mutex::new(db) }
    }
}

fn conv_err(e: crate::error::Error) -> CoreError {
    match e {
        crate::error::Error::NotFound(id) => CoreError::NotFound(id),
        crate::error::Error::Io(io) => CoreError::Io(io),
        other => CoreError::Storage(other.to_string()),
    }
}

fn insert_conflict_as_conflict(e: crate::error::Error) -> CoreError {
    match e {
        crate::error::Error::Sql(rusqlite::Error::SqliteFailure(f, _))
            if f.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            CoreError::Conflict("duplicate root path".into())
        }
        other => conv_err(other),
    }
}

fn poisoned<T>(_guard: std::sync::PoisonError<T>) -> CoreError {
    CoreError::Storage("sqlite store mutex poisoned".into())
}

impl ProjectStore for SqliteStore {
    fn insert(&self, p: &Project) -> Result<()> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db.project_repo().insert(p);
        r.map_err(insert_conflict_as_conflict)
    }
    fn get(&self, id: Uuid) -> Result<Option<Project>> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db.project_repo().get(id);
        r.map_err(conv_err)
    }
    fn get_by_path(&self, path: &Path) -> Result<Option<Project>> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db.project_repo().get_by_path(path);
        r.map_err(conv_err)
    }
    fn list(&self) -> Result<Vec<Project>> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db.project_repo().list();
        r.map_err(conv_err)
    }
    fn update(&self, p: &Project) -> Result<()> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db.project_repo().update(p);
        r.map_err(conv_err)
    }
    fn remove(&self, id: Uuid) -> Result<()> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db.project_repo().remove(id);
        r.map_err(conv_err)
    }
    fn repositories_for(&self, project_id: Uuid) -> Result<Vec<Repository>> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db.repository_repo().list_for_project(project_id);
        r.map_err(conv_err)
    }
    fn add_repository(&self, project_id: Uuid, repository: &Repository) -> Result<Repository> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db.repository_repo().add_to_project(project_id, repository);
        r.map_err(conv_err)
    }
    fn remove_repository(&self, project_id: Uuid, repository_id: Uuid) -> Result<()> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db
            .repository_repo()
            .remove_from_project(project_id, repository_id);
        r.map_err(conv_err)
    }
    fn sessions_for(&self, project_id: Uuid) -> Result<Vec<Session>> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db.session_repo().list_for_project(project_id);
        r.map_err(conv_err)
    }
    fn record_session(&self, session: &Session) -> Result<()> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db
            .session_repo()
            .replace_active_for_project(session.project_id, session);
        r.map_err(conv_err)
    }
    fn mark_session_inactive(&self, project_id: Uuid) -> Result<()> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db.session_repo().mark_inactive_for_project(project_id);
        r.map_err(conv_err)
    }
    fn resolve_active_session(&self, project_id: Uuid) -> Result<Option<Session>> {
        let db = self.db.lock().map_err(poisoned)?;
        let r = db.session_repo().resolve_active_for_project(project_id);
        r.map_err(conv_err)
    }
}
