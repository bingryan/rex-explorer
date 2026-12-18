use rex_explorer_core::registry::{ProjectStore, Registry};
use rex_explorer_core::{Project, Session};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// In-memory ProjectStore for core tests — storage crate provides the SQLite impl.
#[derive(Default)]
struct MemStore {
    projects: std::sync::Mutex<Vec<Project>>,
    sessions: std::sync::Mutex<Vec<Session>>,
}

impl ProjectStore for MemStore {
    fn insert(&self, p: &Project) -> rex_explorer_core::Result<()> {
        self.projects.lock().unwrap().push(p.clone());
        Ok(())
    }
    fn get(&self, id: Uuid) -> rex_explorer_core::Result<Option<Project>> {
        Ok(self
            .projects
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.id == id)
            .cloned())
    }
    fn get_by_path(&self, path: &Path) -> rex_explorer_core::Result<Option<Project>> {
        Ok(self
            .projects
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.root_path.as_path() == path)
            .cloned())
    }
    fn list(&self) -> rex_explorer_core::Result<Vec<Project>> {
        Ok(self.projects.lock().unwrap().clone())
    }
    fn update(&self, p: &Project) -> rex_explorer_core::Result<()> {
        let mut ps = self.projects.lock().unwrap();
        let slot = ps
            .iter_mut()
            .find(|x| x.id == p.id)
            .expect("update target exists");
        *slot = p.clone();
        Ok(())
    }
    fn remove(&self, id: Uuid) -> rex_explorer_core::Result<()> {
        let mut ps = self.projects.lock().unwrap();
        ps.retain(|p| p.id != id);
        self.sessions.lock().unwrap().retain(|s| s.project_id != id);
        Ok(())
    }
    fn sessions_for(&self, project_id: Uuid) -> rex_explorer_core::Result<Vec<Session>> {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.project_id == project_id)
            .cloned()
            .collect::<Vec<_>>();
        sessions.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        Ok(sessions)
    }
    fn record_session(&self, session: &Session) -> rex_explorer_core::Result<()> {
        let mut sessions = self.sessions.lock().unwrap();
        for s in sessions.iter_mut() {
            if s.project_id == session.project_id && s.active {
                s.active = false;
                s.updated_at = chrono::Utc::now();
            }
        }
        sessions.push(session.clone());
        Ok(())
    }
    fn mark_session_inactive(&self, project_id: Uuid) -> rex_explorer_core::Result<()> {
        for s in self.sessions.lock().unwrap().iter_mut() {
            if s.project_id == project_id && s.active {
                s.active = false;
                s.updated_at = chrono::Utc::now();
            }
        }
        Ok(())
    }
    fn resolve_active_session(
        &self,
        project_id: Uuid,
    ) -> rex_explorer_core::Result<Option<Session>> {
        Ok(self
            .sessions
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.project_id == project_id && s.active)
            .cloned())
    }
}

fn registry() -> Registry {
    Registry::new(Box::new(MemStore::default()))
}

fn make_dir(name: &str) -> PathBuf {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join(name);
    std::fs::create_dir_all(&p).unwrap();
    // leak: tempdirs for test lifetime are fine
    let leaked: &'static PathBuf = Box::leak(Box::new(d.keep()));
    leaked.clone()
}

#[test]
fn register_dup_path_returns_existing() {
    let reg = registry();
    let dir = make_dir("proj");
    let p1 = reg.register(&dir, None).unwrap();
    let p2 = reg.register(&dir, None).unwrap();
    assert_eq!(
        p1.id, p2.id,
        "duplicate registration must return existing project"
    );
    assert_eq!(reg.list().unwrap().len(), 1);
}

#[test]
fn register_missing_path_errors() {
    let reg = registry();
    let err = reg.register(
        std::path::Path::new("/nonexistent/definitely-missing"),
        None,
    );
    assert!(err.is_err());
}

#[test]
fn remove_then_reregister_gets_new_id() {
    let reg = registry();
    let dir = make_dir("proj2");
    let p1 = reg.register(&dir, None).unwrap();
    reg.remove(p1.id).unwrap();
    let p2 = reg.register(&dir, None).unwrap();
    assert_ne!(p1.id, p2.id);
    assert_eq!(reg.list().unwrap().len(), 1);
}

#[test]
fn favorite_toggle() {
    let reg = registry();
    let dir = make_dir("proj3");
    let p = reg.register(&dir, None).unwrap();
    reg.set_favorite(p.id, true).unwrap();
    assert!(reg.get(p.id).unwrap().favorite);
    reg.set_favorite(p.id, false).unwrap();
    assert!(!reg.get(p.id).unwrap().favorite);
}

#[test]
fn touch_opened_sets_timestamp() {
    let reg = registry();
    let dir = make_dir("proj4");
    let p = reg.register(&dir, None).unwrap();
    assert!(reg.get(p.id).unwrap().last_opened_at.is_none());
    reg.touch_opened(p.id).unwrap();
    assert!(reg.get(p.id).unwrap().last_opened_at.is_some());
}

#[test]
fn refresh_availability_marks_missing_never_deletes() {
    let reg = registry();
    let dir = make_dir("gone-soon");
    let p = reg.register(&dir, None).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    reg.refresh_availability().unwrap();
    let after = reg.get(p.id).unwrap();
    assert!(!after.available, "missing dir must mark unavailable");
    assert_eq!(reg.list().unwrap().len(), 1, "record must survive");

    // dir comes back -> available again
    std::fs::create_dir_all(&dir).unwrap();
    reg.refresh_availability().unwrap();
    assert!(reg.get(p.id).unwrap().available);
}

