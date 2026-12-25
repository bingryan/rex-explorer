//! Right-sidebar panel renderer (right-sidebar spec §4.2).
//!
//! One frame, two blocks, line-oriented text only (no alt-screen, no key
//! handling — Rex's palette is the interaction surface):
//!
//! 1. `PROJECTS` — every registered project (favorites first, then recency,
//!    the same order the Lua picker uses), each with its repositories
//!    nested, markers for favorite/unavailable/open-session.
//! 2. The selected project's status — the same model the `status` pane
//!    renders (`render::StatusModel`), including plugin EXTENSIONS sections.
//!
//! `--refresh N` re-renders every N seconds with the same paint logic as the
//! status pane (`render::paint_plan`: fresh, cursor-up rewrite, or
//! clear-repaint when the pane was resized).

use std::collections::{HashMap, HashSet};
use std::io::{self, IsTerminal, Write};

use rex_explorer_core::registry::Registry;
use rex_explorer_core::{Project, Repository, git};

use crate::render::{
    ColorMode, DIVIDER_WIDTH, PaintPlan, StatusModel, build_model_with_sections,
    home_rewrite_frame, paint_plan,
};

mod actions;
mod dir_size;
mod files;
mod git_ignore;
mod git_view;
mod input;
mod lifecycle;
mod menu;
mod model;
mod native_menu;
mod plugin_effects;
mod plugins;
mod render;
mod rex_client;
mod run;
mod sessions;
mod viewer_bridge;

#[cfg(test)]
mod tests;

pub use actions::*;
pub use dir_size::*;
pub use files::*;
pub use git_ignore::*;
pub use git_view::*;
pub use input::*;
pub use lifecycle::*;
pub(crate) use menu::*;
pub use model::*;
pub(crate) use native_menu::*;
pub use plugin_effects::*;
pub use plugins::*;
pub use render::*;
pub(crate) use rex_client::*;
pub use run::*;
pub use sessions::*;
pub use viewer_bridge::*;
