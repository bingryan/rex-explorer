//! Transcript-derived agent attribution storage: observed panes, witnessed
//! commits, and the small meta table used for cursors and pruning.

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::Result;

/// One witnessed commit row (the SHA printed in a transcript).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCommit {
    pub repo_root: String,
    pub sha: String,
    pub agent: String,
    pub session_id: String,
    pub block_id: Option<String>,
    pub cwd: String,
    pub branch: Option<String>,
    pub recorded_at: i64,
    /// Byte offset of the transcript line; chronological order within a
    /// transcript. `recorded_at` (file mtime) is only for retention pruning.
    pub line_ordinal: i64,
    /// The witnessed sha this row was derived from by patch-id matching;
    /// `None` marks a first-hand transcript witness.
    pub alias_of: Option<String>,
}

/// One observed agent pane (live or closed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPane {
    pub block_id: String,
    pub session_id: Option<String>,
    pub agent: String,
    pub cwd: Option<String>,
    pub worktree_path: String,
    pub repo_root: String,
    pub status: Option<String>,
    pub first_seen: i64,
    pub last_seen: i64,
    pub closed_at: Option<i64>,
}

const PANE_COLUMNS: &str = "block_id, session_id, agent, cwd, worktree_path, repo_root, status, \
                            first_seen, last_seen, closed_at";
const COMMIT_COLUMNS: &str =
    "repo_root, sha, agent, session_id, block_id, cwd, branch, recorded_at, line_ordinal, alias_of";

pub struct AgentRepo<'a> {
    conn: &'a Connection,
}

