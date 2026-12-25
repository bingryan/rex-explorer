use rex_explorer_storage::{AgentCommit, AgentPane, Database};
use rusqlite::Connection;

fn temp_db() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("database.sqlite");
    (dir, path)
}

fn pane(block: &str, session: &str, worktree: &str, ts: i64) -> AgentPane {
    AgentPane {
        block_id: block.to_string(),
        session_id: Some(session.to_string()),
        agent: "claude".to_string(),
        cwd: Some(worktree.to_string()),
        worktree_path: worktree.to_string(),
        repo_root: worktree.to_string(),
        status: Some("working".to_string()),
        first_seen: ts,
        last_seen: ts,
        closed_at: None,
    }
}

fn commit(repo: &str, sha: &str, agent: &str, session: &str, at: i64) -> AgentCommit {
    AgentCommit {
        repo_root: repo.to_string(),
        sha: sha.to_string(),
        agent: agent.to_string(),
        session_id: session.to_string(),
        block_id: None,
        cwd: repo.to_string(),
        branch: Some("main".to_string()),
        recorded_at: at,
        line_ordinal: 0,
        alias_of: None,
    }
}

fn alias_commit(
    repo: &str,
    sha: &str,
    source: &str,
    agent: &str,
    session: &str,
    at: i64,
) -> AgentCommit {
    let mut row = commit(repo, sha, agent, session, at);
    row.alias_of = Some(source.to_string());
    row
}

