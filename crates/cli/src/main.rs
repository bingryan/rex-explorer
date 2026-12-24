use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

use rex_explorer_cli::{
    Format, PluginCommands, RepoCommands, agent_cmd, collect, commands, git_cmd, plugin_cmd,
    rex_bridge,
};
use rex_explorer_core::config::GlobalConfig;
use rex_explorer_core::registry::Registry;
use rex_explorer_plugin_api::FactContribution;
use rex_explorer_plugin_runtime::ContributionContext;
use rex_explorer_storage::Database;
use rex_explorer_storage::store_impl::SqliteStore;

#[derive(Parser)]
#[command(
    name = "rex-explorer",
    version,
    about = "Extensible project manager for the developer terminal"
)]
struct Cli {
    /// Output format for list/info/search
    #[arg(long, value_enum, global = true)]
    format: Option<Format>,

    /// Deprecated no-op (removed in V3.2): the TUI is no longer launched by default
    #[arg(long, hide = true)]
    no_tui: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// List registered projects
    List {
        /// Include plugin-contributed facts (subtitle/detail fragments) in the
        /// JSON rows. Without this flag output is byte-identical to `list`.
        #[arg(long)]
        facts: bool,
    },
    /// Search projects by name
    Search { term: String },
    /// Register a project directory
    Add {
        path: PathBuf,
        #[arg(short, long)]
        name: Option<String>,
    },
    /// Rename a project (id and path stay stable)
    Rename {
        name_or_id: String,
        new_name: String,
    },
    /// Remove a project registration
    Remove { id: String },
    /// Open a project (marks opened; prints path)
    Open {
        name_or_id: String,
        /// Also open the project in a new Rex Terminal window
        #[arg(long)]
        rex: bool,
    },
    /// Show project details
    Info { name_or_id: String },
    /// Toggle favorite flag on a project
    Favorite { name_or_id: String },
    /// List a project's files (relative paths) for quick-open
    Files {
        /// Project name or id; omitted means the session's selected project
        #[arg(long)]
        project: Option<String>,
        /// Rex session whose stored panel selection is used when --project is absent
        #[arg(long, value_name = "SESSION")]
        session: Option<String>,
        /// Case-insensitive substring filter on relative paths
        #[arg(long)]
        query: Option<String>,
    },
    /// Scan configured discovery roots; candidates NOT auto-registered
    Discover,
    /// Refresh availability of registered projects
    Refresh,
    /// Show configuration
    Config {
        #[command(subcommand)]
        cmd: Option<ConfigCommands>,
    },
    /// Print the version
    Version,
    /// Print the agent skill/context for querying projects and Rex sessions
    Skill,
    /// List recent local Claude Code and Codex transcript sessions
    History {
        /// Maximum number of sessions to show
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Plugin management (Phase 3)
    Plugin {
        #[command(subcommand)]
        cmd: PluginCommands,
    },
    /// Read-only Git queries (JSON contract)
    Git {
        #[command(subcommand)]
        cmd: git_cmd::GitCommands,
    },
    /// Transcript-derived agent Git attribution (JSON contract)
    Agent {
        #[command(subcommand)]
        cmd: agent_cmd::AgentCommands,
    },
    /// Open or reuse the Git workspace layer for a session
    GitWorkspaceOpen {
        /// Rex session to open the workspace in
        #[arg(long)]
        session: String,
        /// Repository path (any path inside the work tree)
        #[arg(long)]
        repo: PathBuf,
        /// Initial view
        #[arg(long, value_enum, default_value = "changes")]
        view: rex_explorer_cli::git_workspace::OpenView,
        /// Commit to show or select
        #[arg(long)]
        sha: Option<String>,
        /// File to select
        #[arg(long, allow_hyphen_values = true)]
        file: Option<String>,
        /// Side of the changes the file selection targets
        #[arg(long, value_enum, default_value = "unstaged")]
        side: rex_explorer_cli::git_workspace::OpenSide,
        /// Worktree to select in the Worktrees view
        #[arg(long, allow_hyphen_values = true)]
        worktree: Option<PathBuf>,
        /// Action to start for the selected worktree
        #[arg(long, value_enum)]
        worktree_action: Option<rex_explorer_cli::git_workspace::OpenWorktreeAction>,
        /// Branch to check out with `--view checkout`
        #[arg(long, allow_hyphen_values = true)]
        branch: Option<String>,
        /// Agent block whose session changes to show (`--view session-changes`)
        #[arg(long)]
        block: Option<String>,
    },
    /// Internal: interactive Git workspace pane (renders to a tty)
    #[command(hide = true)]
    GitWorkspace {
        /// Rex session the pane belongs to
        #[arg(long)]
        session: String,
        /// Repository path (any path inside the work tree)
        #[arg(long)]
        repo: PathBuf,
        /// Initial view
        #[arg(long, value_enum, default_value = "changes")]
        view: rex_explorer_cli::git_workspace::OpenView,
        /// Commit to select (graph) or show (commit view)
        #[arg(long)]
        sha: Option<String>,
        /// File to select in the changes or commit view
        #[arg(long, allow_hyphen_values = true)]
        file: Option<String>,
        /// Side of the changes the file selection targets
        #[arg(long, value_enum, default_value = "unstaged")]
        side: rex_explorer_cli::git_workspace::OpenSide,
        /// Worktree to select in the Worktrees view
        #[arg(long, allow_hyphen_values = true)]
        worktree: Option<PathBuf>,
        /// Action to start for the selected worktree
        #[arg(long, value_enum)]
        worktree_action: Option<rex_explorer_cli::git_workspace::OpenWorktreeAction>,
        /// Branch to check out with `--view checkout`
        #[arg(long, allow_hyphen_values = true)]
        branch: Option<String>,
        /// Agent block whose session changes to show (`--view session-changes`)
        #[arg(long)]
        block: Option<String>,
    },
    /// Removed in V3.2: rex-explorer is headless (error exit if invoked)
    Tui,
    /// Manage repositories associated with a project
    Repo {
        #[command(subcommand)]
        cmd: RepoCommands,
    },
    /// Show project status as plain text (status pane content)
    Status {
        /// Project name or id
        #[arg(long)]
        project: String,
        /// Re-render every N seconds (line rewrite, no alt screen)
        #[arg(long)]
        refresh: Option<u64>,
        /// ANSI colors: auto, always, or never
        #[arg(long, value_enum, default_value = "auto")]
        color: rex_explorer_cli::render::ColorMode,
    },
    /// Show the projects panel (project list + selected project status;
    /// right-sidebar content)
    Panel {
        /// Selected project name or id (default: most recently opened)
        #[arg(long)]
        project: Option<String>,
        /// Re-render every N seconds (line rewrite, no alt screen)
        #[arg(long)]
        refresh: Option<u64>,
        /// ANSI colors: auto, always, or never
        #[arg(long, value_enum, default_value = "auto")]
        color: rex_explorer_cli::render::ColorMode,
        /// Print the panel's fitted column count and exit (no rendering)
        #[arg(long)]
        columns: bool,
        /// Print the panel's current data as JSON and exit: live sessions
        /// with their raw Program Status states, projects, and selection.
        #[arg(long)]
        snapshot: bool,
        /// Set the project the panel shows (name or id) for this session;
        /// a live panel picks the change up on its next refresh. Pass an
        /// empty string to clear the stored selection.
        #[arg(long, value_name = "ID_OR_NAME")]
        select: Option<String>,
        /// The Rex session whose panel selection --select writes (the
        /// action passes its own session id)
        #[arg(long, value_name = "SESSION")]
        session: Option<String>,
        /// Store the sidebar side for --session; running panels pick it up
        /// on their next tick without a restart.
        #[arg(long, value_enum, value_name = "SIDE")]
        set_side: Option<rex_explorer_cli::panel::PanelSide>,
        /// Resize an existing panel block to a share of the window, via the
        /// Rex CLI (an action's own resize is refused by the server's owner
        /// check; a separate process has the permission). Needs --block and
        /// --anchor.
        #[arg(long, value_name = "BLOCK")]
        fit_block: Option<String>,
        /// The anchor pane whose split holds the panel (with --fit-block)
        #[arg(long, value_name = "BLOCK")]
        fit_anchor: Option<String>,
        /// The panel's share of the window width (with --fit-block)
        #[arg(long, default_value_t = 0.28)]
        fit_share: f64,
        /// Side the fitted panel sits on (with --fit-block)
        #[arg(long, value_enum, default_value = "right")]
        fit_side: rex_explorer_cli::panel::PanelSide,
        /// Remember BLOCK as the panel hidden in --window for --session, so
        /// the tab backfill leaves that tab hidden until it is shown again.
        #[arg(long, value_name = "BLOCK")]
        remember_hidden: Option<String>,
        /// Forget hidden-panel marks for BLOCK (when it is shown again).
        #[arg(long, value_name = "BLOCK")]
        forget_hidden: Option<String>,
        /// Print the panel block hidden in --window for --session as JSON.
        #[arg(long)]
        hidden_panel: bool,
        /// The Rex window a hidden-panel mark belongs to.
        #[arg(long, value_name = "WINDOW")]
        window: Option<String>,
        /// Give every tab of this session a panel: a tab without one gets a
        /// new `rex-explorer panel` process on the next refresh tick. Set by
        /// `setup({ panel_tabs = true })`; off by default so one panel per
        /// session stays the ordinary case.
        #[arg(long)]
        ensure_tabs: bool,
        /// Which side of the window the sidebar sits on: `right` (default)
        /// or `left`. Set by `setup({ panel_side = "left" })`.
        #[arg(long, value_enum, default_value = "right")]
        side: rex_explorer_cli::panel::PanelSide,
        /// The view the panel opens on: `terminal` (the default), `files`, or `git`
        /// (the selected project's tree). The toolbar switches it at runtime;
        /// a click on a folder expands it, on a file opens it in the content-area viewer pane.
        #[arg(long, value_name = "VIEW", default_value = "terminal")]
        view: rex_explorer_cli::panel::PanelView,
        /// Which sizes the Files view shows: `all` (files and directories),
        /// `files` (file sizes only, no directory walks), or `off` (no size
        /// column). Set by `setup({ files_size = ... })`.
        #[arg(long, value_enum, value_name = "MODE", default_value = "all")]
        files_size: rex_explorer_cli::panel::FilesSize,
        /// Dim git-ignored entries in the Files view. Set by
        /// `setup({ files_dim_ignored = false })`.
        #[arg(long, value_name = "BOOL", default_value_t = true, action = clap::ArgAction::Set)]
        files_dim_ignored: bool,
    },
    /// Show a file in the content-area viewer pane. Started by the panel
    /// when a tree row is clicked; paints the file (line numbers, no
    /// alt-screen) and stays alive to switch files over a local socket.
    View {
        /// The file to show
        path: std::path::PathBuf,
        /// Directory to show the path relative to
        #[arg(long)]
        root: Option<std::path::PathBuf>,
        /// Open the working-tree vs HEAD diff when the file has one; clicking
        /// the same file again toggles between diff and source.
        #[arg(long)]
        diff: bool,
    },
    /// Open a project file in the content-area viewer pane, reusing/reopening
    /// the viewer for the action's session
    OpenFile {
        /// Project name or id
        #[arg(long)]
        project: String,
        /// File path relative to the project root
        #[arg(long)]
        path: String,
        /// Rex session whose window receives the viewer (the action's session)
        #[arg(long, value_name = "SESSION")]
        session: String,
        /// The block the action ran in; anchors the viewer when needed
        #[arg(long, value_name = "BLOCK")]
        anchor: Option<String>,
        /// Side of the window the panel occupies when no stored side exists
        #[arg(long, value_enum, default_value = "right")]
        side: rex_explorer_cli::panel::PanelSide,
    },
    /// Check that the setup does what it says: Rex loaded the actions, the
    /// running panels match the configuration, the binary exists, the
    /// running panel panes' commands resolve, and the tab backfill's lock
    /// directory is usable. Exits 1 on a failure.
    Doctor {
        /// Output the report as JSON
        #[arg(long)]
        json: bool,
        /// Close stale rex-explorer panel panes (then report the after-state)
        #[arg(long)]
        fix: bool,
    },
    /// Wire the Lua adapter into Rex's init.lua: idempotent, backs the
    /// file up before the first write, and reports the reload step. With
    /// --remove, undo it instead: strip the adapter block (backed up
    /// first) and report the reload step.
    Setup {
        /// Directory holding the `rex-explorer` Lua module (auto-detected
        /// from the running binary when omitted)
        #[arg(long, value_name = "DIR")]
        lua_dir: Option<PathBuf>,
        /// Remove the adapter block instead of adding it
        #[arg(long)]
        remove: bool,
    },
    /// Undo the install: strip the adapter block `setup` added to Rex's
    /// init.lua (backed up first), and remove the symlinks and version
    /// directories install.sh created — only when this binary is one of
    /// those symlinks. App data is never touched.
    Uninstall,
    /// Move an install.sh install to the newest GitHub release: download,
    /// verify against SHA256SUMS, unpack into a new version directory, and
    /// re-point the bin symlinks. Old versions stay for rollback. A no-op
    /// when this already is the newest release. Set GITHUB_TOKEN (or
    /// GH_TOKEN) to authenticate requests to api.github.com and avoid
    /// the anonymous API rate limit.
    Upgrade {
        /// Internal, hidden: run the post-relink steps (adapter rewire,
        /// panel respawn) in the freshly installed binary, which the
        /// pre-upgrade one execs into. The argument is the version the
        /// upgrade upgraded from, for the rewire.
        #[arg(long, hide = true)]
        post_install: Option<String>,
    },
}

#[derive(Subcommand)]
enum ConfigCommands {
    /// Print the effective configuration as TOML
    Show,
}

fn data_dir() -> PathBuf {
    rex_explorer_cli::data_dir()
}

fn load_config() -> Result<GlobalConfig> {
    let dir = data_dir();
    Ok(GlobalConfig::load(&dir.join("config.toml"))?)
}

fn load_registry() -> Result<Registry> {
    let dir = data_dir();
    let mut db = Database::open(&dir.join("database.sqlite"))?;
    db.migrate()?;
    Ok(Registry::new(Box::new(SqliteStore::new(db))))
}

/// Tokio runtime for the bounded plugin-collection passes (`list --facts`,
/// `status`). Only built when a command actually needs it.
fn collection_runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

/// `list --facts`: one bounded collection pass covering every project.
fn collect_list_facts(
    projects: &[rex_explorer_core::Project],
) -> Result<Vec<Vec<FactContribution>>> {
    let dir = data_dir();
    let (_, db_path) = (dir.join("plugins"), dir.join("database.sqlite"));
    let contexts: Vec<ContributionContext> = projects
        .iter()
        .map(|project| ContributionContext {
            project_id: Some(project.id.to_string()),
            name: Some(project.name.clone()),
            root_path: Some(project.root_path.display().to_string()),
        })
        .collect();
    Ok(collection_runtime()?.block_on(collect::collect_facts(&dir, &db_path, &contexts)))
}

fn print_config(cmd: Option<ConfigCommands>) -> Result<()> {
    match cmd {
        None | Some(ConfigCommands::Show) => {
            let config = load_config()?;
            println!("{}", toml::to_string_pretty(&config)?);
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let format = cli.format.unwrap_or(Format::Table);

    // Commands that must work without a usable database.
    let command = match cli.command {
        Some(Commands::Version) => {
            println!("rex-explorer {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some(Commands::Skill) => {
            print!("{}", include_str!("../../../skill/SKILL.md"));
            return Ok(());
        }
        Some(Commands::History { limit }) => {
            let rows = rex_explorer_cli::history::recent_sessions(limit);
            match format {
                Format::Json => println!("{}", serde_json::to_string_pretty(&rows)?),
                Format::Table => {
                    let now = rex_explorer_cli::history::now_secs();
                    for row in &rows {
                        println!(
                            "{}\t{}\t{}\t{}\t{}",
                            row.agent,
                            rex_explorer_cli::history::last_active_age(row, now),
                            row.cwd.as_deref().unwrap_or("-"),
                            row.title,
                            row.id
                        );
                    }
                }
            }
            return Ok(());
        }
        Some(Commands::Doctor { json, fix }) => {
            let checks = if fix {
                rex_explorer_cli::doctor::run_fix(json)?
            } else {
                let checks = rex_explorer_cli::doctor::run();
                rex_explorer_cli::doctor::print(&checks, json)?;
                checks
            };
            if rex_explorer_cli::doctor::failed(&checks) {
                std::process::exit(1);
            }
            return Ok(());
        }
        Some(Commands::Setup { lua_dir, remove }) => {
            if remove {
                return rex_explorer_cli::setup::run_remove();
            }
            return rex_explorer_cli::setup::run(lua_dir);
        }
        Some(Commands::Uninstall) => {
            return rex_explorer_cli::setup::run_uninstall();
        }
        Some(Commands::Upgrade { post_install }) => {
            return rex_explorer_cli::upgrade::run(post_install.as_deref());
        }
        Some(Commands::View { path, root, diff }) => {
            return rex_explorer_cli::viewer::run(&path, root.as_deref(), diff);
        }
        Some(Commands::GitWorkspaceOpen {
            session,
            repo,
            view,
            sha,
            file,
            side,
            worktree,
            worktree_action,
            branch,
            block,
        }) => {
            return rex_explorer_cli::git_workspace::open::run(
                &session,
                &repo,
                rex_explorer_cli::git_workspace::OpenOptions {
                    view,
                    sha: sha.as_deref(),
                    file: file.as_deref(),
                    side,
                    worktree: rex_explorer_cli::git_workspace::WorktreeOpen {
                        path: worktree.as_deref(),
                        action: worktree_action,
                    },
                    branch: branch.as_deref(),
                    block: block.as_deref(),
                },
            );
        }
        Some(Commands::GitWorkspace {
            session,
            repo,
            view,
            sha,
            file,
            side,
            worktree,
            worktree_action,
            branch,
            block,
        }) => {
            return rex_explorer_cli::git_workspace::run(
                session,
                &repo,
                rex_explorer_cli::git_workspace::OpenOptions {
                    view,
                    sha: sha.as_deref(),
                    file: file.as_deref(),
                    side,
                    worktree: rex_explorer_cli::git_workspace::WorktreeOpen {
                        path: worktree.as_deref(),
                        action: worktree_action,
                    },
                    branch: branch.as_deref(),
                    block: block.as_deref(),
                },
            );
        }
        Some(Commands::Git { cmd }) => {
            return git_cmd::run(cmd, format);
        }
        Some(Commands::Agent { cmd }) => {
            return agent_cmd::run(cmd, format);
        }
        Some(Commands::Config { cmd }) => {
            print_config(cmd)?;
            return Ok(());
        }
        other => other,
    };

    // Plugin commands need the database for enabled state and manifest sync.
    let command = match command {
        Some(Commands::Plugin { cmd }) => {
            let dir = data_dir();
            let plugins_dir = dir.join("plugins");
            let mut db = Database::open(&dir.join("database.sqlite"))?;
            db.migrate()?;
            let code = plugin_cmd::run(cmd, &plugins_dir, &db, format)?;
            if code != 0 {
                std::process::exit(code);
            }
            return Ok(());
        }
        other => other,
    };

    let config = load_config()?;
    let registry = load_registry()?;

    if cli.no_tui {
        eprintln!("warning: --no-tui is deprecated and ignored; the TUI was removed in V3.2");
    }

    if matches!(command, Some(Commands::Tui)) {
        // The TUI was removed in V3.2 (spec §15: no TUI in any form).
        eprintln!(
            "error: 'rex-explorer tui' was removed in V3.2; rex-explorer is headless — use Rex actions or the CLI"
        );
        std::process::exit(1);
    }

    match command.unwrap_or(Commands::List { facts: false }) {
        Commands::Agent { .. } => {
            unreachable!("agent commands are dispatched before registry loading")
        }
        Commands::List { facts } => {
            registry.refresh_availability()?;
            let projects = commands::list(&registry)?;
            match format {
                Format::Json if facts => {
                    let batch = collect_list_facts(&projects)?;
                    println!(
                        "{}",
                        commands::list_json_with_facts(&registry, Some(&batch))?
                    );
                }
                Format::Json => println!("{}", commands::list_json(&registry)?),
                Format::Table => {
                    for p in &projects {
                        let fav = if p.favorite { "*" } else { " " };
                        let avail = if p.available { "" } else { " (unavailable)" };
                        println!("{fav} {}\t{}{}", p.name, p.root_path.display(), avail);
                    }
                }
            }
        }
        Commands::Search { term } => {
            let hits = commands::search(&registry, &term)?;
            match format {
                Format::Json => println!("{}", serde_json::to_string_pretty(&hits)?),
                Format::Table => {
                    for p in &hits {
                        println!("{}\t{}", p.name, p.root_path.display());
                    }
                }
            }
        }
        Commands::Add { path, name } => {
            let expanded = rex_explorer_core::config::expand_tilde(&path.to_string_lossy())?;
            let path = std::fs::canonicalize(&expanded).unwrap_or(expanded);
            let p = commands::add(&registry, &path, name)?;
            match format {
                Format::Json => rex_explorer_cli::output::print_json(&p)?,
                Format::Table => println!("registered {} ({})", p.name, p.id),
            }
        }
        Commands::Rename {
            name_or_id,
            new_name,
        } => {
            let project = commands::rename(&registry, &name_or_id, &new_name)?;
            match format {
                Format::Json => rex_explorer_cli::output::print_json(&project)?,
                Format::Table => println!("renamed {} to {}", project.id, project.name),
            }
        }
        Commands::Remove { id } => {
            let uuid = uuid::Uuid::parse_str(&id)
                .map_err(|_| anyhow::anyhow!("invalid project id: {id}"))?;
            commands::remove(&registry, &uuid)?;
            match format {
                Format::Json => rex_explorer_cli::output::print_json(
                    &rex_explorer_cli::output::MutationOk::new("remove", Some(&id)),
                )?,
                Format::Table => println!("removed {id}"),
            }
        }
        Commands::Open { name_or_id, rex } => {
            let p = commands::open(&registry, &name_or_id)?;
            match format {
                Format::Json => {
                    // stdout stays a single JSON document (the Project record);
                    // the Rex window id goes to stderr when --rex is used.
                    if rex {
                        let window_id = rex_bridge::open_in_rex(&p)?;
                        // V3 bookkeeping (spec §6.1/§7.1): record the
                        // session-label snapshot for find-or-create; the
                        // label carries no liveness claim.
                        if let Err(e) = registry.record_open(p.id, &p.name) {
                            eprintln!("warning: failed to record Rex session: {e}");
                        }
                        rex_explorer_cli::output::print_json(&p)?;
                        eprintln!("opened Rex window: {window_id}");
                    } else {
                        rex_explorer_cli::output::print_json(&p)?;
                    }
                }
                Format::Table => {
                    if rex {
                        let window_id = rex_bridge::open_in_rex(&p)?;
                        if let Err(e) = registry.record_open(p.id, &p.name) {
                            eprintln!("warning: failed to record Rex session: {e}");
                        }
                        println!("{}", p.root_path.display());
                        println!("opened Rex window: {window_id}");
                    } else {
                        println!("{}", p.root_path.display());
                    }
                }
            }
        }
        Commands::Info { name_or_id } => {
            let project = commands::resolve(&registry, &name_or_id)?;
            match format {
                Format::Json => println!("{}", serde_json::to_string_pretty(&project)?),
                Format::Table => {
                    println!("id:          {}", project.id);
                    println!("name:        {}", project.name);
                    println!("path:        {}", project.root_path.display());
                    println!("favorite:    {}", project.favorite);
                    println!("available:   {}", project.available);
                    println!("created:     {}", project.created_at);
                    println!("last opened: {:?}", project.last_opened_at);
                }
            }
        }
        Commands::Config { .. }
        | Commands::Version
        | Commands::Skill
        | Commands::History { .. }
        | Commands::Doctor { .. }
        | Commands::Setup { .. }
        | Commands::Uninstall
        | Commands::Upgrade { .. }
        | Commands::View { .. }
        | Commands::Git { .. }
        | Commands::GitWorkspaceOpen { .. }
        | Commands::GitWorkspace { .. } => {
            unreachable!(
                "config, version, doctor, setup, uninstall and upgrade are handled before app load"
            )
        }
        Commands::Favorite { name_or_id } => {
            let p = commands::resolve(&registry, &name_or_id)?;
            let now_fav = !p.favorite;
            commands::favorite(&registry, &p.id, now_fav)?;
            match format {
                Format::Json => rex_explorer_cli::output::print_json(&registry.get(p.id)?)?,
                Format::Table => println!(
                    "{} {} {}",
                    if now_fav { "favorited" } else { "unfavorited" },
                    p.name,
                    p.id
                ),
            }
        }
        Commands::Files {
            project,
            session,
            query,
        } => {
            let dir = data_dir();
            let selected = match project {
                Some(reference) => Some(commands::resolve(&registry, &reference)?),
                None => {
                    let session_id = session
                        .ok_or_else(|| anyhow::anyhow!("files needs --project or --session"))?;
                    let stored =
                        rex_explorer_cli::panel::read_selection(&dir, Some(session_id.as_str()));
                    match stored {
                        Some(reference) => match commands::resolve(&registry, &reference) {
                            Ok(project) => Some(project),
                            Err(rex_explorer_core::Error::NotFound(_)) => None,
                            Err(error) => return Err(error.into()),
                        },
                        None => None,
                    }
                }
            };
            let listing = match &selected {
                Some(project) => {
                    if !project.root_path.is_dir() {
                        anyhow::bail!(
                            "project path is not a directory: {}",
                            project.root_path.display()
                        );
                    }
                    Some(rex_explorer_cli::panel::list_project_files(
                        &project.root_path,
                        query.as_deref(),
                    ))
                }
                None => None,
            };
            match format {
                Format::Json => {
                    let value = match (&selected, &listing) {
                        (Some(project), Some(listing)) => serde_json::json!({
                            "project_id": project.id.to_string(),
                            "project_name": project.name,
                            "root_path": project.root_path.display().to_string(),
                            "query": query,
                            "files": listing.files,
                            "total": listing.total,
                            "truncated": listing.truncated,
                        }),
                        _ => serde_json::json!({
                            "project_id": serde_json::Value::Null,
                            "project_name": serde_json::Value::Null,
                            "root_path": serde_json::Value::Null,
                            "query": query,
                            "files": Vec::<String>::new(),
                            "total": 0,
                            "truncated": false,
                        }),
                    };
                    println!("{}", serde_json::to_string_pretty(&value)?);
                }
                Format::Table => match (&selected, &listing) {
                    (Some(_), Some(listing)) => {
                        for rel in &listing.files {
                            println!("{rel}");
                        }
                        if listing.truncated {
                            println!(
                                "... and {} more (use --query to narrow)",
                                listing.total - listing.files.len()
                            );
                        }
                    }
                    _ => println!("no selected project"),
                },
            }
        }
        Commands::OpenFile {
            project,
            path,
            session,
            anchor,
            side,
        } => {
            let project = commands::resolve(&registry, &project)?;
            if !project.root_path.is_dir() {
                anyhow::bail!(
                    "project path is not a directory: {}",
                    project.root_path.display()
                );
            }
            rex_explorer_cli::panel::resolve_project_file(&project.root_path, &path)?;
            let dir = data_dir();
            let side =
                rex_explorer_cli::panel::read_panel_side(&dir, Some(&session)).unwrap_or(side);
            let opened = rex_explorer_cli::panel::open_file_in_viewer(
                &project.root_path,
                &path,
                &session,
                anchor.as_deref(),
                side,
            )?;
            let viewer_block_id = opened
                .viewer_block_id
                .ok_or_else(|| anyhow::anyhow!("the viewer pane did not open"))?;
            match format {
                Format::Json => {
                    let value = serde_json::json!({
                        "ok": true,
                        "project_id": project.id.to_string(),
                        "root_path": project.root_path.display().to_string(),
                        "path": path,
                        "viewer_block_id": viewer_block_id,
                        "reused": opened.reused,
                    });
                    println!("{}", serde_json::to_string_pretty(&value)?);
                }
                Format::Table => {
                    println!("opened {path} in viewer {viewer_block_id}");
                }
            }
        }
        Commands::Discover => {
            let candidates = commands::discover(&registry, &config.discovery)?;
            match format {
                Format::Json => println!("{}", serde_json::to_string_pretty(&candidates)?),
                Format::Table => {
                    if candidates.is_empty() {
                        println!("no new projects found");
                    }
                    for c in &candidates {
                        let mark = if c.already_registered {
                            " (registered)"
                        } else {
                            ""
                        };
                        let git = if c.is_git { " [git]" } else { "" };
                        println!("{}{}\t{}{}", c.name, git, c.path.display(), mark);
                    }
                }
            }
        }
        Commands::Refresh => {
            registry.refresh_availability()?;
            let n = commands::list(&registry)?
                .iter()
                .filter(|p| !p.available)
                .count();
            match format {
                Format::Json => {
                    // The Lua adapter surfaces this count in its confirm line.
                    let mut value =
                        serde_json::json!({ "ok": true, "action": "refresh", "id": null });
                    value["unavailable"] = serde_json::json!(n);
                    rex_explorer_cli::output::print_json(&value)?
                }
                Format::Table => println!("refreshed; {} unavailable", n),
            }
        }
        Commands::Plugin { .. } => unreachable!("plugin commands handled before app load"),
        Commands::Tui => unreachable!("tui handled before app load"),
        Commands::Repo { cmd } => match cmd {
            RepoCommands::Add {
                name_or_id,
                path,
                remote_url,
                default_branch,
            } => {
                let project = commands::resolve(&registry, &name_or_id)?;
                let expanded = rex_explorer_core::config::expand_tilde(&path.to_string_lossy())?;
                let path = std::fs::canonicalize(&expanded).unwrap_or(expanded);
                let repository = rex_explorer_core::repository::Repository::new(
                    path.clone(),
                    remote_url,
                    default_branch,
                )?;
                let stored = registry.add_repository(project.id, &repository)?;
                match format {
                    Format::Json => rex_explorer_cli::output::print_json(&stored)?,
                    Format::Table => println!(
                        "added repository {} to {}: {}",
                        stored.id,
                        project.name,
                        stored.root_path.display()
                    ),
                }
            }
            RepoCommands::List { name_or_id } => {
                let project = commands::resolve(&registry, &name_or_id)?;
                let repos = registry.repositories_for(project.id)?;
                match format {
                    Format::Json => println!("{}", serde_json::to_string_pretty(&repos)?),
                    Format::Table => {
                        if repos.is_empty() {
                            println!("no repositories");
                        }
                        for repo in repos {
                            let remote = repo.remote_url.as_deref().unwrap_or("-");
                            let branch = repo.default_branch.as_deref().unwrap_or("-");
                            println!(
                                "{}	{}	{}	{}",
                                repo.id,
                                repo.root_path.display(),
                                remote,
                                branch
                            );
                        }
                    }
                }
            }
            RepoCommands::Remove {
                name_or_id,
                repo_id,
            } => {
                let project = commands::resolve(&registry, &name_or_id)?;
                let uuid = uuid::Uuid::parse_str(&repo_id)
                    .map_err(|_| anyhow::anyhow!("invalid repository id: {repo_id}"))?;
                registry.remove_repository(project.id, uuid)?;
                match format {
                    Format::Json => rex_explorer_cli::output::print_json(
                        &rex_explorer_cli::output::MutationOk::new("repo-remove", Some(&repo_id)),
                    )?,
                    Format::Table => println!("removed repository {repo_id} from {}", project.name),
                }
            }
        },
        Commands::Status {
            project,
            refresh,
            color,
        } => {
            let dir = data_dir();
            let db_path = dir.join("database.sqlite");
            let data_dir = dir.clone();
            rex_explorer_cli::render::run_status_with_sections(
                &registry,
                &project,
                refresh,
                color,
                |project| {
                    let context = ContributionContext {
                        project_id: Some(project.id.to_string()),
                        name: Some(project.name.clone()),
                        root_path: Some(project.root_path.display().to_string()),
                    };
                    let Ok(runtime) = collection_runtime() else {
                        return Vec::new();
                    };
                    runtime.block_on(collect::collect_sections(&data_dir, &db_path, &context))
                },
            )?;
        }
        Commands::Panel {
            project,
            refresh,
            color,
            columns,
            snapshot,
            select,
            session,
            set_side,
            fit_block,
            fit_anchor,
            fit_share,
            fit_side,
            remember_hidden,
            forget_hidden,
            hidden_panel,
            window,
            ensure_tabs,
            side,
            view,
            files_size,
            files_dim_ignored,
        } => {
            if let Some(block) = fit_block {
                let anchor = fit_anchor.unwrap_or_default();
                return rex_explorer_cli::panel::fit_pane(&block, &anchor, fit_share, fit_side);
            }
            let dir = data_dir();
            if let Some(side) = set_side {
                let session_id = session.ok_or_else(|| {
                    anyhow::anyhow!("--set-side needs --session (the panel's session id)")
                })?;
                rex_explorer_cli::panel::write_panel_side(&dir, &session_id, side)?;
                let value = serde_json::json!({
                    "ok": true,
                    "action": "panel-side",
                    "side": side.as_str(),
                    "session_id": session_id,
                });
                rex_explorer_cli::output::print_json(&value)?;
                return Ok(());
            }
            if let Some(block_id) = remember_hidden {
                let session_id = session.ok_or_else(|| {
                    anyhow::anyhow!("--remember-hidden needs --session (the panel's session id)")
                })?;
                let window_id = window.ok_or_else(|| {
                    anyhow::anyhow!("--remember-hidden needs --window (the panel's window id)")
                })?;
                rex_explorer_cli::panel::write_hidden_block(
                    &dir,
                    &session_id,
                    &window_id,
                    &block_id,
                )?;
                let value = serde_json::json!({
                    "ok": true,
                    "action": "panel-hidden",
                    "block_id": block_id,
                    "window_id": window_id,
                });
                rex_explorer_cli::output::print_json(&value)?;
                return Ok(());
            }
            if let Some(block_id) = forget_hidden {
                let session_id = session.ok_or_else(|| {
                    anyhow::anyhow!("--forget-hidden needs --session (the panel's session id)")
                })?;
                rex_explorer_cli::panel::clear_hidden_block(&dir, &session_id, &block_id)?;
                let value = serde_json::json!({
                    "ok": true,
                    "action": "panel-hidden-cleared",
                    "block_id": block_id,
                });
                rex_explorer_cli::output::print_json(&value)?;
                return Ok(());
            }
            if hidden_panel {
                let session_id = session.ok_or_else(|| {
                    anyhow::anyhow!("--hidden-panel needs --session (the panel's session id)")
                })?;
                let window_id = window.ok_or_else(|| {
                    anyhow::anyhow!("--hidden-panel needs --window (the panel's window id)")
                })?;
                let block_id =
                    rex_explorer_cli::panel::read_hidden_block(&dir, &session_id, &window_id);
                let value = serde_json::json!({
                    "ok": true,
                    "action": "panel-hidden-get",
                    "block_id": block_id,
                });
                rex_explorer_cli::output::print_json(&value)?;
                return Ok(());
            }
            if let Some(reference) = select {
                let session_id = session.ok_or_else(|| {
                    anyhow::anyhow!("--select needs --session (the panel's session id)")
                })?;
                let cleared = reference.trim().is_empty();
                if !cleared {
                    // Resolve first so a typo is an error, not a panel that
                    // silently falls back to recency.
                    commands::resolve(&registry, reference.trim())?;
                }
                rex_explorer_cli::panel::write_selection(
                    &dir,
                    &session_id,
                    if cleared { None } else { Some(&reference) },
                )?;
                let value = serde_json::json!({
                    "ok": true,
                    "action": "panel-select",
                    "selected": if cleared {
                        serde_json::Value::Null
                    } else {
                        serde_json::json!(reference.trim())
                    },
                });
                rex_explorer_cli::output::print_json(&value)?;
                return Ok(());
            }
            let db_path = dir.join("database.sqlite");
            let data_dir = dir.clone();
            let sections = |project: &rex_explorer_core::Project| {
                let context = ContributionContext {
                    project_id: Some(project.id.to_string()),
                    name: Some(project.name.clone()),
                    root_path: Some(project.root_path.display().to_string()),
                };
                let Ok(runtime) = collection_runtime() else {
                    return Vec::new();
                };
                runtime.block_on(collect::collect_sections(&data_dir, &db_path, &context))
            };
            if columns {
                // A panel started from a layout has no session id to pass;
                // `--columns` reports the same frame the live panel draws.
                let current = session
                    .as_deref()
                    .map(str::to_string)
                    .or_else(rex_explorer_cli::panel::discover_session);
                rex_explorer_cli::panel::print_columns(
                    &registry,
                    project,
                    rex_explorer_cli::panel::list_sessions(current.as_deref()),
                    sections,
                )?;
            } else if snapshot {
                let current = session
                    .as_deref()
                    .map(str::to_string)
                    .or_else(rex_explorer_cli::panel::discover_session);
                let sessions = rex_explorer_cli::panel::list_sessions(current.as_deref());
                let model = rex_explorer_cli::panel::build_panel_model(
                    &registry,
                    project.as_deref(),
                    sessions,
                    sections,
                )?;
                let mut value = rex_explorer_cli::panel::panel_snapshot(&model, current.as_deref());
                value["history"] =
                    serde_json::json!(rex_explorer_cli::history::recent_history(20).rows);
                rex_explorer_cli::output::print_json(&value)?;
            } else {
                rex_explorer_cli::panel::run_panel(
                    &registry,
                    rex_explorer_cli::panel::PanelRunOptions {
                        project_ref: project,
                        refresh,
                        color,
                        data_dir: &dir,
                        session_id: session.as_deref(),
                        ensure_tabs,
                        side,
                        initial_view: view,
                        files_size,
                        files_dim_ignored,
                    },
                    sections,
                )?;
            }
        }
    }
    Ok(())
}
