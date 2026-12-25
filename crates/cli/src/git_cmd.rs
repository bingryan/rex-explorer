//! Read-only `git status|log|show|refs` CLI commands (JSON contract in
//! `docs/cli-json.md`). No write commands live here.

use anyhow::Result;
use clap::Subcommand;
use serde_json::{Value, json};

use rex_explorer_core::git::GitError;
use rex_explorer_core::git::commit::{GitCommit, LogQuery, log_page, show};
use rex_explorer_core::git::refs::{GitRef, RefKind, refs as list_refs, stashes as list_stashes};
use rex_explorer_core::git::repo::{Head, Oid, RepositoryContext, Upstream, discover};
use rex_explorer_core::git::status::{ChangeKind, FileChange, GitStatus, status};
use rex_explorer_core::git::worktree::{list_worktrees, worktree_summary};

use crate::{Format, output};

#[derive(Subcommand)]
pub enum GitCommands {
    /// Read working-tree status and repository context
    Status {
        /// Repository path (any path inside the work tree)
        #[arg(long)]
        repo: std::path::PathBuf,
    },
    /// Read a page of commits
    Log {
        /// Repository path (any path inside the work tree)
        #[arg(long)]
        repo: std::path::PathBuf,
        /// Maximum commits to return
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Commits to skip (pagination)
        #[arg(long, default_value_t = 0)]
        skip: usize,
        /// Include all refs (like `git log --all`)
        #[arg(long)]
        all: bool,
    },
    /// Read one commit with its body and changed files
    Show {
        /// Repository path (any path inside the work tree)
        #[arg(long)]
        repo: std::path::PathBuf,
        /// 40-hex commit object id
        #[arg(long)]
        sha: String,
    },
    /// List refs and stashes
    Refs {
        /// Repository path (any path inside the work tree)
        #[arg(long)]
        repo: std::path::PathBuf,
    },
    /// List worktrees with status summaries
    Worktrees {
        /// Repository path (any path inside the work tree)
        #[arg(long)]
        repo: std::path::PathBuf,
    },
}

fn git_error(what: &str, err: GitError) -> anyhow::Error {
    anyhow::anyhow!("git {what} failed: {}: {}", err.kind(), err)
}

fn time_json(secs: i64) -> Option<String> {
    chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

fn head_json(head: &Head) -> Value {
    match head {
        Head::Branch(name) => json!({
            "kind": "branch",
            "branch": name,
            "oid": null,
        }),
        Head::Detached(oid) => json!({
            "kind": "detached",
            "branch": null,
            "oid": oid.as_str(),
        }),
        Head::Unborn(name) => json!({
            "kind": "unborn",
            "branch": name,
            "oid": null,
        }),
    }
}

fn upstream_json(upstream: &Option<Upstream>) -> Value {
    match upstream {
        Some(upstream) => json!({
            "name": upstream.name,
            "ahead": upstream.ahead,
            "behind": upstream.behind,
        }),
        None => Value::Null,
    }
}

fn change_kind_str(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "added",
        ChangeKind::Modified => "modified",
        ChangeKind::Deleted => "deleted",
        ChangeKind::Renamed => "renamed",
        ChangeKind::Copied => "copied",
        ChangeKind::TypeChanged => "type_changed",
    }
}

fn file_change_json(change: &FileChange) -> Value {
    json!({
        "path": change.path.display_lossy(),
        "old_path": change.old_path.as_ref().map(|path| path.display_lossy()),
        "kind": change_kind_str(change.kind),
        "additions": change.additions,
        "deletions": change.deletions,
        "binary": change.binary,
    })
}

fn ref_kind_str(kind: RefKind) -> &'static str {
    match kind {
        RefKind::Head => "head",
        RefKind::LocalBranch => "local_branch",
        RefKind::RemoteBranch => "remote_branch",
        RefKind::Tag => "tag",
    }
}

fn git_ref_json(git_ref: &GitRef) -> Value {
    json!({
        "name": git_ref.name,
        "kind": ref_kind_str(git_ref.kind),
        "target": git_ref.target.as_str(),
    })
}

