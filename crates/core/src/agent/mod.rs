//! Agent-aware Git attribution from the agent's own transcript (spec §12).
//!
//! Pure domain logic: no SQLite, no UI, no process spawning.
//!
//! Two responsibilities:
//!
//! * [`parse_commit_lines`] extracts git's own `[<branch> <sha>]` commit
//!   result lines from transcript tool output text.
//! * [`attribution_for`] links a witnessed commit to the single pane whose
//!   `(agent, session_id, worktree)` matches. Nothing is ever inferred from
//!   a commit's author or email; anything ambiguous yields `None`.

use std::path::PathBuf;

use crate::git::repo::Oid;

/// One commit printed by git inside an agent transcript, resolved to a
/// concrete worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitWitness {
    pub agent: String,
    pub session_id: String,
    pub cwd: PathBuf,
    pub repo_root: PathBuf,
    pub worktree_path: PathBuf,
    pub sha: Oid,
    pub branch: Option<String>,
    pub recorded_at: u64,
    /// Byte offset of the transcript line that produced this witness;
    /// monotonic within one transcript file.
    pub line_ordinal: u64,
}

/// One known agent pane (live or closed) used for witness attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneLink {
    pub block_id: String,
    pub agent: String,
    pub session_id: Option<String>,
    pub live: bool,
    pub worktree_path: PathBuf,
}

/// Verified attribution of one commit to one pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribution {
    pub block_id: String,
    pub agent: String,
    pub session_id: String,
    pub live: bool,
    pub worktree_path: PathBuf,
}

fn is_hex_token(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Extract every git commit result line of the form `[<branch> <7-40 hex>]`
/// that starts a line in `text`.
///
/// Tolerates git's `(root-commit)` marker, `[detached HEAD <sha>]`, amend and
/// merge output, and long subjects. A hex-looking first token (`[abc
/// 1234567]`) is rejected as a sha rather than a branch, and a bracketed sha
/// inside prose does not start a line so it never matches.
pub fn parse_commit_lines(text: &str) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let Some(rest) = line.strip_prefix('[') else {
            continue;
        };
        let Some(end) = rest.find(']') else {
            continue;
        };
        let inside = &rest[..end];
        let after = &rest[end + 1..];
        if !after.is_empty() && !after.starts_with(' ') && !after.starts_with('\t') {
            continue;
        }
        let tokens: Vec<&str> = inside.split_whitespace().collect();
        let (branch, sha_text) = match tokens.as_slice() {
            [branch, sha] => {
                if branch.is_empty() || is_hex_token(branch) {
                    continue;
                }
                (Some((*branch).to_string()), *sha)
            }
            [branch, "(root-commit)", sha] => {
                if branch.is_empty() || is_hex_token(branch) {
                    continue;
                }
                (Some((*branch).to_string()), *sha)
            }
            ["detached", "HEAD", sha] => (None, *sha),
            _ => continue,
        };
        if !(7..=40).contains(&sha_text.len())
            || !sha_text.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            continue;
        }
        out.push((branch, sha_text.to_ascii_lowercase()));
    }
    out
}

