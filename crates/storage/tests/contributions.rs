use rex_explorer_storage::contribution_repo::StoredContribution;
use rex_explorer_storage::plugin_repo::PluginRecord;
use rex_explorer_storage::{Database, StorageResult};
use uuid::Uuid;

const V1_SQL: &str = r#"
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
"#;

const V2_SQL: &str = r#"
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
"#;

fn plugin(id: &str) -> PluginRecord {
    PluginRecord {
        id: id.to_string(),
        name: format!("{id} plugin"),
        version: "0.1.0".to_string(),
        api_version: "1".to_string(),
        enabled: true,
        installed_at: "2026-01-01T00:00:00+00:00".to_string(),
        updated_at: "2026-01-01T00:00:00+00:00".to_string(),
    }
}

fn contribution(plugin_id: &str, contribution_id: &str, priority: i64) -> StoredContribution {
    StoredContribution {
        plugin_id: plugin_id.to_string(),
        contribution_id: contribution_id.to_string(),
        kind: "widget".to_string(),
        title: format!("Title {contribution_id}"),
        placement_page: Some("dashboard".to_string()),
        placement_region: None,
        priority,
        definition: format!("{{\"id\":\"{contribution_id}\"}}"),
        lifecycle: "active".to_string(),
        updated_at: "2026-01-01T00:00:00+00:00".to_string(),
    }
}

fn temp_db() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.db");
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    (dir, db)
}

#[test]
fn fresh_migrate_has_versions_1_2_3_and_table() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    for v in 1..=3 {
        assert_eq!(
            db.query_scalar(&format!(
                "SELECT COUNT(*) FROM schema_migrations WHERE version = {v}"
            ))?,
            1
        );
    }
    assert_eq!(
        db.query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='plugin_contributions'"
        )?,
        1
    );
    Ok(())
}

#[test]
fn v2_to_v3_upgrade_preserves_existing_data() -> StorageResult<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    let project_id = Uuid::new_v4();
    let now = chrono::Utc::now().to_rfc3339();
    {
        let conn = rusqlite::Connection::open(&path)?;
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);",
        )?;
        conn.execute_batch(V1_SQL)?;
        conn.execute_batch(V2_SQL)?;
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (1, ?1), (2, ?1)",
            rusqlite::params![now],
        )?;
        conn.execute(
            "INSERT INTO projects (id, name, description, root_path, created_at, updated_at, last_opened_at, favorite, available, metadata)
             VALUES (?1, ?2, NULL, ?3, ?4, ?5, NULL, 0, 1, '{}')",
            rusqlite::params![
                project_id.to_string(),
                "legacy",
                dir.path().join("legacy-root").to_string_lossy(),
                now,
                now
            ],
        )?;
        conn.execute(
            "INSERT INTO plugins (id, name, version, api_version, enabled, installed_at, updated_at)
             VALUES ('p1', 'Plugin One', '0.1.0', '1', 1, ?1, ?1)",
            rusqlite::params![now],
        )?;
        conn.execute(
            "INSERT INTO plugin_settings (plugin_id, key, value, updated_at)
             VALUES ('p1', 'k', 'v', ?1)",
            rusqlite::params![now],
        )?;
    }

    let mut db = Database::open(&path)?;
    db.migrate()?;

    assert_eq!(
        db.query_scalar("SELECT COUNT(*) FROM schema_migrations WHERE version = 3")?,
        1
    );
    assert_eq!(
        db.query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='plugin_contributions'"
        )?,
        1
    );
    assert_eq!(db.project_repo().list()?.len(), 1);
    assert_eq!(db.project_repo().get(project_id)?.unwrap().name, "legacy");
    assert_eq!(db.plugin_repo().get("p1")?.unwrap().name, "Plugin One");
    assert_eq!(
        db.plugin_settings_repo().get("p1", "k")?.as_deref(),
        Some("v")
    );
    Ok(())
}

