use rex_explorer_storage::plugin_repo::PluginRecord;
use rex_explorer_storage::{Database, StorageResult};
use uuid::Uuid;

fn record(id: &str) -> PluginRecord {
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

fn temp_db() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.db");
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    (dir, db)
}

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

#[test]
fn fresh_migrate_creates_plugin_tables_and_versions() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    assert_eq!(
        db.query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='plugins'"
        )?,
        1
    );
    assert_eq!(
        db.query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='plugin_settings'"
        )?,
        1
    );
    assert_eq!(
        db.query_scalar("SELECT COUNT(*) FROM schema_migrations WHERE version = 1")?,
        1
    );
    assert_eq!(
        db.query_scalar("SELECT COUNT(*) FROM schema_migrations WHERE version = 2")?,
        1
    );
    Ok(())
}

#[test]
fn v1_to_v2_upgrade_preserves_projects() -> StorageResult<()> {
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
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (1, ?1)",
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
    }

    let mut db = Database::open(&path)?;
    db.migrate()?;

    assert_eq!(
        db.query_scalar("SELECT COUNT(*) FROM schema_migrations WHERE version = 2")?,
        1
    );
    assert_eq!(
        db.query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='plugins'"
        )?,
        1
    );
    assert_eq!(
        db.query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='plugin_settings'"
        )?,
        1
    );

    let project = db
        .project_repo()
        .get(project_id)?
        .expect("legacy project preserved");
    assert_eq!(project.name, "legacy");
    Ok(())
}
#[test]
fn upsert_inserts_then_updates_preserving_enabled_and_installed_at() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    let repo = db.plugin_repo();
    let rec = record("docker");
    repo.upsert(&rec)?;
    assert_eq!(repo.get("docker")?.expect("inserted"), rec);

    assert!(repo.set_enabled("docker", false)?);

    let replacement = PluginRecord {
        id: "docker".to_string(),
        name: "Docker Integration".to_string(),
        version: "0.2.0".to_string(),
        api_version: "1".to_string(),
        enabled: true,
        installed_at: "2026-03-03T00:00:00+00:00".to_string(),
        updated_at: "2026-02-02T00:00:00+00:00".to_string(),
    };
    repo.upsert(&replacement)?;

    let updated = repo.get("docker")?.expect("updated");
    assert_eq!(updated.name, "Docker Integration");
    assert_eq!(updated.version, "0.2.0");
    assert_eq!(updated.api_version, "1");
    assert_eq!(updated.updated_at, "2026-02-02T00:00:00+00:00");
    assert_eq!(updated.installed_at, "2026-01-01T00:00:00+00:00");
    assert!(!updated.enabled, "enabled preserved on conflict");
    Ok(())
}

#[test]
fn get_and_list_order_by_id() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    let repo = db.plugin_repo();
    repo.upsert(&record("zeta"))?;
    repo.upsert(&record("alpha"))?;
    repo.upsert(&record("mid"))?;

    let ids: Vec<String> = repo.list()?.into_iter().map(|r| r.id).collect();
    assert_eq!(ids, vec!["alpha", "mid", "zeta"]);
    assert!(repo.get("missing")?.is_none());
    Ok(())
}

#[test]
fn set_enabled_existing_and_missing() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    let repo = db.plugin_repo();
    repo.upsert(&record("docker"))?;

    assert!(repo.set_enabled("docker", false)?);
    assert!(!repo.get("docker")?.unwrap().enabled);
    assert!(repo.set_enabled("docker", true)?);
    assert!(repo.get("docker")?.unwrap().enabled);
    assert!(!repo.set_enabled("missing", true)?);
    Ok(())
}

#[test]
fn remove_cascades_plugin_settings() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    db.plugin_repo().upsert(&record("docker"))?;
    let settings = db.plugin_settings_repo();
    settings.set("docker", "key", "value")?;
    assert_eq!(settings.get("docker", "key")?, Some("value".to_string()));

    db.plugin_repo().remove("docker")?;
    assert!(db.plugin_repo().get("docker")?.is_none());
    assert!(settings.list("docker")?.is_empty());
    assert_eq!(settings.get("docker", "key")?, None);
    Ok(())
}

#[test]
fn plugin_settings_set_get_overwrite_list_delete() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    db.plugin_repo().upsert(&record("docker"))?;
    let settings = db.plugin_settings_repo();

    assert_eq!(settings.get("docker", "missing")?, None);
    settings.set("docker", "zeta", "1")?;
    settings.set("docker", "alpha", "2")?;
    settings.set("docker", "zeta", "3")?;
    assert_eq!(settings.get("docker", "zeta")?, Some("3".to_string()));
    assert_eq!(
        settings.list("docker")?,
        vec![
            ("alpha".to_string(), "2".to_string()),
            ("zeta".to_string(), "3".to_string()),
        ]
    );

    settings.delete("docker", "alpha")?;
    assert_eq!(settings.get("docker", "alpha")?, None);
    assert!(settings.list("docker")?.iter().all(|(k, _)| k != "alpha"));
    Ok(())
}

#[test]
fn plugin_settings_isolation_between_plugins_and_fk_violation() -> StorageResult<()> {
    let (_dir, db) = temp_db();
    let settings = db.plugin_settings_repo();
    assert!(
        settings.set("ghost", "k", "v").is_err(),
        "FK violation for missing plugin"
    );

    db.plugin_repo().upsert(&record("a"))?;
    db.plugin_repo().upsert(&record("b"))?;
    settings.set("a", "shared", "one")?;
    settings.set("b", "shared", "two")?;
    assert_eq!(settings.get("a", "shared")?, Some("one".to_string()));
    assert_eq!(settings.get("b", "shared")?, Some("two".to_string()));
    Ok(())
}