/// Attribute `sha` to the single matching pane, or `None` when no witness
/// or pane matches, or when more than one pane matches one session.
///
/// A witness matches panes with the same agent and session id in the same
/// worktree. Live panes beat closed ones; two live panes for one session are
/// ambiguous and attribute to neither. A witness from a different worktree
/// never matches.
pub fn attribution_for(
    sha: &Oid,
    witnesses: &[CommitWitness],
    panes: &[PaneLink],
) -> Option<Attribution> {
    let mut found: Option<Attribution> = None;
    let mut ambiguous = false;
    for witness in witnesses.iter().filter(|witness| &witness.sha == sha) {
        if witness.agent.is_empty() || witness.session_id.is_empty() {
            continue;
        }
        let mut live: Vec<&PaneLink> = Vec::new();
        let mut closed: Vec<&PaneLink> = Vec::new();
        for pane in panes {
            if pane.agent != witness.agent {
                continue;
            }
            if pane.session_id.as_deref() != Some(witness.session_id.as_str()) {
                continue;
            }
            if !witness.worktree_path.as_os_str().is_empty()
                && !pane.worktree_path.as_os_str().is_empty()
                && pane.worktree_path != witness.worktree_path
            {
                continue;
            }
            if pane.live {
                live.push(pane);
            } else {
                closed.push(pane);
            }
        }
        let chosen = if live.len() == 1 {
            Some(live[0])
        } else if live.len() > 1 {
            None
        } else if closed.len() == 1 {
            Some(closed[0])
        } else {
            None
        };
        let Some(pane) = chosen else {
            continue;
        };
        let attribution = Attribution {
            block_id: pane.block_id.clone(),
            agent: witness.agent.clone(),
            session_id: witness.session_id.clone(),
            live: pane.live,
            worktree_path: witness.worktree_path.clone(),
        };
        if let Some(existing) = &found
            && existing != &attribution
        {
            ambiguous = true;
        }
        found = Some(attribution);
    }
    if ambiguous { None } else { found }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn oid(raw: &str) -> Oid {
        Oid::from_str(raw).unwrap()
    }

    fn full(ch: char) -> Oid {
        oid(&ch.to_string().repeat(40))
    }

    fn witness(agent: &str, session: &str, worktree: &str, sha: Oid) -> CommitWitness {
        CommitWitness {
            agent: agent.to_string(),
            session_id: session.to_string(),
            cwd: PathBuf::from(worktree),
            repo_root: PathBuf::from(worktree),
            worktree_path: PathBuf::from(worktree),
            sha,
            branch: Some("main".to_string()),
            recorded_at: 100,
            line_ordinal: 0,
        }
    }

    fn pane(
        block: &str,
        agent: &str,
        session: Option<&str>,
        live: bool,
        worktree: &str,
    ) -> PaneLink {
        PaneLink {
            block_id: block.to_string(),
            agent: agent.to_string(),
            session_id: session.map(str::to_string),
            live,
            worktree_path: PathBuf::from(worktree),
        }
    }

    #[test]
    fn parses_claude_code_tool_result_snippet() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"[main 36c4234] fix: show hunks for diffs over the whole-file cap\n 1 file changed, 1 insertion(+)\n"}]},"cwd":"/tmp/repo"}"#;
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        let text = value
            .pointer("/message/content/0/content")
            .unwrap()
            .as_str()
            .unwrap();
        assert_eq!(
            parse_commit_lines(text),
            vec![(Some("main".to_string()), "36c4234".to_string())]
        );
    }

    #[test]
    fn parses_omp_tool_result_snippet() {
        let line = r#"{"type":"message","message":{"role":"toolResult","toolName":"bash","content":[{"type":"text","text":"[feat/x 1a2b3c4] feat: add parser\n 2 files changed\n"}]}}"#;
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        let text = value
            .pointer("/message/content/0/text")
            .unwrap()
            .as_str()
            .unwrap();
        assert_eq!(
            parse_commit_lines(text),
            vec![(Some("feat/x".to_string()), "1a2b3c4".to_string())]
        );
    }

    #[test]
    fn parses_codex_response_item_snippet() {
        let line = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"[main 0123456789abcdef0123456789abcdef01234567] fix: long full sha subject\n"}}"#;
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        let text = value.pointer("/payload/output").unwrap().as_str().unwrap();
        assert_eq!(
            parse_commit_lines(text),
            vec![(
                Some("main".to_string()),
                "0123456789abcdef0123456789abcdef01234567".to_string()
            )]
        );
    }

    #[test]
    fn parses_amend_merge_multi_commit_and_root_commit_outputs() {
        let text = "[main abc1234] original\n[main def5678] Amend subject\n[main 1234abc] Merge branch 'topic'\n[main (root-commit) 89abcde] Initial commit\n[detached HEAD 77abcde] Detached subject\n[main 11223344] fix one\n[main 55667788] fix two\n";
        let parsed = parse_commit_lines(text);
        assert_eq!(
            parsed,
            vec![
                (Some("main".to_string()), "abc1234".to_string()),
                (Some("main".to_string()), "def5678".to_string()),
                (Some("main".to_string()), "1234abc".to_string()),
                (Some("main".to_string()), "89abcde".to_string()),
                (None, "77abcde".to_string()),
                (Some("main".to_string()), "11223344".to_string()),
                (Some("main".to_string()), "55667788".to_string()),
            ]
        );
    }

    #[test]
    fn rejects_false_positives() {
        assert!(parse_commit_lines("[abc 1234567] ambiguity\n").is_empty());
        assert!(parse_commit_lines("[main 123456] too short\n").is_empty());
        assert!(parse_commit_lines("[main 1234567]x no space\n").is_empty());
        assert!(parse_commit_lines("commit [main 1234567] inside prose\n").is_empty());
        assert!(parse_commit_lines("[main nothex] subject\n").is_empty());
        assert!(parse_commit_lines("Create a commit [main 1234567] now\n").is_empty());
        assert!(parse_commit_lines("[deadbeef 1234567] hex branch rejected\n").is_empty());
    }

    #[test]
    fn zero_or_two_panes_are_ambiguous() {
        let sha = full('a');
        let w = witness("claude", "sess-1", "/repo/a", sha.clone());
        let sha = w.sha.clone();
        assert_eq!(attribution_for(&sha, std::slice::from_ref(&w), &[]), None);
        let one = pane("block-a", "claude", Some("sess-1"), true, "/repo/a");
        let two = pane("block-b", "claude", Some("sess-1"), true, "/repo/a");
        let attribution =
            attribution_for(&sha, std::slice::from_ref(&w), std::slice::from_ref(&one)).unwrap();
        assert_eq!(attribution.block_id, "block-a");
        assert!(attribution.live);
        assert_eq!(attribution_for(&sha, &[w], &[one, two]), None);
    }

    #[test]
    fn wrong_agent_or_session_never_matches() {
        let w = witness("claude", "sess-1", "/repo/a", full('a'));
        let other_agent = pane("block-a", "codex", Some("sess-1"), true, "/repo/a");
        let other_session = pane("block-a", "claude", Some("sess-2"), true, "/repo/a");
        let no_session = pane("block-a", "claude", None, true, "/repo/a");
        assert_eq!(
            attribution_for(
                &w.sha,
                std::slice::from_ref(&w),
                &[other_agent, other_session, no_session]
            ),
            None
        );
        assert_eq!(
            attribution_for(
                &full('b'),
                &[w],
                &[pane("b", "claude", Some("sess-1"), true, "/repo/a")]
            ),
            None
        );
    }

    #[test]
    fn witness_from_another_worktree_never_matches() {
        let w = witness("claude", "sess-1", "/repo/wt-b", full('a'));
        let sha = w.sha.clone();
        let pane_in_a = pane("block-a", "claude", Some("sess-1"), true, "/repo/wt-a");
        assert_eq!(attribution_for(&sha, &[w], &[pane_in_a]), None);
    }

    #[test]
    fn closed_pane_keeps_attribution_and_live_pane_wins() {
        let w = witness("omp", "sess-9", "/repo/main", full('c'));
        let sha = w.sha.clone();
        let closed = pane("block-old", "omp", Some("sess-9"), false, "/repo/main");
        let live = pane("block-new", "omp", Some("sess-9"), true, "/repo/main");
        let attribution = attribution_for(
            &sha,
            std::slice::from_ref(&w),
            std::slice::from_ref(&closed),
        )
        .unwrap();
        assert!(!attribution.live);
        assert_eq!(attribution.block_id, "block-old");
        let both = attribution_for(&sha, &[w], &[closed, live.clone()]).unwrap();
        assert!(both.live);
        assert_eq!(both.block_id, "block-new");
    }

    #[test]
    fn conflicting_witnesses_for_one_sha_are_ambiguous() {
        let sha = full('a');
        let w1 = witness("claude", "s1", "/repo/a", sha.clone());
        let w2 = witness("omp", "s2", "/repo/a", sha.clone());
        let p1 = pane("block-a", "claude", Some("s1"), true, "/repo/a");
        let p2 = pane("block-b", "omp", Some("s2"), true, "/repo/a");
        assert_eq!(attribution_for(&sha, &[w1, w2], &[p1, p2]), None);
    }
}
