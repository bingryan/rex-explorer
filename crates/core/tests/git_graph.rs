mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::commit::{GitCommit, LogQuery, log_page};
use rex_explorer_core::git::graph::{GraphBuilder, GraphRow, graph_rows};
use rex_explorer_core::git::repo::{Oid, discover};

fn oid(n: u32) -> Oid {
    Oid::new(&format!("{n:040x}")).unwrap()
}

fn commit(n: u32, parents: &[u32]) -> GitCommit {
    GitCommit {
        id: oid(n),
        parents: parents.iter().map(|p| oid(*p)).collect(),
        author_name: "Test".to_string(),
        author_email: None,
        author_time: 0,
        subject: format!("commit {n}"),
        body: None,
    }
}

fn glyphs(rows: &[GraphRow]) -> Vec<String> {
    rows.iter()
        .map(|row| row.cells.iter().map(|cell| cell.glyph).collect())
        .collect()
}

/// Render rows the way the workspace renderer does: each cell emits its glyph
/// followed by a horizontal run colored by `right`, or a blank gap.
fn gap_glyphs(rows: &[GraphRow]) -> Vec<String> {
    rows.iter()
        .map(|row| {
            let mut line = String::new();
            for cell in &row.cells {
                line.push(cell.glyph);
                if cell.right.is_some() {
                    line.push('─');
                } else {
                    line.push(' ');
                }
            }
            line.trim_end().to_string()
        })
        .collect()
}

#[test]
fn linear_history_stays_in_one_lane() {
    let commits = [commit(1, &[2]), commit(2, &[3]), commit(3, &[])];
    let rows = graph_rows(&commits, Some(&oid(1)));
    assert_eq!(glyphs(&rows), vec!["◉", "●", "●"]);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].commit, Some(0));
    assert_eq!(rows[2].commit, Some(2));
    assert_eq!(rows[2].cells[0].lane, 0);
}

#[test]
fn one_branch_fork_and_merge() {
    // A merges B and C; B and C both parent D.
    let commits = [
        commit(1, &[2, 3]),
        commit(2, &[4]),
        commit(3, &[4]),
        commit(4, &[]),
    ];
    let rows = graph_rows(&commits, Some(&oid(1)));
    assert_eq!(glyphs(&rows), vec!["◉", "├╮", "●│", "│●", "●╯"]);
    // Merge node is ○, HEAD is ◉.
    assert_eq!(rows[0].cells[0].glyph, '◉');
    // The convergence cell on the final commit is ╯.
    assert_eq!(rows[4].cells[1].glyph, '╯');
}

#[test]
fn merge_commit_uses_hollow_node() {
    let commits = [commit(1, &[2, 3]), commit(2, &[]), commit(3, &[])];
    let rows = graph_rows(&commits, None);
    assert_eq!(rows[0].cells[0].glyph, '○');
}

#[test]
fn octopus_has_three_parents_in_one_connector_row() {
    let commits = [
        commit(1, &[2, 3, 4]),
        commit(2, &[]),
        commit(3, &[]),
        commit(4, &[]),
    ];
    let rows = graph_rows(&commits, None);
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0].commit, Some(0));
    assert_eq!(rows[1].commit, None, "one connector row");
    assert_eq!(glyphs(&rows), vec!["○", "├┬╮", "●││", " ●│", "  ●"]);
    // The middle lane of the connector is a down+horizontal T-junction, not a
    // crossing: no vertical line continues upward into that lane.
    assert_eq!(rows[1].cells[1].glyph, '┬');
    assert_eq!(rows[1].cells[1].lane, 1);
    assert_eq!(rows[1].cells[1].right, Some(0));
    assert_eq!(rows[1].cells[0].right, Some(0));
    assert_eq!(rows[1].cells[2].right, None);
}

#[test]
fn convergence_t_junction_has_no_down_edge() {
    // Three lanes converge on commit 5: the middle cell has up+left+right
    // edges and must render as `┴`, not a crossing.
    let commits = [
        commit(1, &[2, 3, 4]),
        commit(2, &[5]),
        commit(3, &[5]),
        commit(4, &[5]),
        commit(5, &[]),
    ];
    let rows = graph_rows(&commits, None);
    assert_eq!(glyphs(&rows), vec!["○", "├┬╮", "●││", "│●│", "││●", "●┴╯"]);
    assert_eq!(rows[5].cells[1].glyph, '┴');
    assert_eq!(rows[5].cells[1].right, Some(0));
}

#[test]
fn criss_cross_merges_and_crossing_edge() {
    // M1 merges A and B; M2 merges B and A.
    let commits = [
        commit(1, &[3, 4]),
        commit(2, &[4, 3]),
        commit(3, &[]),
        commit(4, &[]),
    ];
    let rows = graph_rows(&commits, None);
    // The connector from lane 2 to lane 0 crosses live lane 1.
    let connector = &rows[3];
    assert_eq!(connector.commit, None);
    assert_eq!(
        connector.cells.iter().map(|c| c.glyph).collect::<String>(),
        "├┼┤"
    );
    assert_eq!(connector.cells[1].glyph, '┼');
    assert_eq!(
        connector.cells[1].lane, 1,
        "crossing keeps crossed lane color"
    );
    // Convergence of two lanes on the final commit.
    let last = rows.last().unwrap();
    assert_eq!(
        last.cells.iter().map(|c| c.glyph).collect::<String>(),
        " ●╯"
    );
}

