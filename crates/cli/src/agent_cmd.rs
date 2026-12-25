//! `rex-explorer agent ...`: transcript-only attribution reads and sync.
//! No command here writes to a user repository (JSON contract in
//! `docs/cli-json.md`).

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::Subcommand;
use serde_json::{Value, json};

use rex_explorer_core::git::GitError;
use rex_explorer_core::git::repo::{Oid, discover, locate_worktree};
use rex_explorer_storage::{AgentPane, Database};

use crate::{Format, agent_sync, output};

#[derive(Subcommand)]
pub enum AgentCommands {
    /// List observed agent panes (live and closed)
    Panes,
    /// List transcript-witnessed commits for a repository
    Commits {
        /// Repository path (any path inside the work tree)
        #[arg(long)]
        repo: PathBuf,
    },
    /// Show the attribution for one commit
    Attribution {
        /// Repository path (any path inside the work tree)
        #[arg(long)]
        repo: PathBuf,
        /// 40-hex commit object id
        sha: String,
    },
    /// Scan agent transcripts and sync witnesses into the database
    Sync {
        /// Keep looping sync calls until caught up (5 minute budget)
        #[arg(long)]
        until_done: bool,
    },
}

fn git_error(what: &str, err: GitError) -> anyhow::Error {
    anyhow::anyhow!("git {what} failed: {}: {}", err.kind(), err)
}

fn canonical_root(repo: &Path, what: &str) -> Result<String> {
    let ctx = discover(repo).map_err(|err| git_error(what, err))?;
    let root = std::fs::canonicalize(&ctx.root).unwrap_or(ctx.root);
    Ok(root.to_string_lossy().into_owned())
}

/// The storage repository identity: the common git dir of the work tree.
fn repo_identity(repo: &Path, what: &str) -> Result<(String, String)> {
    let root = canonical_root(repo, what)?;
    let common = locate_worktree(Path::new(&root))
        .map(|location| location.common_dir)
        .unwrap_or_else(|| PathBuf::from(&root));
    Ok((root, common.to_string_lossy().into_owned()))
}

fn open_db() -> Result<Database> {
    let path = crate::data_dir().join("database.sqlite");
    let mut db = Database::open(&path)?;
    db.migrate()?;
    Ok(db)
}

fn pane_json(pane: &AgentPane) -> Value {
    json!({
        "block_id": pane.block_id,
        "session_id": pane.session_id,
        "agent": pane.agent,
        "cwd": pane.cwd,
        "worktree_path": pane.worktree_path,
        "repo_root": pane.repo_root,
        "status": pane.status,
        "first_seen": pane.first_seen,
        "last_seen": pane.last_seen,
        "closed_at": pane.closed_at,
    })
}

fn commit_json(row: &rex_explorer_storage::AgentCommit) -> Value {
    json!({
        "repo_root": row.repo_root,
        "sha": row.sha,
        "agent": row.agent,
        "session_id": row.session_id,
        "block_id": row.block_id,
        "cwd": row.cwd,
        "branch": row.branch,
        "recorded_at": row.recorded_at,
        "line_ordinal": row.line_ordinal,
    })
}

pub fn run(cmd: AgentCommands, format: Format) -> Result<()> {
    match cmd {
        AgentCommands::Panes => {
            let db = open_db()?;
            let panes = db.agent_repo().all_panes()?;
            match format {
                Format::Json => output::print_json(&json!({
                    "panes": panes.iter().map(pane_json).collect::<Vec<_>>(),
                }))?,
                Format::Table => {
                    for pane in &panes {
                        println!(
                            "{}\t{}\t{}\t{}\t{}",
                            pane.block_id,
                            pane.agent,
                            pane.session_id.as_deref().unwrap_or("-"),
                            pane.status.as_deref().unwrap_or("-"),
                            if pane.closed_at.is_some() {
                                "closed"
                            } else {
                                "live"
                            },
                        );
                    }
                }
            }
        }
        AgentCommands::Commits { repo } => {
            let (root, repo_id) = repo_identity(&repo, "commits")?;
            let db = open_db()?;
            let rows = db.agent_repo().commits_for_repo(&repo_id)?;
            match format {
                Format::Json => output::print_json(&json!({
                    "repo": root,
                    "commits": rows.iter().map(commit_json).collect::<Vec<_>>(),
                }))?,
                Format::Table => {
                    for row in &rows {
                        println!(
                            "{}\t{}\t{}\t{}\t{}",
                            row.sha,
                            row.agent,
                            row.session_id,
                            row.block_id.as_deref().unwrap_or("-"),
                            agent_sync::time_label(row.recorded_at),
                        );
                    }
                }
            }
        }
        AgentCommands::Attribution { repo, sha } => {
            let oid = Oid::new(&sha).map_err(|err| git_error("attribution", err))?;
            let (root, repo_id) = repo_identity(&repo, "attribution")?;
            let db = open_db()?;
            let handle = db.agent_repo();
            let row = handle.attribution(&repo_id, oid.as_str())?;
            let pane = match &row {
                Some(row) => match row.block_id.as_deref() {
                    Some(block_id) => handle.pane_for_block(block_id)?,
                    None => None,
                },
                None => None,
            };
            match format {
                Format::Json => output::print_json(&json!({
                    "repo": root,
                    "sha": oid.as_str(),
                    "attribution": row.as_ref().map(commit_json),
                    "pane": pane.as_ref().map(pane_json),
                }))?,
                Format::Table => match &row {
                    Some(row) => println!(
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        oid,
                        row.agent,
                        row.session_id,
                        row.block_id.as_deref().unwrap_or("-"),
                        row.branch.as_deref().unwrap_or("-"),
                        if pane.as_ref().is_some_and(|p| p.closed_at.is_none()) {
                            "live"
                        } else {
                            "closed"
                        },
                    ),
                    None => println!("{oid}\tunattributed"),
                },
            }
        }
        AgentCommands::Sync { until_done } => {
            let db = open_db()?;
            let now = agent_sync::now_secs();
            let outcome = if until_done {
                agent_sync::sync_until_caught_up(&db, now)?
            } else {
                agent_sync::sync_default(&db, now)?
            };
            match format {
                Format::Json => output::print_json(&json!({
                    "witnesses": outcome.witnesses,
                    "attributed": outcome.attributed,
                    "aliased": outcome.aliased,
                    "written": outcome.written,
                    "pruned": outcome.pruned,
                    "remaining": outcome.remaining,
                    "scanned_bytes": outcome.scanned_bytes,
                }))?,
                Format::Table => println!(
                    "{} witness(es) discovered, {} attributed, {} alias(es), {}, {} bytes scanned{}{}",
                    outcome.witnesses,
                    outcome.attributed,
                    outcome.aliased,
                    if outcome.written {
                        "written"
                    } else {
                        "unchanged"
                    },
                    outcome.scanned_bytes,
                    if outcome.pruned { ", pruned" } else { "" },
                    if outcome.remaining {
                        ", more remaining"
                    } else {
                        ""
                    },
                ),
            }
        }
    }
    Ok(())
}
