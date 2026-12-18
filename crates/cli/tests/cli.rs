use rex_explorer_cli::commands;
use rex_explorer_core::registry::Registry;
use rex_explorer_storage::Database;
use rex_explorer_storage::store_impl::SqliteStore;
use std::path::PathBuf;

pub struct TestApp {
    _dir: tempfile::TempDir,
    pub registry: Registry,
}

pub fn test_app() -> TestApp {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Database::open(&dir.path().join("t.sqlite")).unwrap();
    db.migrate().unwrap();
    let store = SqliteStore::new(db);
    TestApp {
        _dir: dir,
        registry: Registry::new(Box::new(store)),
    }
}

fn make_proj_dir(base: &std::path::Path, name: &str) -> PathBuf {
    let p = base.join(name);
    std::fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn add_list_json_roundtrip() {
    let app = test_app();
    let scratch = tempfile::tempdir().unwrap();
    let dir = make_proj_dir(scratch.path(), "sandx");

    let added = commands::add(&app.registry, &dir, None).unwrap();
    let json = commands::list_json(&app.registry).unwrap();
    assert!(json.contains(added.id.to_string().as_str()));
    assert!(json.contains("sandx"));
}

#[test]
fn add_twice_single_row() {
    let app = test_app();
    let scratch = tempfile::tempdir().unwrap();
    let dir = make_proj_dir(scratch.path(), "dup");

    let p1 = commands::add(&app.registry, &dir, None).unwrap();
    let p2 = commands::add(&app.registry, &dir, None).unwrap();
    assert_eq!(p1.id, p2.id);
    assert_eq!(app.registry.list().unwrap().len(), 1);
}

#[test]
fn search_filters_by_name() {
    let app = test_app();
    let scratch = tempfile::tempdir().unwrap();
    let alpha = make_proj_dir(scratch.path(), "alpha-app");
    let beta = make_proj_dir(scratch.path(), "beta-tool");
    commands::add(&app.registry, &alpha, None).unwrap();
    commands::add(&app.registry, &beta, None).unwrap();

    let hits = commands::search(&app.registry, "alpha").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].name, "alpha-app");
}

#[test]
fn open_updates_last_opened() {
    let app = test_app();
    let scratch = tempfile::tempdir().unwrap();
    let dir = make_proj_dir(scratch.path(), "openable");
    let p = commands::add(&app.registry, &dir, None).unwrap();
    assert!(p.last_opened_at.is_none());

    commands::open(&app.registry, &p.name).unwrap();
    let after = app.registry.get(p.id).unwrap();
    assert!(after.last_opened_at.is_some());
}

#[test]
fn open_missing_project_errors() {
    let app = test_app();
    assert!(commands::open(&app.registry, "no-such").is_err());
}

#[test]
fn remove_then_list_empty() {
    let app = test_app();
    let scratch = tempfile::tempdir().unwrap();
    let dir = make_proj_dir(scratch.path(), "temp");
    let p = commands::add(&app.registry, &dir, None).unwrap();
    commands::remove(&app.registry, &p.id).unwrap();
    assert!(app.registry.list().unwrap().is_empty());
}

#[test]
fn favorite_toggle_roundtrip() {
    let app = test_app();
    let scratch = tempfile::tempdir().unwrap();
    let dir = make_proj_dir(scratch.path(), "fav");
    let p = commands::add(&app.registry, &dir, None).unwrap();
    commands::favorite(&app.registry, &p.id, true).unwrap();
    assert!(app.registry.get(p.id).unwrap().favorite);
}

#[test]
fn resolve_by_id_and_exact_name() {
    let app = test_app();
    let scratch = tempfile::tempdir().unwrap();
    let alpha = make_proj_dir(scratch.path(), "alpha-app");
    let alphabet = make_proj_dir(scratch.path(), "alphabet");
    commands::add(&app.registry, &alpha, None).unwrap();
    commands::add(&app.registry, &alphabet, None).unwrap();

    let p = commands::resolve(&app.registry, "alpha-app").unwrap();
    assert_eq!(p.name, "alpha-app");
    let by_id = commands::resolve(&app.registry, &p.id.to_string()).unwrap();
    assert_eq!(by_id.id, p.id, "info must resolve by project ID");
    assert!(
        commands::resolve(&app.registry, "al").is_err(),
        "ambiguous substring must not resolve"
    );
}

#[test]
fn rename_keeps_id_and_path() {
    let app = test_app();
    let scratch = tempfile::tempdir().unwrap();
    let dir = make_proj_dir(scratch.path(), "old-name");
    let added = commands::add(&app.registry, &dir, None).unwrap();

    let renamed = commands::rename(&app.registry, "old-name", "new-name").unwrap();
    assert_eq!(renamed.id, added.id, "id must stay stable");
    assert_eq!(renamed.root_path, added.root_path);
    assert_eq!(renamed.name, "new-name");
    // Resolving by the old name fails; the new name and id both work.
    assert!(commands::resolve(&app.registry, "old-name").is_err());
    assert_eq!(
        commands::resolve(&app.registry, "new-name").unwrap().id,
        added.id
    );
    assert_eq!(
        commands::resolve(&app.registry, &added.id.to_string())
            .unwrap()
            .name,
        "new-name"
    );
}

#[test]
fn rename_rejects_empty_and_unknown_project() {
    let app = test_app();
    let scratch = tempfile::tempdir().unwrap();
    let dir = make_proj_dir(scratch.path(), "keep");
    let added = commands::add(&app.registry, &dir, None).unwrap();
    assert!(commands::rename(&app.registry, "keep", "  ").is_err());
    assert!(commands::rename(&app.registry, "ghost", "x").is_err());
    assert_eq!(app.registry.get(added.id).unwrap().name, "keep");
}