#[test]
fn migration_v5_is_append_only_and_preserves_v4_rows() {
    let (_dir, path) = temp_db();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
             CREATE TABLE projects (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, description TEXT,
                root_path TEXT NOT NULL UNIQUE, created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL, last_opened_at TEXT,
                favorite INTEGER NOT NULL DEFAULT 0,
                available INTEGER NOT NULL DEFAULT 1,
                metadata TEXT NOT NULL DEFAULT '{}'
             );
             CREATE TABLE favorites (project_id TEXT PRIMARY KEY, created_at TEXT NOT NULL);
             CREATE TABLE repositories (
                id TEXT PRIMARY KEY, root_path TEXT NOT NULL UNIQUE,
                remote_url TEXT, default_branch TEXT,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE project_repositories (
                project_id TEXT NOT NULL, repository_id TEXT NOT NULL,
                PRIMARY KEY (project_id, repository_id)
             );
             CREATE TABLE sessions (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, name TEXT NOT NULL,
                kind TEXT NOT NULL, external_id TEXT,
                active INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES
                (1, '2026-01-01T00:00:00Z'), (2, '2026-01-01T00:00:00Z'),
                (3, '2026-01-01T00:00:00Z'), (4, '2026-01-01T00:00:00Z');
             INSERT INTO projects (id, name, root_path, created_at, updated_at)
                VALUES ('p1', 'Project', '/tmp/project', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO repositories (id, root_path, created_at, updated_at)
                VALUES ('r1', '/tmp/project', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO project_repositories (project_id, repository_id) VALUES ('p1', 'r1');
             INSERT INTO sessions (id, project_id, name, kind, created_at, updated_at)
                VALUES ('s1', 'p1', 'Session', 'rex', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
        )
        .unwrap();
    }
    {
        let mut db = Database::open(&path).unwrap();
        db.migrate().unwrap();
        db.agent_repo()
            .upsert_pane(&pane("block-a", "sess-a", "/repo", 10))
            .unwrap();
        assert!(db.agent_repo().pane_for_block("block-a").unwrap().is_some());
    }
    {
        let conn = Connection::open(&path).unwrap();
        let max: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(max, 6);
        let project: String = conn
            .query_row("SELECT name FROM projects WHERE id = 'p1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(project, "Project");
        let session: String = conn
            .query_row("SELECT id FROM sessions WHERE id = 's1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(session, "s1");
    }
}

#[test]
fn pane_upsert_preserves_first_seen_and_reopens_closed_panes() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    repo.upsert_pane(&pane("block-a", "sess-a", "/repo", 100))
        .unwrap();
    let mut updated = pane("block-a", "sess-a", "/repo", 200);
    updated.status = Some("idle".to_string());
    updated.last_seen = 250;
    repo.upsert_pane(&updated).unwrap();
    let stored = repo.pane_for_block("block-a").unwrap().unwrap();
    assert_eq!(stored.first_seen, 100);
    assert_eq!(stored.last_seen, 250);
    assert_eq!(stored.status.as_deref(), Some("idle"));
    assert_eq!(stored.closed_at, None);

    repo.mark_closed("block-a", 300).unwrap();
    assert!(repo.panes_for_worktree("/repo").unwrap().is_empty());
    assert_eq!(repo.all_panes().unwrap().len(), 1);
    let mut reopened = pane("block-a", "sess-a", "/repo", 400);
    reopened.last_seen = 400;
    repo.upsert_pane(&reopened).unwrap();
    let stored = repo.pane_for_block("block-a").unwrap().unwrap();
    assert_eq!(stored.closed_at, None);
    assert_eq!(stored.first_seen, 100);
    assert_eq!(repo.panes_for_worktree("/repo").unwrap().len(), 1);
}

#[test]
fn first_witness_wins_and_block_id_fills_once() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    repo.record_commit(&commit("/repo", "sha1", "claude", "s1", 10))
        .unwrap();
    let mut second = commit("/repo", "sha1", "omp", "s2", 20);
    second.branch = Some("feature".to_string());
    second.block_id = Some("block-b".to_string());
    repo.record_commit(&second).unwrap();
    let stored = repo.attribution("/repo", "sha1").unwrap().unwrap();
    assert_eq!(stored.agent, "claude");
    assert_eq!(stored.session_id, "s1");
    assert_eq!(stored.branch.as_deref(), Some("main"));
    assert_eq!(stored.recorded_at, 10);
    assert_eq!(stored.block_id.as_deref(), Some("block-b"));

    assert!(!repo.resolve_pane("/repo", "sha1", "block-a").unwrap());
    assert!(!repo.resolve_pane("/repo", "sha1", "block-c").unwrap());
    assert!(!repo.resolve_pane("/repo", "missing", "block-a").unwrap());
    let mut third = commit("/repo", "sha1", "codex", "s3", 30);
    third.block_id = Some("block-c".to_string());
    repo.record_commit(&third).unwrap();
    let stored = repo.attribution("/repo", "sha1").unwrap().unwrap();
    assert_eq!(stored.agent, "claude");
    assert_eq!(stored.session_id, "s1");
    assert_eq!(stored.block_id.as_deref(), Some("block-b"));

    // resolve_pane fills an unattributed row once and is never rewritten.
    repo.record_commit(&commit("/repo", "sha3", "omp", "s3", 50))
        .unwrap();
    assert!(repo.resolve_pane("/repo", "sha3", "block-a").unwrap());
    assert!(!repo.resolve_pane("/repo", "sha3", "block-c").unwrap());
    let mut later = commit("/repo", "sha3", "codex", "s4", 60);
    later.block_id = Some("block-c".to_string());
    repo.record_commit(&later).unwrap();
    let stored = repo.attribution("/repo", "sha3").unwrap().unwrap();
    assert_eq!(stored.agent, "omp");
    assert_eq!(stored.session_id, "s3");
    assert_eq!(stored.block_id.as_deref(), Some("block-a"));

    // A row recorded with a new block_id already resolved keeps that id.
    let mut fresh = commit("/repo", "sha2", "omp", "s2", 30);
    fresh.block_id = Some("block-new".to_string());
    repo.record_commit(&fresh).unwrap();
    let mut rerun = commit("/repo", "sha2", "omp", "s2", 40);
    rerun.block_id = Some("block-other".to_string());
    repo.record_commit(&rerun).unwrap();
    assert_eq!(
        repo.attribution("/repo", "sha2")
            .unwrap()
            .unwrap()
            .block_id
            .as_deref(),
        Some("block-new")
    );
}

#[test]
fn upsert_pane_inserts_new_block() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    repo.upsert_pane(&pane("block-a", "sess-a", "/repo", 10))
        .unwrap();
    let stored = repo.pane_for_block("block-a").unwrap().unwrap();
    assert_eq!(stored.session_id.as_deref(), Some("sess-a"));
    assert_eq!(stored.first_seen, 10);
}

#[test]
fn upsert_pane_same_session_leaves_attribution_untouched() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    repo.upsert_pane(&pane("block-a", "sess-a", "/repo", 10))
        .unwrap();
    repo.record_commit(&commit("/repo", "sha1", "claude", "sess-a", 10))
        .unwrap();
    assert!(repo.resolve_pane("/repo", "sha1", "block-a").unwrap());
    let mut same = pane("block-a", "sess-a", "/repo", 20);
    same.status = Some("idle".to_string());
    repo.upsert_pane(&same).unwrap();
    let stored = repo.attribution("/repo", "sha1").unwrap().unwrap();
    assert_eq!(stored.block_id.as_deref(), Some("block-a"));
    assert_eq!(stored.session_id, "sess-a");
}

#[test]
fn upsert_pane_changed_session_clears_old_block_attribution() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    repo.upsert_pane(&pane("block-a", "sess-old", "/repo", 10))
        .unwrap();
    repo.record_commit(&commit("/repo", "sha1", "claude", "sess-old", 10))
        .unwrap();
    assert!(repo.resolve_pane("/repo", "sha1", "block-a").unwrap());
    repo.upsert_pane(&pane("block-a", "sess-new", "/repo", 20))
        .unwrap();
    let stored = repo.attribution("/repo", "sha1").unwrap().unwrap();
    assert_eq!(stored.block_id, None);
    assert_eq!(stored.session_id, "sess-old");
    let current = repo.pane_for_block("block-a").unwrap().unwrap();
    assert_eq!(current.session_id.as_deref(), Some("sess-new"));
}