#[test]
fn register_conflict_returns_existing() {
    use rex_explorer_core::Error;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ConflictStore {
        existing: Project,
        calls: AtomicUsize,
    }
    impl ProjectStore for ConflictStore {
        fn insert(&self, _p: &Project) -> rex_explorer_core::Result<()> {
            Err(Error::Conflict("duplicate root path".into()))
        }
        fn get(&self, _id: Uuid) -> rex_explorer_core::Result<Option<Project>> {
            Ok(None)
        }
        fn get_by_path(&self, _path: &Path) -> rex_explorer_core::Result<Option<Project>> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            // first call: register's pre-check misses; second: conflict re-fetch hits
            if n == 0 {
                Ok(None)
            } else {
                Ok(Some(self.existing.clone()))
            }
        }
        fn list(&self) -> rex_explorer_core::Result<Vec<Project>> {
            Ok(vec![self.existing.clone()])
        }
        fn update(&self, _p: &Project) -> rex_explorer_core::Result<()> {
            Ok(())
        }
        fn remove(&self, _id: Uuid) -> rex_explorer_core::Result<()> {
            Ok(())
        }
    }

    let dir = make_dir("conflicted");
    let existing = Project::new(dir.clone(), None).unwrap();
    let reg = Registry::new(Box::new(ConflictStore {
        existing: existing.clone(),
        calls: std::sync::atomic::AtomicUsize::new(0),
    }));
    let got = reg.register(&dir, None).unwrap();
    assert_eq!(
        got.id, existing.id,
        "conflict on insert must return the existing project"
    );
}

#[test]
fn scan_registered_sets_flag_from_registry() {
    use rex_explorer_core::config::{DiscoveryConfig, RootConfig};
    use rex_explorer_core::discovery::scan_registered;

    let holder = make_dir("holder");
    let reg_dir = holder.join("mine");
    std::fs::create_dir_all(&reg_dir).unwrap();
    let fresh = holder.join("fresh");
    std::fs::create_dir_all(&fresh).unwrap();

    let reg = registry();
    reg.register(&reg_dir, None).unwrap();

    let cfg = DiscoveryConfig {
        enabled: true,
        max_depth: 2,
        follow_symlinks: false,
        hidden_directories: false,
        ignore: Vec::new(),
        roots: vec![RootConfig {
            path: holder.to_string_lossy().to_string(),
            enabled: true,
        }],
    };
    let found = scan_registered(&cfg, &reg).unwrap();
    assert!(
        found
            .iter()
            .find(|d| d.path == reg_dir)
            .unwrap()
            .already_registered,
        "registered dir flagged"
    );
    assert!(
        !found
            .iter()
            .find(|d| d.path == fresh)
            .unwrap()
            .already_registered,
        "fresh dir unflagged"
    );
}

#[test]
fn add_repository_missing_project_errors_and_defaults_are_empty() {
    let reg = registry();
    let repo_dir = make_dir("repo");
    let repo = rex_explorer_core::Repository::new(repo_dir, None, None).unwrap();
    assert!(reg.add_repository(Uuid::new_v4(), &repo).is_err());
    assert!(reg.repositories_for(Uuid::new_v4()).unwrap().is_empty());
    assert!(reg.sessions_for(Uuid::new_v4()).unwrap().is_empty());
}

#[test]
fn record_open_resolve_and_overwrite_keeps_one_active() {
    let reg = registry();
    let dir = make_dir("sess-open");
    let p = reg.register(&dir, None).unwrap();

    reg.record_open(p.id, "my-project").unwrap();
    assert_eq!(
        reg.resolve_active(p.id).unwrap().as_deref(),
        Some("my-project")
    );

    // Recording again replaces the previous active row: still exactly one active.
    reg.record_open(p.id, "renamed-project").unwrap();
    assert_eq!(
        reg.resolve_active(p.id).unwrap().as_deref(),
        Some("renamed-project")
    );
    let sessions = reg.sessions_for(p.id).unwrap();
    assert_eq!(sessions.len(), 2, "history rows are kept");
    assert_eq!(sessions.iter().filter(|s| s.active).count(), 1);

    // mark_inactive clears the active row; resolve then reports nothing.
    reg.mark_inactive(p.id).unwrap();
    assert_eq!(reg.resolve_active(p.id).unwrap(), None);
    // Idempotent: marking again is fine.
    reg.mark_inactive(p.id).unwrap();
}

#[test]
fn session_bookkeeping_unknown_project() {
    let reg = registry();
    // Resolve on an unknown project: None, no error.
    assert_eq!(reg.resolve_active(Uuid::new_v4()).unwrap(), None);
    // Record on an unknown project: NotFound, no orphan row.
    assert!(matches!(
        reg.record_open(Uuid::new_v4(), "ghost"),
        Err(rex_explorer_core::Error::NotFound(_))
    ));
    assert!(reg.sessions_for(Uuid::new_v4()).unwrap().is_empty());
    // mark_inactive on an unknown project is a no-op, not an error.
    reg.mark_inactive(Uuid::new_v4()).unwrap();
}

#[test]
fn remove_project_clears_session_bookkeeping() {
    let reg = registry();
    let dir = make_dir("sess-remove");
    let p = reg.register(&dir, None).unwrap();
    reg.record_open(p.id, "doomed").unwrap();
    assert_eq!(reg.resolve_active(p.id).unwrap().as_deref(), Some("doomed"));

    reg.remove(p.id).unwrap();
    assert!(reg.sessions_for(p.id).unwrap().is_empty());
    assert_eq!(reg.resolve_active(p.id).unwrap(), None);
}
