use std::path::Path;

use rusqlite::Connection;

use crate::agent_repo;
use crate::contribution_repo;
use crate::error::Result;
use crate::plugin_repo;
use crate::project_repo;
use crate::repository_repo;
use crate::session_repo;

pub struct Database {
    conn: Connection,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // The panel, CLI, and plugin collection open this file concurrently:
        // wait up to 5s for a locked writer instead of failing immediately
        // with SQLITE_BUSY.
        conn.pragma_update(None, "busy_timeout", 5000)?;
        Ok(Self { conn })
    }

    pub fn migrate(&mut self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at TEXT NOT NULL
        )",
        )?;
        let latest: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )?;
        for (version, sql) in migrations::MIGRATIONS.iter().enumerate() {
            let v = (version + 1) as i64;
            if v <= latest {
                continue;
            }
            let tx = self.conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                rusqlite::params![v, chrono::Utc::now().to_rfc3339()],
            )?;
            tx.commit()?;
            tracing::info!(version = v, "applied migration");
        }
        self.reconcile_v5_schema()?;
        self.reconcile_v6_schema()?;
        Ok(())
    }

    /// Reconcile v5-introduced table shapes for databases that recorded v5
    /// from an earlier in-place revision of the migration text and would
    /// otherwise skip the append-only entry forever.
    fn reconcile_v5_schema(&mut self) -> Result<()> {
        let applied: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version >= 5)",
            [],
            |row| row.get(0),
        )?;
        if !applied {
            return Ok(());
        }
        const V5_COLUMNS: &[(&str, &str, &str)] = &[(
            "agent_commits",
            "line_ordinal",
            "ALTER TABLE agent_commits ADD COLUMN line_ordinal INTEGER NOT NULL DEFAULT 0",
        )];
        for (table, column, ddl) in V5_COLUMNS {
            ensure_column(&mut self.conn, table, column, ddl)?;
        }
        Ok(())
    }

    /// Reconcile the v6 `agent_commits.alias_of` column so a database that
    /// somehow recorded v6 from an earlier revision still gets the column.
    fn reconcile_v6_schema(&mut self) -> Result<()> {
        let applied: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version >= 6)",
            [],
            |row| row.get(0),
        )?;
        if !applied {
            return Ok(());
        }
        ensure_column(
            &mut self.conn,
            "agent_commits",
            "alias_of",
            "ALTER TABLE agent_commits ADD COLUMN alias_of TEXT",
        )?;
        Ok(())
    }

    /// Enable foreign key enforcement. Call after open.
    pub fn enable_foreign_keys(&self) -> Result<()> {
        self.conn.pragma_update(None, "foreign_keys", "ON")?;
        Ok(())
    }

    pub fn query_scalar(&self, sql: &str) -> Result<i64> {
        let v: i64 = self.conn.query_row(sql, [], |r| r.get(0))?;
        Ok(v)
    }

    pub fn project_repo(&self) -> project_repo::ProjectRepo<'_> {
        project_repo::ProjectRepo::new(&self.conn)
    }

    pub fn plugin_repo(&self) -> plugin_repo::PluginRepo<'_> {
        plugin_repo::PluginRepo::new(&self.conn)
    }

    pub fn plugin_settings_repo(&self) -> plugin_repo::PluginSettingsRepo<'_> {
        plugin_repo::PluginSettingsRepo::new(&self.conn)
    }

    pub fn contribution_repo(&self) -> contribution_repo::ContributionRepo<'_> {
        contribution_repo::ContributionRepo::new(&self.conn)
    }

    pub fn repository_repo(&self) -> repository_repo::RepositoryRepo<'_> {
        repository_repo::RepositoryRepo::new(&self.conn)
    }

    pub fn session_repo(&self) -> session_repo::SessionRepo<'_> {
        session_repo::SessionRepo::new(&self.conn)
    }

    pub fn agent_repo(&self) -> agent_repo::AgentRepo<'_> {
        agent_repo::AgentRepo::new(&self.conn)
    }
}

fn table_has_column(conn: &rusqlite::Connection, table: &str, column: &str) -> Result<bool> {
    // `table` and `column` are compile-time schema identifiers, never user
    // input; PRAGMA does not accept bound parameters.
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Add `column` to `table` when an already-applied migration predates it.
/// The probe and DDL run in their own transaction and are idempotent.
fn ensure_column(
    conn: &mut rusqlite::Connection,
    table: &str,
    column: &str,
    ddl: &str,
) -> Result<()> {
    if table_has_column(conn, table, column)? {
        return Ok(());
    }
    let tx = conn.transaction()?;
    if !table_has_column(&tx, table, column)? {
        tx.execute_batch(ddl)?;
        tracing::info!(table, column, "reconciled applied schema shape");
    }
    tx.commit()?;
    Ok(())
}

pub(crate) mod migrations {
    /// Ordered migration SQL. NEVER edit an applied entry — append only.
    pub const MIGRATIONS: &[&str] = &[
        // v1: initial projects table
        r#"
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
        "#,
        // v2: plugin registry and plugin-scoped settings
        r#"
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
        "#,
        // v3: persisted plugin UI contributions
        r#"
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
        "#,
        // v4: favorites table, multiple repositories, and sessions
        r#"
        CREATE TABLE favorites (
            project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
            created_at TEXT NOT NULL
        );
        INSERT OR IGNORE INTO favorites (project_id, created_at)
            SELECT id, updated_at FROM projects WHERE favorite = 1;

        CREATE TABLE repositories (
            id TEXT PRIMARY KEY,
            root_path TEXT NOT NULL UNIQUE,
            remote_url TEXT,
            default_branch TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE project_repositories (
            project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
            repository_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
            PRIMARY KEY (project_id, repository_id)
        );
        CREATE TABLE sessions (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
            name TEXT NOT NULL,
            kind TEXT NOT NULL,
            external_id TEXT,
            active INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX idx_project_repositories_project ON project_repositories(project_id);
        CREATE INDEX idx_sessions_project ON sessions(project_id);
        "#,
        // v5: transcript-derived agent witnesses, observed panes, and meta
        r#"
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
        CREATE INDEX idx_agent_commits_block ON agent_commits(block_id);
        CREATE INDEX idx_agent_commits_session ON agent_commits(session_id);
        CREATE INDEX idx_agent_commits_recorded ON agent_commits(recorded_at);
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
        CREATE INDEX idx_agent_panes_worktree ON agent_panes(worktree_path);
        CREATE TABLE agent_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        "#,
        // v6: patch-id alias provenance for squash-merged witnesses
        r#"
        ALTER TABLE agent_commits ADD COLUMN alias_of TEXT;
        "#,
    ];
}

pub use crate::error::Result as StorageResult;