#[test]
fn upsert_pane_reuse_leaves_other_blocks_attributed() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    repo.upsert_pane(&pane("block-a", "sess-a", "/repo", 10))
        .unwrap();
    repo.upsert_pane(&pane("block-b", "sess-b", "/repo", 10))
        .unwrap();
    repo.record_commit(&commit("/repo", "sha-a", "claude", "sess-a", 10))
        .unwrap();
    repo.record_commit(&commit("/repo", "sha-b", "claude", "sess-b", 10))
        .unwrap();
    assert!(repo.resolve_pane("/repo", "sha-a", "block-a").unwrap());
    assert!(repo.resolve_pane("/repo", "sha-b", "block-b").unwrap());
    repo.upsert_pane(&pane("block-a", "sess-a2", "/repo", 20))
        .unwrap();
    assert_eq!(
        repo.attribution("/repo", "sha-a")
            .unwrap()
            .unwrap()
            .block_id,
        None
    );
    let other = repo.attribution("/repo", "sha-b").unwrap().unwrap();
    assert_eq!(other.block_id.as_deref(), Some("block-b"));
    assert_eq!(other.session_id, "sess-b");
}

#[test]
fn commits_for_session_and_block_are_ordered() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    repo.record_commit(&commit("/repo", "sha1", "claude", "s1", 10))
        .unwrap();
    repo.record_commit(&commit("/repo", "sha2", "claude", "s1", 20))
        .unwrap();
    repo.record_commit(&commit("/repo", "sha3", "omp", "s2", 30))
        .unwrap();
    let session: Vec<String> = repo
        .commits_for_session("s1")
        .unwrap()
        .into_iter()
        .map(|row| row.sha)
        .collect();
    assert_eq!(session, vec!["sha1", "sha2"]);
    repo.resolve_pane("/repo", "sha1", "block-a").unwrap();
    repo.resolve_pane("/repo", "sha3", "block-a").unwrap();
    let block: Vec<String> = repo
        .commits_for_block("block-a")
        .unwrap()
        .into_iter()
        .map(|row| row.sha)
        .collect();
    assert_eq!(block, vec!["sha3", "sha1"]);
    assert_eq!(repo.commits_for_repo("/repo").unwrap().len(), 3);
    assert_eq!(repo.all_commits().unwrap().len(), 3);
}

