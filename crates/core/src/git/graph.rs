//! Pure commit-graph lane allocator (no I/O).
//!
//! Input commits must be in `--date-order` (children before parents). State
//! is a vector of lanes, each holding the commit it is waiting for. Output
//! rows are dense left-to-right cell lists; `GraphCell::lane` is the color
//! lane (which may differ from the column for horizontal runs crossing a
//! live lane).

use super::commit::GitCommit;
use super::repo::Oid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphCell {
    pub glyph: char,
    pub lane: u16,
    /// Color lane of a horizontal run continuing into the gap column to the
    /// right; `None` leaves the gap blank.
    pub right: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphRow {
    pub cells: Vec<GraphCell>,
    /// Index of the commit in the builder's stream; `None` for a connector row.
    pub commit: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct GraphBuilder {
    lanes: Vec<Option<Oid>>,
    next_index: usize,
    head: Option<Oid>,
}

#[derive(Debug, Clone, Copy, Default)]
struct Edges {
    up: bool,
    down: bool,
    left: bool,
    right: bool,
}

impl Edges {
    fn any(self) -> bool {
        self.up || self.down || self.left || self.right
    }

    fn vertical(self) -> bool {
        self.up || self.down
    }

    fn glyph(self) -> char {
        match (self.up, self.down, self.left, self.right) {
            (false, false, false, false) => ' ',
            (true, false, false, false)
            | (false, true, false, false)
            | (true, true, false, false) => '│',
            (false, false, true, false)
            | (false, false, false, true)
            | (false, false, true, true) => '─',
            (true, false, false, true) => '╰',
            (true, false, true, false) => '╯',
            (false, true, false, true) => '╭',
            (false, true, true, false) => '╮',
            (true, true, true, false) => '┤',
            (true, true, false, true) => '├',
            (true, false, true, true) => '┴',
            (false, true, true, true) => '┬',
            (true, true, true, true) => '┼',
        }
    }
}

fn add_horizontal(edges: &mut [Edges], a: usize, b: usize) {
    for (col, edge) in edges.iter_mut().enumerate().take(b + 1).skip(a) {
        if col > a {
            edge.left = true;
        }
        if col < b {
            edge.right = true;
        }
    }
}

impl GraphBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_head(mut self, head: Option<&Oid>) -> Self {
        self.head = head.cloned();
        self
    }

    /// Current number of active lanes (trailing free lanes trimmed).
    pub fn lane_count(&self) -> usize {
        self.lanes.len()
    }

    /// Process the next batch of commits, continuing the lane state from any
    /// previous call. Commit rows carry the stream index in `GraphRow::commit`.
    pub fn rows(&mut self, commits: &[GitCommit]) -> Vec<GraphRow> {
        let mut rows = Vec::new();
        for commit in commits {
            let index = self.next_index;
            self.next_index += 1;
            self.push_commit(commit, index, &mut rows);
        }
        rows
    }

    fn push_commit(&mut self, commit: &GitCommit, index: usize, rows: &mut Vec<GraphRow>) {
        let waiting: Vec<usize> = self
            .lanes
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.as_ref() == Some(&commit.id))
            .map(|(i, _)| i)
            .collect();
        let lane = if let Some(first) = waiting.first() {
            *first
        } else if let Some(free) = self.lanes.iter().position(Option::is_none) {
            free
        } else {
            self.lanes.len()
        };
        let width = self.lanes.len().max(lane + 1);

        // --- commit row -----------------------------------------------------
        let mut edges = vec![Edges::default(); width];
        for (col, slot) in self.lanes.iter().enumerate() {
            if slot.is_none() {
                continue;
            }
            if slot.as_ref() == Some(&commit.id) {
                if col != lane {
                    edges[col].up = true;
                }
            } else {
                edges[col].up = true;
                edges[col].down = true;
            }
        }
        for &other in &waiting {
            if other == lane {
                continue;
            }
            let (a, b) = (lane.min(other), lane.max(other));
            add_horizontal(&mut edges, a, b);
        }
        let node = if self.head.as_ref() == Some(&commit.id) {
            '◉'
        } else if commit.parents.len() > 1 {
            '○'
        } else {
            '●'
        };
        let mut cells = Vec::with_capacity(width);
        for (col, edge) in edges.iter().enumerate() {
            if col == lane {
                cells.push(GraphCell {
                    glyph: node,
                    lane: lane as u16,
                    right: edge.right.then_some(lane as u16),
                });
            } else {
                let glyph = edge.glyph();
                let color = if edge.vertical() { col } else { lane };
                cells.push(GraphCell {
                    glyph,
                    lane: color as u16,
                    right: edge.right.then_some(lane as u16),
                });
            }
        }
        while cells
            .last()
            .is_some_and(|cell| cell.glyph == ' ' && cell.right.is_none())
        {
            cells.pop();
        }
        rows.push(GraphRow {
            cells,
            commit: Some(index),
        });

        // --- lane update ----------------------------------------------------
        if self.lanes.len() < lane + 1 {
            self.lanes.resize(lane + 1, None);
        }
        for slot in self.lanes.iter_mut() {
            if slot.as_ref() == Some(&commit.id) {
                *slot = None;
            }
        }
        self.lanes[lane] = commit.parents.first().cloned();

        // --- extra parents --------------------------------------------------
        let mut connections: Vec<(usize, bool)> = Vec::new();
        for parent in commit.parents.iter().skip(1) {
            if let Some(existing) = self
                .lanes
                .iter()
                .position(|slot| slot.as_ref() == Some(parent))
            {
                if existing != lane && !connections.iter().any(|(k, _)| *k == existing) {
                    connections.push((existing, false));
                }
                continue;
            }
            let free = self
                .lanes
                .iter()
                .enumerate()
                .find(|(col, slot)| slot.is_none() && *col != lane)
                .map(|(col, _)| col);
            let target = match free {
                Some(col) => col,
                None => {
                    let col = self.lanes.len();
                    self.lanes.push(None);
                    col
                }
            };
            self.lanes[target] = Some(parent.clone());
            connections.push((target, true));
        }
        if !connections.is_empty() {
            let new_lanes: Vec<usize> = connections
                .iter()
                .filter(|(_, is_new)| *is_new)
                .map(|(col, _)| *col)
                .collect();
            let width = self.lanes.len();
            let mut edges = vec![Edges::default(); width];
            for (col, edge) in edges.iter_mut().enumerate() {
                if col == lane {
                    edge.up = true;
                    edge.down = self.lanes[col].is_some();
                } else if new_lanes.contains(&col) {
                    edge.down = true;
                } else if self.lanes[col].is_some() {
                    edge.up = true;
                    edge.down = true;
                }
            }
            for &(target, _) in &connections {
                let (a, b) = (lane.min(target), lane.max(target));
                add_horizontal(&mut edges, a, b);
            }
            let mut cells = Vec::with_capacity(width);
            for (col, edge) in edges.iter().enumerate() {
                if !edge.any() {
                    cells.push(GraphCell {
                        glyph: ' ',
                        lane: col as u16,
                        right: None,
                    });
                    continue;
                }
                let color = if edge.vertical() { col } else { lane };
                cells.push(GraphCell {
                    glyph: edge.glyph(),
                    lane: color as u16,
                    right: edge.right.then_some(lane as u16),
                });
            }
            while cells
                .last()
                .is_some_and(|cell| cell.glyph == ' ' && cell.right.is_none())
            {
                cells.pop();
            }
            rows.push(GraphRow {
                cells,
                commit: None,
            });
        }

        // --- trim trailing free lanes --------------------------------------
        while self.lanes.last().is_some_and(Option::is_none) {
            self.lanes.pop();
        }
    }
}

/// Convenience wrapper for a one-shot graph of a full commit list.
pub fn graph_rows(commits: &[GitCommit], head: Option<&Oid>) -> Vec<GraphRow> {
    GraphBuilder::new().with_head(head).rows(commits)
}