fn commit_json(commit: &GitCommit) -> Value {
    json!({
        "id": commit.id.as_str(),
        "parents": commit.parents.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
        "author_name": commit.author_name,
        "author_email": commit.author_email.as_deref(),
        "author_time": time_json(commit.author_time),
        "subject": commit.subject,
        "body": commit.body.as_deref(),
    })
}

fn status_json(ctx: &RepositoryContext, status: &GitStatus) -> Value {
    json!({
        "root": ctx.root.display().to_string(),
        "git_dir": ctx.git_dir.display().to_string(),
        "head": head_json(&ctx.head),
        "upstream": upstream_json(&ctx.upstream),
        "staged": status.staged.iter().map(file_change_json).collect::<Vec<_>>(),
        "unstaged": status.unstaged.iter().map(file_change_json).collect::<Vec<_>>(),
        "untracked": status.untracked.iter().map(|p| p.display_lossy()).collect::<Vec<_>>(),
        "conflicted": status.conflicted.iter().map(|p| p.display_lossy()).collect::<Vec<_>>(),
    })
}

pub fn run(cmd: GitCommands, format: Format) -> Result<()> {
    match cmd {
        GitCommands::Status { repo } => {
            let ctx = discover(&repo).map_err(|e| git_error("status", e))?;
            let status = status(&ctx).map_err(|e| git_error("status", e))?;
            match format {
                Format::Json => output::print_json(&status_json(&ctx, &status))?,
                Format::Table => {
                    println!("{} ({})", ctx.root.display(), repo_label(&ctx));
                    println!(
                        "{} staged, {} unstaged, {} untracked, {} conflicted",
                        status.staged.len(),
                        status.unstaged.len(),
                        status.untracked.len(),
                        status.conflicted.len()
                    );
                    for change in status.staged.iter().chain(status.unstaged.iter()) {
                        println!(
                            "{}\t{}",
                            change_kind_str(change.kind),
                            change.path.display_lossy()
                        );
                    }
                    for path in status.untracked.iter().chain(status.conflicted.iter()) {
                        println!("?\t{}", path.display_lossy());
                    }
                }
            }
        }
        GitCommands::Log {
            repo,
            limit,
            skip,
            all,
        } => {
            let ctx = discover(&repo).map_err(|e| git_error("log", e))?;
            let page = log_page(
                &ctx,
                LogQuery {
                    all,
                    limit,
                    skip,
                    ..LogQuery::default()
                },
            )
            .map_err(|e| git_error("log", e))?;
            match format {
                Format::Json => {
                    let value = json!({
                        "commits": page.commits.iter().map(commit_json).collect::<Vec<_>>(),
                        "refs": page.refs.iter().map(git_ref_json).collect::<Vec<_>>(),
                        "head": page.head.as_ref().map(|oid| oid.as_str()),
                        "has_more": page.has_more,
                    });
                    output::print_json(&value)?;
                }
                Format::Table => {
                    for commit in &page.commits {
                        let short: String = commit.id.as_str().chars().take(7).collect();
                        println!("{short}\t{}", commit.subject);
                    }
                }
            }
        }
        GitCommands::Show { repo, sha } => {
            let ctx = discover(&repo).map_err(|e| git_error("show", e))?;
            let oid = Oid::new(&sha).map_err(|e| git_error("show", e))?;
            let detail = show(&ctx, &oid).map_err(|e| git_error("show", e))?;
            match format {
                Format::Json => {
                    let value = json!({
                        "commit": commit_json(&detail.commit),
                        "files": detail.files.iter().map(file_change_json).collect::<Vec<_>>(),
                    });
                    output::print_json(&value)?;
                }
                Format::Table => {
                    println!("{}", detail.commit.subject);
                    println!(
                        "{} <{}> {}",
                        detail.commit.author_name,
                        detail.commit.author_email.as_deref().unwrap_or(""),
                        time_json(detail.commit.author_time).unwrap_or_default()
                    );
                    if let Some(body) = &detail.commit.body {
                        println!("\n{body}");
                    }
                    for file in &detail.files {
                        println!(
                            "{}\t{}",
                            change_kind_str(file.kind),
                            file.path.display_lossy()
                        );
                    }
                }
            }
        }
        GitCommands::Worktrees { repo } => {
            let ctx = discover(&repo).map_err(|e| git_error("worktrees", e))?;
            let worktrees = list_worktrees(&ctx).map_err(|e| git_error("worktrees", e))?;
            let rows: Vec<Value> = worktrees
                .iter()
                .map(|worktree| match worktree_summary(&worktree.path) {
                    Ok(summary) => json!({
                        "path": worktree.path.display().to_string(),
                        "head": worktree.head.as_ref().map(|oid| oid.as_str()),
                        "branch": worktree.branch,
                        "detached": worktree.detached,
                        "bare": worktree.bare,
                        "locked": worktree.locked,
                        "prunable": worktree.prunable,
                        "is_main": worktree.is_main,
                        "is_current": worktree.is_current,
                        "dirty_count": summary.dirty_count,
                        "ahead": summary.ahead,
                        "behind": summary.behind,
                        "missing": summary.missing,
                        "summary_error": false,
                    }),
                    Err(_) => json!({
                        "path": worktree.path.display().to_string(),
                        "head": worktree.head.as_ref().map(|oid| oid.as_str()),
                        "branch": worktree.branch,
                        "detached": worktree.detached,
                        "bare": worktree.bare,
                        "locked": worktree.locked,
                        "prunable": worktree.prunable,
                        "is_main": worktree.is_main,
                        "is_current": worktree.is_current,
                        "dirty_count": null,
                        "ahead": null,
                        "behind": null,
                        "missing": false,
                        "summary_error": true,
                    }),
                })
                .collect();
            match format {
                Format::Json => {
                    let value = json!({
                        "root": ctx.root.display().to_string(),
                        "worktrees": rows,
                    });
                    output::print_json(&value)?;
                }
                Format::Table => {
                    for row in &rows {
                        let path = row["path"].as_str().unwrap_or("");
                        let label =
                            row["branch"]
                                .as_str()
                                .map(str::to_string)
                                .unwrap_or_else(|| {
                                    if row["bare"].as_bool() == Some(true) {
                                        "bare".to_string()
                                    } else {
                                        row["head"]
                                            .as_str()
                                            .map(|oid| oid.chars().take(7).collect())
                                            .unwrap_or_default()
                                    }
                                });
                        let mut line = format!("{label}\t{path}");
                        if row["is_current"].as_bool() == Some(true) {
                            line.push_str("\t(current)");
                        }
                        if row["is_main"].as_bool() == Some(true) {
                            line.push_str("\t(main)");
                        }
                        if let Some(count) = row["dirty_count"].as_u64()
                            && count > 0
                        {
                            line.push_str(&format!("\tdirty {count}"));
                        }
                        if row["locked"].is_string() {
                            line.push_str("\tlocked");
                        }
                        if row["prunable"].is_string() {
                            line.push_str("\tprunable");
                        }
                        println!("{line}");
                    }
                }
            }
        }
        GitCommands::Refs { repo } => {
            let ctx = discover(&repo).map_err(|e| git_error("refs", e))?;
            let refs = list_refs(&ctx).map_err(|e| git_error("refs", e))?;
            let stashes = list_stashes(&ctx).map_err(|e| git_error("refs", e))?;
            match format {
                Format::Json => {
                    let value = json!({
                        "refs": refs.iter().map(git_ref_json).collect::<Vec<_>>(),
                        "stashes": stashes.iter().map(|stash| json!({
                            "name": stash.name,
                            "author_time": time_json(stash.author_time),
                            "subject": stash.subject,
                        })).collect::<Vec<_>>(),
                    });
                    output::print_json(&value)?;
                }
                Format::Table => {
                    for git_ref in &refs {
                        println!(
                            "{}\t{}\t{}",
                            ref_kind_str(git_ref.kind),
                            git_ref.name,
                            git_ref.target
                        );
                    }
                    for stash in &stashes {
                        println!("stash\t{}\t{}", stash.name, stash.subject);
                    }
                }
            }
        }
    }
    Ok(())
}

fn repo_label(ctx: &RepositoryContext) -> String {
    match &ctx.head {
        Head::Branch(name) => name.clone(),
        Head::Detached(oid) => format!("detached at {}", oid),
        Head::Unborn(name) => format!("unborn {name}"),
    }
}