#[test]
fn prune_drops_only_expired_rows_and_caps_commits_at_5000() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    let now = 1_000_000_000i64;
    let day = 86_400i64;
    repo.record_commit(&commit("/repo", "old", "claude", "s1", now - 91 * day))
        .unwrap();
    repo.record_commit(&commit("/repo", "recent", "claude", "s1", now - 10 * day))
        .unwrap();
    repo.upsert_pane(&pane("block-old", "s-old", "/repo", now - 9 * day))
        .unwrap();
    repo.mark_closed("block-old", now - 8 * day).unwrap();
    repo.upsert_pane(&pane("block-new", "s-new", "/repo", now - 2 * day))
        .unwrap();
    repo.mark_closed("block-new", now - day).unwrap();
    repo.upsert_pane(&pane("block-live", "s-live", "/repo", now - 30 * day))
        .unwrap();
    repo.prune(now).unwrap();
    assert!(repo.attribution("/repo", "old").unwrap().is_none());
    assert!(repo.attribution("/repo", "recent").unwrap().is_some());
    assert!(repo.pane_for_block("block-old").unwrap().is_none());
    assert!(repo.pane_for_block("block-new").unwrap().is_some());
    assert!(repo.pane_for_block("block-live").unwrap().is_some());

    for index in 0..5005u32 {
        repo.record_commit(&commit(
            "/cap",
            &format!("{index:040x}"),
            "claude",
            "s-cap",
            now - 100 + i64::from(index),
        ))
        .unwrap();
    }
    repo.prune(now).unwrap();
    let rows = repo.commits_for_repo("/cap").unwrap();
    assert_eq!(rows.len(), 5000);
    assert!(
        repo.attribution("/cap", &format!("{:040x}", 0))
            .unwrap()
            .is_none()
    );
    assert!(
        repo.attribution("/cap", &format!("{:040x}", 5004))
            .unwrap()
            .is_some()
    );
}

#[test]
fn meta_round_trips() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    assert_eq!(repo.meta_get("last_prune").unwrap(), None);
    repo.meta_set("last_prune", "123").unwrap();
    assert_eq!(repo.meta_get("last_prune").unwrap().as_deref(), Some("123"));
    repo.meta_set("last_prune", "456").unwrap();
    assert_eq!(repo.meta_get("last_prune").unwrap().as_deref(), Some("456"));
}

#[test]
fn session_commits_order_by_line_ordinal_not_mtime_or_sha() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let mut first = commit("/repo", "aaaa1111", "claude", "sess-a", 100);
    first.line_ordinal = 20;
    let mut second = commit("/repo", "ffff2222", "claude", "sess-a", 200);
    second.line_ordinal = 10;
    // A later mtime and a lexicographically smaller sha must not beat the
    // chronological line ordinal.
    let mut third = commit("/repo", "00003333", "claude", "sess-a", 300);
    third.line_ordinal = 30;
    let repo = db.agent_repo();
    repo.record_commit(&first).unwrap();
    repo.record_commit(&second).unwrap();
    repo.record_commit(&third).unwrap();
    let rows = repo.commits_for_session("sess-a").unwrap();
    assert_eq!(
        rows.iter().map(|row| row.sha.as_str()).collect::<Vec<_>>(),
        vec!["ffff2222", "aaaa1111", "00003333"]
    );
    assert_eq!(rows[0].line_ordinal, 10);
    assert_eq!(rows[1].line_ordinal, 20);
    assert_eq!(rows[2].line_ordinal, 30);
}

#[test]
fn reconciles_intermediate_v5_database_without_line_ordinal() {
    let (_dir, path) = temp_db();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
             INSERT INTO schema_migrations (version, applied_at) VALUES
                (1, '2026-01-01T00:00:00Z'), (2, '2026-01-01T00:00:00Z'),
                (3, '2026-01-01T00:00:00Z'), (4, '2026-01-01T00:00:00Z'),
                (5, '2026-01-01T00:00:00Z');
             CREATE TABLE agent_commits (
                repo_root TEXT NOT NULL,
                sha TEXT NOT NULL,
                agent TEXT NOT NULL,
                session_id TEXT NOT NULL,
                block_id TEXT,
                cwd TEXT NOT NULL,
                branch TEXT,
                recorded_at INTEGER NOT NULL,
                PRIMARY KEY (repo_root, sha)
             );
             CREATE TABLE agent_panes (
                block_id TEXT PRIMARY KEY,
                session_id TEXT,
                agent TEXT NOT NULL,
                cwd TEXT,
                worktree_path TEXT NOT NULL,
                repo_root TEXT NOT NULL,
                status TEXT,
                first_seen INTEGER NOT NULL,
                last_seen INTEGER NOT NULL,
                closed_at INTEGER
             );
             CREATE TABLE agent_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO agent_commits
                (repo_root, sha, agent, session_id, block_id, cwd, branch, recorded_at)
                VALUES ('/repo', 'abcd1234', 'claude', 'sess-a', NULL, '/repo', 'main', 100);",
        )
        .unwrap();
    }
    {
        let mut db = Database::open(&path).unwrap();
        db.migrate().unwrap();
        let rows = db.agent_repo().commits_for_repo("/repo").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].sha, "abcd1234");
        assert_eq!(rows[0].line_ordinal, 0);
        assert_eq!(db.agent_repo().all_commits().unwrap().len(), 1);
        // First witness wins: re-recording the row keeps the migrated value.
        let mut row = commit("/repo", "abcd1234", "claude", "sess-a", 200);
        row.line_ordinal = 7;
        db.agent_repo().record_commit(&row).unwrap();
        assert_eq!(db.agent_repo().all_commits().unwrap()[0].line_ordinal, 0);
    }
    {
        let conn = Connection::open(&path).unwrap();
        let mut stmt = conn.prepare("PRAGMA table_info(agent_commits)").unwrap();
        let has_column = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .any(|name| name.unwrap() == "line_ordinal");
        assert!(has_column);
    }
    {
        // Second migrate is a no-op.
        let mut db = Database::open(&path).unwrap();
        db.migrate().unwrap();
        let rows = db.agent_repo().all_commits().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].line_ordinal, 0);
    }
}

