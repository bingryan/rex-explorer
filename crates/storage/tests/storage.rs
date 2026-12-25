use rex_explorer_core::Project;
use rex_explorer_storage::{Database, StorageResult};
use uuid::Uuid;

fn temp_db() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Database::open(&dir.path().join("test.sqlite")).unwrap();
    db.migrate().unwrap();
    (dir, db)
}

fn sample_project(root: &std::path::Path) -> Project {
    Project::new(root.to_path_buf(), Some("sample".into())).unwrap()
}

#[test]
fn open_creates_file_and_applies_migration() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Database::open(&dir.path().join("test.sqlite")).unwrap();
    db.migrate().unwrap();
    assert!(dir.path().join("test.sqlite").exists());
}

#[test]
fn migrate_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Database::open(&dir.path().join("test.sqlite")).unwrap();
    db.migrate().unwrap();
    db.migrate().unwrap(); // second call is a no-op
}

#[test]
fn foreign_keys_enabled() {
    let (_dir, db) = temp_db();
    let fk: i64 = db.query_scalar("PRAGMA foreign_keys").unwrap();
    assert_eq!(fk, 1);
}

#[test]
fn busy_timeout_is_five_seconds() {
    let (_dir, db) = temp_db();
    let timeout: i64 = db.query_scalar("PRAGMA busy_timeout").unwrap();
    assert_eq!(timeout, 5000);
}

#[test]
fn insert_get_roundtrip() -> StorageResult<()> {
    let dir = tempfile::tempdir().unwrap();
    let (_dbdir, db) = temp_db();
    let project = sample_project(dir.path());
    let repo = db.project_repo();
    repo.insert(&project)?;

    let loaded = repo.get(project.id)?.expect("project must load");
    assert_eq!(loaded.id, project.id);
    assert_eq!(loaded.name, "sample");
    assert_eq!(loaded.root_path, project.root_path);
    assert!(!loaded.favorite);
    assert!(loaded.available);
    assert_eq!(loaded.metadata, serde_json::Value::Null);
    assert!(loaded.last_opened_at.is_none());
    Ok(())
}

#[test]
fn get_by_path_finds_project() -> StorageResult<()> {
    let dir = tempfile::tempdir().unwrap();
    let (_dbdir, db) = temp_db();
    let project = sample_project(dir.path());
    db.project_repo().insert(&project)?;
    let found = db.project_repo().get_by_path(dir.path())?;
    assert_eq!(found.unwrap().id, project.id);
    Ok(())
}

#[test]
fn list_returns_all() -> StorageResult<()> {
    let d1 = tempfile::tempdir().unwrap();
    let d2 = tempfile::tempdir().unwrap();
    let (_dbdir, db) = temp_db();
    db.project_repo().insert(&sample_project(d1.path()))?;
    db.project_repo().insert(&sample_project(d2.path()))?;
    assert_eq!(db.project_repo().list()?.len(), 2);
    Ok(())
}

#[test]
fn update_persists_changes() -> StorageResult<()> {
    let dir = tempfile::tempdir().unwrap();
    let (_dbdir, db) = temp_db();
    let mut project = sample_project(dir.path());
    db.project_repo().insert(&project)?;
    project.rename("renamed");
    project.favorite = true;
    db.project_repo().update(&project)?;
    let loaded = db.project_repo().get(project.id)?.unwrap();
    assert_eq!(loaded.name, "renamed");
    assert!(loaded.favorite);
    Ok(())
}

#[test]
fn remove_deletes_row() -> StorageResult<()> {
    let dir = tempfile::tempdir().unwrap();
    let (_dbdir, db) = temp_db();
    let project = sample_project(dir.path());
    db.project_repo().insert(&project)?;
    db.project_repo().remove(project.id)?;
    assert!(db.project_repo().get(project.id)?.is_none());
    Ok(())
}

#[test]
fn get_missing_returns_none() -> StorageResult<()> {
    let (_dbdir, db) = temp_db();
    assert!(db.project_repo().get(Uuid::new_v4())?.is_none());
    Ok(())
}