#[test]
fn replace_list_get_and_order() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    db.plugin_repo().upsert(&plugin("p1"))?;
    db.plugin_repo().upsert(&plugin("p2"))?;

    let repo = db.contribution_repo();
    repo.replace_for_plugin(
        "p1",
        &[
            contribution("p1", "b", 50),
            contribution("p1", "a", 50),
            contribution("p1", "c", 10),
        ],
    )?;
    repo.replace_for_plugin("p2", &[contribution("p2", "d", 25)])?;

    let all = repo.list()?;
    let ids: Vec<_> = all.iter().map(|c| c.contribution_id.as_str()).collect();
    assert_eq!(ids, vec!["c", "d", "a", "b"]);

    let p1 = repo.list_for_plugin("p1")?;
    let ids: Vec<_> = p1.iter().map(|c| c.contribution_id.as_str()).collect();
    assert_eq!(ids, vec!["c", "a", "b"]);

    let got = repo.get("p1", "a")?.expect("contribution present");
    assert_eq!(got, contribution("p1", "a", 50));
    assert_eq!(repo.get("p1", "missing")?, None);

    repo.replace_for_plugin("p1", &[contribution("p1", "x", 1)])?;
    let p1 = repo.list_for_plugin("p1")?;
    assert_eq!(p1.len(), 1);
    assert_eq!(p1[0].contribution_id, "x");
    assert!(repo.get("p1", "a")?.is_none());
    assert_eq!(repo.list_for_plugin("p2")?.len(), 1);
    Ok(())
}

#[test]
fn replace_for_plugin_rolls_back_on_error() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    db.plugin_repo().upsert(&plugin("p1"))?;
    let repo = db.contribution_repo();
    repo.replace_for_plugin("p1", &[contribution("p1", "keep", 1)])?;

    // Duplicate primary key inside the same batch must fail and leave old rows intact.
    let result = repo.replace_for_plugin(
        "p1",
        &[contribution("p1", "new", 1), contribution("p1", "new", 2)],
    );
    assert!(result.is_err());

    let remaining = repo.list_for_plugin("p1")?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].contribution_id, "keep");
    assert_eq!(remaining[0].definition, "{\"id\":\"keep\"}");
    Ok(())
}

#[test]
fn set_lifecycle_updates_matching_row() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    db.plugin_repo().upsert(&plugin("p1"))?;
    let repo = db.contribution_repo();
    repo.replace_for_plugin("p1", &[contribution("p1", "a", 1)])?;

    assert!(repo.set_lifecycle("p1", "a", "disabled")?);
    assert_eq!(repo.get("p1", "a")?.unwrap().lifecycle, "disabled");
    assert!(!repo.set_lifecycle("p1", "missing", "disabled")?);
    assert!(!repo.set_lifecycle("other", "a", "disabled")?);
    Ok(())
}

#[test]
fn remove_owner_deletes_only_that_plugin_rows() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    db.plugin_repo().upsert(&plugin("p1"))?;
    db.plugin_repo().upsert(&plugin("p2"))?;
    let repo = db.contribution_repo();
    repo.replace_for_plugin(
        "p1",
        &[contribution("p1", "a", 1), contribution("p1", "b", 2)],
    )?;
    repo.replace_for_plugin("p2", &[contribution("p2", "c", 1)])?;

    assert_eq!(repo.remove_owner("p1")?, 2);
    assert_eq!(repo.remove_owner("p1")?, 0);
    assert!(repo.list_for_plugin("p1")?.is_empty());
    assert_eq!(repo.list_for_plugin("p2")?.len(), 1);
    Ok(())
}

#[test]
fn foreign_keys_cascade_and_reject_missing_plugin() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    db.plugin_repo().upsert(&plugin("p1"))?;
    let repo = db.contribution_repo();
    repo.replace_for_plugin("p1", &[contribution("p1", "a", 1)])?;

    assert!(
        repo.replace_for_plugin("missing", &[contribution("missing", "x", 1)])
            .is_err()
    );

    db.plugin_repo().remove("p1")?;
    assert!(repo.list()?.is_empty());
    Ok(())
}