#[test]
fn migration_v6_adds_alias_of_and_preserves_v5_rows() {
    let (_dir, path) = temp_db();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
             INSERT INTO schema_migrations (version, applied_at) VALUES
                (1, '2026-01-01T00:00:00Z'), (2, '2026-01-01T00:00:00Z'),
                (3, '2026-01-01T00:00:00Z'), (4, '2026-01-01T00:00:00Z'),
                (5, '2026-01-01T00:00:00Z');
             CREATE TABLE agent_commits (
                repo_root TEXT NOT NULL,
                sha TEXT NOT NULL,
                agent TEXT NOT NULL,
                session_id TEXT NOT NULL,
                block_id TEXT,
                cwd TEXT NOT NULL,
                branch TEXT,
                recorded_at INTEGER NOT NULL,
                line_ordinal INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (repo_root, sha)
             );
             INSERT INTO agent_commits
                (repo_root, sha, agent, session_id, block_id, cwd, branch, recorded_at, line_ordinal)
                VALUES ('/repo', 'abcd1234', 'claude', 'sess-a', NULL, '/repo', 'main', 100, 3);",
        )
        .unwrap();
    }
    {
        let mut db = Database::open(&path).unwrap();
        db.migrate().unwrap();
        let rows = db.agent_repo().all_commits().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].sha, "abcd1234");
        assert_eq!(rows[0].line_ordinal, 3);
        assert_eq!(rows[0].alias_of, None);
    }
    {
        let conn = Connection::open(&path).unwrap();
        let max: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(max, 6);
        let mut stmt = conn.prepare("PRAGMA table_info(agent_commits)").unwrap();
        let has_column = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .any(|name| name.unwrap() == "alias_of");
        assert!(has_column);
    }
}

#[test]
fn reconciles_recorded_v6_database_missing_alias_of() {
    let (_dir, path) = temp_db();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
             INSERT INTO schema_migrations (version, applied_at) VALUES
                (1, '2026-01-01T00:00:00Z'), (2, '2026-01-01T00:00:00Z'),
                (3, '2026-01-01T00:00:00Z'), (4, '2026-01-01T00:00:00Z'),
                (5, '2026-01-01T00:00:00Z'), (6, '2026-01-01T00:00:00Z');
             CREATE TABLE agent_commits (
                repo_root TEXT NOT NULL,
                sha TEXT NOT NULL,
                agent TEXT NOT NULL,
                session_id TEXT NOT NULL,
                block_id TEXT,
                cwd TEXT NOT NULL,
                branch TEXT,
                recorded_at INTEGER NOT NULL,
                line_ordinal INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (repo_root, sha)
             );
             INSERT INTO agent_commits
                (repo_root, sha, agent, session_id, block_id, cwd, branch, recorded_at, line_ordinal)
                VALUES ('/repo', 'abcd1234', 'claude', 'sess-a', NULL, '/repo', 'main', 100, 0);",
        )
        .unwrap();
    }
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let rows = db.agent_repo().all_commits().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].alias_of, None);
    let conn = Connection::open(&path).unwrap();
    let mut stmt = conn.prepare("PRAGMA table_info(agent_commits)").unwrap();
    let has_column = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .any(|name| name.unwrap() == "alias_of");
    assert!(has_column);
}

