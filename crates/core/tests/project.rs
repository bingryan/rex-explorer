use chrono::Utc;
use rex_explorer_core::error::Result;
use rex_explorer_core::project::Project;

fn dir_name(p: &std::path::Path) -> String {
    p.file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| p.to_string_lossy().to_string())
}

#[test]
fn new_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::new(dir.path().to_path_buf(), None).unwrap();
    assert_eq!(p.name, dir_name(dir.path()));
    assert!(p.description.is_none());
    assert!(p.last_opened_at.is_none());
    assert!(!p.favorite);
    assert!(p.available);
    assert_eq!(p.metadata, serde_json::Value::Null);
    assert_eq!(p.created_at.date_naive(), Utc::now().date_naive());
    assert_eq!(p.updated_at, p.created_at);
}

#[test]
fn new_generates_distinct_uuids() {
    let dir = tempfile::tempdir().unwrap();
    let p1 = Project::new(dir.path().to_path_buf(), None).unwrap();
    let p2 = Project::new(dir.path().to_path_buf(), None).unwrap();
    assert_ne!(p1.id, p2.id, "two registrations must get distinct UUIDs");
}

#[test]
fn rename_keeps_id() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let mut p = Project::new(dir.path().to_path_buf(), None)?;
    let id_before = p.id;
    p.rename("new-name");
    assert_eq!(p.name, "new-name");
    assert_eq!(p.id, id_before, "project ID must be stable across rename");
    assert!(p.updated_at >= p.created_at);
    Ok(())
}

#[test]
fn explicit_name_wins() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::new(dir.path().to_path_buf(), Some("custom".into())).unwrap();
    assert_eq!(p.name, "custom");
}