impl<'a> AgentRepo<'a> {
    pub(crate) fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Insert or refresh a pane. `first_seen` is preserved; a reappearing
    /// pane is reopened (`closed_at = NULL`). When an existing block changes
    /// session, commits attributed to that block under the old session lose
    /// their `block_id` in the same transaction so they re-resolve against
    /// the new owner or stay unattributed.
    pub fn upsert_pane(&self, pane: &AgentPane) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let previous_session: Option<Option<String>> = tx
            .query_row(
                "SELECT session_id FROM agent_panes WHERE block_id = ?1",
                params![pane.block_id],
                |row| row.get(0),
            )
            .optional()?;
        tx.execute(
            "INSERT INTO agent_panes (
                block_id, session_id, agent, cwd, worktree_path, repo_root, status,
                first_seen, last_seen, closed_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL)
             ON CONFLICT(block_id) DO UPDATE SET
                session_id = excluded.session_id,
                agent = excluded.agent,
                cwd = excluded.cwd,
                worktree_path = excluded.worktree_path,
                repo_root = excluded.repo_root,
                status = excluded.status,
                last_seen = excluded.last_seen,
                closed_at = NULL",
            params![
                pane.block_id,
                pane.session_id,
                pane.agent,
                pane.cwd,
                pane.worktree_path,
                pane.repo_root,
                pane.status,
                pane.first_seen,
                pane.last_seen,
            ],
        )?;
        if let Some(old_session) = previous_session
            && old_session != pane.session_id
        {
            tx.execute(
                "UPDATE agent_commits SET block_id = NULL
                 WHERE block_id = ?1 AND session_id IS NOT ?2",
                params![pane.block_id, pane.session_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Close a pane when it was not observed in the current poll.
    pub fn mark_closed(&self, block_id: &str, ts: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE agent_panes SET closed_at = ?1
             WHERE block_id = ?2 AND closed_at IS NULL",
            params![ts, block_id],
        )?;
        Ok(())
    }

    pub fn pane_for_block(&self, block_id: &str) -> Result<Option<AgentPane>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {PANE_COLUMNS} FROM agent_panes WHERE block_id = ?1"),
                params![block_id],
                row_to_pane,
            )
            .optional()?)
    }

    /// Live (not closed) panes in one worktree, most recently seen first.
    pub fn panes_for_worktree(&self, worktree_path: &str) -> Result<Vec<AgentPane>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {PANE_COLUMNS} FROM agent_panes
             WHERE worktree_path = ?1 AND closed_at IS NULL
             ORDER BY last_seen DESC, block_id"
        ))?;
        let rows = stmt
            .query_map(params![worktree_path], row_to_pane)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Every pane, live or closed, ordered by worktree then block id.
    pub fn all_panes(&self) -> Result<Vec<AgentPane>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {PANE_COLUMNS} FROM agent_panes ORDER BY worktree_path, block_id"
        ))?;
        let rows = stmt
            .query_map([], row_to_pane)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Insert or refresh a witnessed commit. The first witness wins: an
    /// existing first-hand row keeps its agent/session/cwd/branch/recorded_at
    /// and only fills `block_id` when it is still NULL. An existing alias row
    /// is replaced by the real witness and its `alias_of` cleared.
    pub fn record_commit(&self, commit: &AgentCommit) -> Result<()> {
        self.conn.execute(
            "INSERT INTO agent_commits (
                repo_root, sha, agent, session_id, block_id, cwd, branch, recorded_at,
                line_ordinal, alias_of
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(repo_root, sha) DO UPDATE SET
                block_id = COALESCE(agent_commits.block_id, excluded.block_id),
                agent = CASE WHEN agent_commits.alias_of IS NOT NULL
                    THEN excluded.agent ELSE agent_commits.agent END,
                session_id = CASE WHEN agent_commits.alias_of IS NOT NULL
                    THEN excluded.session_id ELSE agent_commits.session_id END,
                cwd = CASE WHEN agent_commits.alias_of IS NOT NULL
                    THEN excluded.cwd ELSE agent_commits.cwd END,
                branch = CASE WHEN agent_commits.alias_of IS NOT NULL
                    THEN excluded.branch ELSE agent_commits.branch END,
                recorded_at = CASE WHEN agent_commits.alias_of IS NOT NULL
                    THEN excluded.recorded_at ELSE agent_commits.recorded_at END,
                line_ordinal = CASE WHEN agent_commits.alias_of IS NOT NULL
                    THEN excluded.line_ordinal ELSE agent_commits.line_ordinal END,
                alias_of = CASE WHEN agent_commits.alias_of IS NOT NULL
                    THEN NULL ELSE agent_commits.alias_of END",
            params![
                commit.repo_root,
                commit.sha,
                commit.agent,
                commit.session_id,
                commit.block_id,
                commit.cwd,
                commit.branch,
                commit.recorded_at,
                commit.line_ordinal,
                commit.alias_of,
            ],
        )?;
        Ok(())
    }

    /// Insert a patch-id derived alias row only when no row exists yet for
    /// `(repo_root, sha)`, so a real witness is never clobbered. Returns true
    /// when the row was inserted.
    pub fn record_alias(&self, commit: &AgentCommit) -> Result<bool> {
        let changed = self.conn.execute(
            "INSERT INTO agent_commits (
                repo_root, sha, agent, session_id, block_id, cwd, branch, recorded_at,
                line_ordinal, alias_of
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(repo_root, sha) DO NOTHING",
            params![
                commit.repo_root,
                commit.sha,
                commit.agent,
                commit.session_id,
                commit.block_id,
                commit.cwd,
                commit.branch,
                commit.recorded_at,
                commit.line_ordinal,
                commit.alias_of,
            ],
        )?;
        Ok(changed > 0)
    }

    /// Fill `block_id` once for a witnessed commit. Returns true when the
    /// row was updated; an already-resolved row is never rewritten.
    pub fn resolve_pane(&self, repo_root: &str, sha: &str, block_id: &str) -> Result<bool> {
        if block_id.is_empty() {
            return Ok(false);
        }
        let changed = self.conn.execute(
            "UPDATE agent_commits SET block_id = ?3
             WHERE repo_root = ?1 AND sha = ?2 AND block_id IS NULL",
            params![repo_root, sha, block_id],
        )?;
        Ok(changed > 0)
    }

    pub fn commits_for_block(&self, block_id: &str) -> Result<Vec<AgentCommit>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COMMIT_COLUMNS} FROM agent_commits
             WHERE block_id = ?1
             ORDER BY recorded_at DESC, sha"
        ))?;
        let rows = stmt
            .query_map(params![block_id], row_to_commit)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Commits witnessed for one transcript session, earliest first.
    pub fn commits_for_session(&self, session_id: &str) -> Result<Vec<AgentCommit>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COMMIT_COLUMNS} FROM agent_commits
             WHERE session_id = ?1
             ORDER BY line_ordinal ASC, recorded_at ASC, sha"
        ))?;
        let rows = stmt
            .query_map(params![session_id], row_to_commit)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn commits_for_repo(&self, repo_root: &str) -> Result<Vec<AgentCommit>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COMMIT_COLUMNS} FROM agent_commits
             WHERE repo_root = ?1
             ORDER BY recorded_at DESC, sha"
        ))?;
        let rows = stmt
            .query_map(params![repo_root], row_to_commit)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn all_commits(&self) -> Result<Vec<AgentCommit>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COMMIT_COLUMNS} FROM agent_commits
             ORDER BY recorded_at DESC, sha"
        ))?;
        let rows = stmt
            .query_map([], row_to_commit)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn attribution(&self, repo_root: &str, sha: &str) -> Result<Option<AgentCommit>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {COMMIT_COLUMNS} FROM agent_commits
                     WHERE repo_root = ?1 AND sha = ?2"
                ),
                params![repo_root, sha],
                row_to_commit,
            )
            .optional()?)
    }

    /// Drop committed witnesses older than 90 days, closed panes older than
    /// 7 days, and commits beyond the newest 5,000 rows.
    pub fn prune(&self, now: i64) -> Result<()> {
        const DAY: i64 = 86_400;
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM agent_commits WHERE recorded_at < ?1",
            params![now - 90 * DAY],
        )?;
        tx.execute(
            "DELETE FROM agent_panes WHERE closed_at IS NOT NULL AND closed_at < ?1",
            params![now - 7 * DAY],
        )?;
        tx.execute(
            "DELETE FROM agent_commits WHERE rowid NOT IN (
                SELECT rowid FROM agent_commits
                ORDER BY recorded_at DESC, rowid DESC
                LIMIT 5000
            )",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn meta_get(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM agent_meta WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn meta_set(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO agent_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn meta_delete(&self, key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM agent_meta WHERE key = ?1", params![key])?;
        Ok(())
    }
}

fn row_to_pane(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentPane> {
    Ok(AgentPane {
        block_id: row.get(0)?,
        session_id: row.get(1)?,
        agent: row.get(2)?,
        cwd: row.get(3)?,
        worktree_path: row.get(4)?,
        repo_root: row.get(5)?,
        status: row.get(6)?,
        first_seen: row.get(7)?,
        last_seen: row.get(8)?,
        closed_at: row.get(9)?,
    })
}

fn row_to_commit(row: &rusqlite::Row<'_>) -> rusqlite::Result<AgentCommit> {
    Ok(AgentCommit {
        repo_root: row.get(0)?,
        sha: row.get(1)?,
        agent: row.get(2)?,
        session_id: row.get(3)?,
        block_id: row.get(4)?,
        cwd: row.get(5)?,
        branch: row.get(6)?,
        recorded_at: row.get(7)?,
        line_ordinal: row.get(8)?,
        alias_of: row.get(9)?,
    })
}