#[test]
fn record_alias_inserts_and_never_overwrites_an_existing_row() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    assert!(
        repo.record_alias(&alias_commit(
            "/repo", "main1", "branch1", "claude", "s1", 10
        ))
        .unwrap()
    );
    assert!(
        !repo
            .record_alias(&alias_commit("/repo", "main1", "branch2", "omp", "s2", 20))
            .unwrap()
    );
    let stored = repo.attribution("/repo", "main1").unwrap().unwrap();
    assert_eq!(stored.alias_of.as_deref(), Some("branch1"));
    assert_eq!(stored.agent, "claude");
    assert_eq!(stored.session_id, "s1");
    assert_eq!(stored.recorded_at, 10);

    repo.record_commit(&commit("/repo", "main2", "claude", "s1", 10))
        .unwrap();
    assert!(
        !repo
            .record_alias(&alias_commit("/repo", "main2", "branch3", "omp", "s2", 20))
            .unwrap()
    );
    let stored = repo.attribution("/repo", "main2").unwrap().unwrap();
    assert_eq!(stored.alias_of, None);
    assert_eq!(stored.agent, "claude");
    assert_eq!(stored.recorded_at, 10);
}

#[test]
fn record_commit_replaces_alias_row_and_clears_alias_of() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    repo.record_alias(&alias_commit(
        "/repo",
        "main1",
        "branch1",
        "omp",
        "old-session",
        10,
    ))
    .unwrap();
    let mut real = commit("/repo", "main1", "claude", "new-session", 20);
    real.cwd = "/repo/new".to_string();
    real.branch = Some("main".to_string());
    real.line_ordinal = 7;
    repo.record_commit(&real).unwrap();
    let stored = repo.attribution("/repo", "main1").unwrap().unwrap();
    assert_eq!(stored.alias_of, None);
    assert_eq!(stored.agent, "claude");
    assert_eq!(stored.session_id, "new-session");
    assert_eq!(stored.cwd, "/repo/new");
    assert_eq!(stored.branch.as_deref(), Some("main"));
    assert_eq!(stored.recorded_at, 20);
    assert_eq!(stored.line_ordinal, 7);
}

#[test]
fn upsert_pane_session_change_clears_block_id_on_alias_rows() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    repo.upsert_pane(&pane("block-a", "sess-old", "/repo", 10))
        .unwrap();
    repo.record_alias(&alias_commit(
        "/repo", "main1", "branch1", "claude", "sess-old", 10,
    ))
    .unwrap();
    assert!(repo.resolve_pane("/repo", "main1", "block-a").unwrap());
    assert_eq!(
        repo.attribution("/repo", "main1")
            .unwrap()
            .unwrap()
            .block_id
            .as_deref(),
        Some("block-a")
    );
    repo.upsert_pane(&pane("block-a", "sess-new", "/repo", 20))
        .unwrap();
    let stored = repo.attribution("/repo", "main1").unwrap().unwrap();
    assert_eq!(stored.block_id, None);
    assert_eq!(stored.session_id, "sess-old");
    assert_eq!(stored.alias_of.as_deref(), Some("branch1"));
}

#[test]
fn prune_keeps_and_drops_alias_rows_by_recorded_at() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    db.migrate().unwrap();
    let repo = db.agent_repo();
    let now = 1_000_000_000i64;
    let day = 86_400i64;
    repo.record_alias(&alias_commit(
        "/repo",
        "main-old",
        "branch-old",
        "claude",
        "s1",
        now - 91 * day,
    ))
    .unwrap();
    repo.record_alias(&alias_commit(
        "/repo",
        "main-recent",
        "branch-recent",
        "claude",
        "s1",
        now - 10 * day,
    ))
    .unwrap();
    repo.prune(now).unwrap();
    assert!(repo.attribution("/repo", "main-old").unwrap().is_none());
    let recent = repo.attribution("/repo", "main-recent").unwrap().unwrap();
    assert_eq!(recent.alias_of.as_deref(), Some("branch-recent"));
}