#[test]
fn metadata_json_roundtrip() -> StorageResult<()> {
    let dir = tempfile::tempdir().unwrap();
    let (_dbdir, db) = temp_db();
    let mut project = sample_project(dir.path());
    project.metadata = serde_json::json!({"tags": ["rust", "tui"], "n": 42});
    db.project_repo().insert(&project)?;
    let loaded = db.project_repo().get(project.id)?.unwrap();
    assert_eq!(loaded.metadata, project.metadata);
    Ok(())
}

#[test]
fn migration_v4_creates_favorites_repositories_sessions_tables() {
    let (_dir, db) = temp_db();
    for table in [
        "favorites",
        "repositories",
        "project_repositories",
        "sessions",
    ] {
        let count = db
            .query_scalar(&format!(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='{table}'"
            ))
            .unwrap();
        assert_eq!(count, 1, "missing table {table}");
    }
}

#[test]
fn migration_v4_backfills_favorites_from_legacy_column() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.sqlite");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
            CREATE TABLE projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT,
                root_path TEXT NOT NULL UNIQUE,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                last_opened_at TEXT,
                favorite INTEGER NOT NULL DEFAULT 0,
                available INTEGER NOT NULL DEFAULT 1,
                metadata TEXT NOT NULL DEFAULT '{}'
            );
            CREATE TABLE plugins (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                version TEXT NOT NULL,
                api_version TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                installed_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE plugin_settings (
                plugin_id TEXT NOT NULL REFERENCES plugins(id) ON DELETE CASCADE,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (plugin_id, key)
            );
            CREATE TABLE plugin_contributions (
                plugin_id TEXT NOT NULL REFERENCES plugins(id) ON DELETE CASCADE,
                contribution_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                placement_page TEXT,
                placement_region TEXT,
                priority INTEGER NOT NULL DEFAULT 100,
                definition TEXT NOT NULL,
                lifecycle TEXT NOT NULL DEFAULT 'active',
                updated_at TEXT NOT NULL,
                PRIMARY KEY (plugin_id, contribution_id)
            );
            INSERT INTO schema_migrations (version, applied_at) VALUES
                (1, '2026-01-01T00:00:00Z'),
                (2, '2026-01-01T00:00:00Z'),
                (3, '2026-01-01T00:00:00Z');
            INSERT INTO projects (id, name, root_path, created_at, updated_at, favorite)
                VALUES ('p1', 'legacy', '/tmp/legacy', '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z', 1);
            "#,
        )
        .unwrap();
    }
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    assert_eq!(
        db.query_scalar("SELECT COUNT(*) FROM favorites WHERE project_id = 'p1'")
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_scalar("SELECT MAX(version) FROM schema_migrations")
            .unwrap(),
        6
    );
}

#[test]
fn favorite_roundtrip_updates_favorites_table() {
    let root = tempfile::tempdir().unwrap();
    let (_dbdir, db) = temp_db();
    let mut project = sample_project(root.path());
    db.project_repo().insert(&project).unwrap();
    project.favorite = true;
    db.project_repo().update(&project).unwrap();
    let id = project.id.to_string();
    assert_eq!(
        db.query_scalar(&format!(
            "SELECT COUNT(*) FROM favorites WHERE project_id = '{id}'"
        ))
        .unwrap(),
        1
    );
    assert!(db.project_repo().get(project.id).unwrap().unwrap().favorite);
    project.favorite = false;
    db.project_repo().update(&project).unwrap();
    assert_eq!(
        db.query_scalar(&format!(
            "SELECT COUNT(*) FROM favorites WHERE project_id = '{id}'"
        ))
        .unwrap(),
        0
    );
    assert!(!db.project_repo().get(project.id).unwrap().unwrap().favorite);
}

#[test]
fn remove_project_cascades_favorites_row() {
    let root = tempfile::tempdir().unwrap();
    let (_dbdir, db) = temp_db();
    let mut project = sample_project(root.path());
    project.favorite = true;
    db.project_repo().insert(&project).unwrap();
    let id = project.id.to_string();
    assert_eq!(
        db.query_scalar(&format!(
            "SELECT COUNT(*) FROM favorites WHERE project_id = '{id}'"
        ))
        .unwrap(),
        1
    );
    db.project_repo().remove(project.id).unwrap();
    assert_eq!(
        db.query_scalar("SELECT COUNT(*) FROM favorites").unwrap(),
        0
    );
}