#[test]
fn lane_reuse_after_close() {
    // A forks B and C. B closes, freeing lane 0; X (unrelated) reuses it
    // while C is still live in lane 1.
    let commits = [
        commit(1, &[2, 3]),
        commit(2, &[]),
        commit(4, &[5]),
        commit(5, &[]),
        commit(3, &[]),
    ];
    let rows = graph_rows(&commits, None);
    let commit_rows: Vec<&GraphRow> = rows.iter().filter(|r| r.commit.is_some()).collect();
    // Row for commit 4 is the third commit row; its node is back in lane 0.
    assert_eq!(commit_rows[2].commit, Some(2));
    let node = commit_rows[2]
        .cells
        .iter()
        .find(|c| c.glyph == '●')
        .expect("node");
    assert_eq!(node.lane, 0, "lane 0 reused after B closed");
    // C is still drawn in lane 1 on that row.
    assert_eq!(commit_rows[2].cells[1].glyph, '│');
}

#[test]
fn crossing_edge_keeps_crossed_lane_color() {
    // A (octopus) opens lanes 0..2 for B, C, D. B merges F and E, which
    // allocates lane 3 and crosses live lanes 1 and 2.
    let commits = [
        commit(1, &[2, 3, 4]),
        commit(2, &[6, 5]),
        commit(3, &[]),
        commit(4, &[]),
        commit(5, &[]),
        commit(6, &[]),
    ];
    let rows = graph_rows(&commits, None);
    let connector = rows
        .iter()
        .find(|r| r.commit.is_none() && r.cells.iter().filter(|c| c.glyph == '┼').count() == 2)
        .expect("connector crossing two live lanes");
    assert_eq!(connector.cells[1].glyph, '┼');
    assert_eq!(connector.cells[1].lane, 1);
    assert_eq!(connector.cells[2].glyph, '┼');
    assert_eq!(connector.cells[2].lane, 2);
    assert_eq!(connector.cells[3].glyph, '╮');
    assert_eq!(connector.cells[3].lane, 3);
}

#[test]
fn incremental_pages_match_one_run() {
    let commits = vec![
        commit(1, &[2, 3]),
        commit(2, &[4]),
        commit(3, &[4]),
        commit(4, &[5, 6]),
        commit(5, &[]),
        commit(6, &[]),
        commit(7, &[]),
    ];
    let head = oid(1);
    let one_run = graph_rows(&commits, Some(&head));
    let mut builder = GraphBuilder::new().with_head(Some(&head));
    let mut paged = builder.rows(&commits[..3]);
    paged.extend(builder.rows(&commits[3..5]));
    paged.extend(builder.rows(&commits[5..]));
    assert_eq!(paged, one_run, "page rows must equal one-run rows");
}

#[test]
fn golden_demo_repo_graph() {
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let demo = demo_repo();
    let ctx = discover(&demo.root).unwrap();
    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            limit: 200,
            skip: 0,
            ..LogQuery::default()
        },
    )
    .unwrap();
    let rows = graph_rows(&page.commits, page.head.as_ref());
    let got = glyphs(&rows);
    for (i, row) in rows.iter().enumerate() {
        let label = match row.commit {
            Some(index) => format!("{} {}", page.commits[index].subject, page.commits[index].id),
            None => "connector".to_string(),
        };
        eprintln!("ROW {i:02}: {:?}  {label}", got[i]);
    }
    let expected: Vec<String> = vec![
        "●",
        "│◉",
        "●╯",
        "○",
        "├╮",
        "│●",
        "│○",
        "├┤",
        "│●",
        "│●",
        "○│",
        "├┼╮",
        "││●",
        "●┼╯",
        "○╯",
        "├╮",
        "●│",
        "│●",
        "│●",
        "│●",
        "●╯",
        "●",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(got, expected, "golden glyph rows changed");
}

#[test]
fn golden_demo_repo_graph_with_gap_columns() {
    if !git_available() {
        eprintln!("skipping: git binary not available");
        return;
    }
    let demo = demo_repo();
    let ctx = discover(&demo.root).unwrap();
    let page = log_page(
        &ctx,
        LogQuery {
            all: true,
            limit: 200,
            skip: 0,
            ..LogQuery::default()
        },
    )
    .unwrap();
    let rows = graph_rows(&page.commits, page.head.as_ref());
    let got = gap_glyphs(&rows);
    for (i, row) in rows.iter().enumerate() {
        let label = match row.commit {
            Some(index) => format!("{} {}", page.commits[index].subject, page.commits[index].id),
            None => "connector".to_string(),
        };
        eprintln!("GAP {i:02}: {:?}  {label}", got[i]);
    }
    let expected: Vec<String> = vec![
        "●",
        "│ ◉",
        "●─╯",
        "○",
        "├─╮",
        "│ ●",
        "│ ○",
        "├─┤",
        "│ ●",
        "│ ●",
        "○ │",
        "├─┼─╮",
        "│ │ ●",
        "●─┼─╯",
        "○─╯",
        "├─╮",
        "● │",
        "│ ●",
        "│ ●",
        "│ ●",
        "●─╯",
        "●",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(got, expected, "golden gap glyph rows changed");
}
