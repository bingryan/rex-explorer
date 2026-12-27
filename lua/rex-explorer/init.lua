-- Rex Terminal Lua action adapter for rex-explorer (V3, spec §4.2).
--
-- A thin layer between Rex and the headless CLI: it registers actions that
-- ask Rex's own picker for everything, and drives the CLI through the `cli`,
-- `items` and `sessions` modules. Outside Rex, `setup` registers nothing and
-- the actions return { ok = false, error = ... } instead of raising.
--
-- The actions live here (spec §4.1):
--   explorer_open       pick a project, find or make its session, foreground it
--   explorer_open_repo  pick a repository in a project, open or reuse its tab
--   explorer_new        name + path inputs, register, then offer to open it
--   explorer_add_repo   pick a project, type a repository path, associate it
--   explorer_remove     pick a project, confirm, drop its registration only
--   explorer_rename     pick a project, type a new name
--   explorer_favorite   pick a project, toggle its favorite flag
--   explorer_pick       generic UI-only picker for sidebar row menus
--   explorer_status     split a status pane for the current project
--   explorer_layout     open the configured layout in the project's session
-- Refresh and discover arrive in Task 1.5.

local cli = require("rex-explorer.cli")
local items = require("rex-explorer.items")
local layout = require("rex-explorer.layout")
local panel = require("rex-explorer.panel")
local sessions = require("rex-explorer.sessions")

local M = {}

-- What other modules and the tests reach.
M.cli = cli
M.items = items
M.layout = layout
M.sessions = sessions

M.degraded = (type(rex) ~= "table")

-- The ids the offer picker answers with after a path is registered.
M.OPEN_NOW = "open-now"
M.NOT_NOW = "not-now"

-- The id the removal confirmation answers with (explorer_remove).
M.REMOVE = "remove"

local function ui_available()
  return type(rex) == "table"
    and type(rex.ui) == "table"
    and type(rex.ui.pick) == "function"
end

local function input_available()
  return type(rex) == "table"
    and type(rex.ui) == "table"
    and type(rex.ui.input) == "function"
end

local function rex_available()
  return ui_available()
    and input_available()
    and type(rex.action) == "function"
    and type(rex.layout) == "table"
    and type(rex.layout.block) == "function"
    and type(rex.session) == "table"
    and type(rex.session.new_window) == "function"
end

-- The host OS, used only to choose a platform-native default for the panel
-- toggle shortcut. Lua 5.1 has no portable uname, so Windows is detected by
-- its path separator / OS variable and macOS by a system marker file; every
-- other host (Linux/BSD) takes the Ctrl+Shift+E default.
local function host_os()
  if type(package) == "table" and type(package.config) == "string"
    and package.config:sub(1, 1) == "\\" then
    return "windows"
  end
  if type(os) == "table" and type(os.getenv) == "function"
    and os.getenv("OS") == "Windows_NT" then
    return "windows"
  end
  if type(io) == "table" and type(io.open) == "function" then
    local marker = io.open("/System/Library/CoreServices/SystemVersion.plist", "r")
    if marker ~= nil then
      marker:close()
      return "macos"
    end
  end
  return "linux"
end

--- The default toggle-panel key for a host: Cmd+Shift+E on macOS and
--- Ctrl+Shift+E on Windows/Linux — VS Code's Focus on Explorer view chord,
--- so the sidebar lands under the muscle memory of VS Code users. Exposed
--- so tests and setup options can use the same mapping;
--- `setup({ panel_key = false })` disables it, and any non-empty string
--- overrides it (for example on a remote host with a different OS).
function M.default_panel_key(platform)
  if platform == "macos" then return "cmd+shift+e" end
  return "ctrl+shift+e"
end

-- The sidebar quick menu (`explorer_panel_menu`) has no platform default:
-- Cmd+Shift+P / Ctrl+Shift+P is Rex's command palette, and a plugin must not
-- claim a system shortcut. `setup({ panel_menu_key = "<key>" })` opts in.

-- The CLI's options for every run: the configured binary, when one is set.
-- A context ("load") is passed through to cli.run so load-time calls skip
-- rex.exec.session (there is no session at config load on newer Rex).
local function run_opts(opts, context)
  local chosen = {}
  local any = false
  if opts and opts.command ~= nil and opts.command ~= "" then
    chosen.command = opts.command
    any = true
  end
  if context ~= nil then
    chosen.context = context
    any = true
  end
  if any then return chosen end
end

-- The CLI's listing rows, or nil and the typed error. A success that is not
-- an array is an error too -- the picker can't be fed anything else.
local function project_rows(opts)
  local rows, err = cli.run({ "list", "--format", "json" }, run_opts(opts))
  if rows == nil then return nil, err end
  if type(rows) ~= "table" then
    return nil, { kind = "decode", detail = "the rex-explorer CLI did not return a list of projects" }
  end
  return rows
end

-- Switches what the app shows to the session (and tab, when known).
-- rex.client.queue is the verified way (spec §3.2); only the client that ran
-- the action can do it, so a script -- which has no client_id -- is skipped
-- and the ids go back in the result instead.
local function foreground(ctx, session_id, window_id)
  if type(rex) ~= "table" or type(rex.client) ~= "table"
    or type(rex.client.queue) ~= "function" then
    return false, "rex.client.queue is not available"
  end
  if ctx.client_id == nil then
    return false, "no Rex app ran this action, so nothing was brought to the front"
  end
  local args = { session_id = session_id }
  if window_id ~= nil then args.window_id = window_id end
  local ok, err = pcall(rex.client.queue, "session.select", args)
  if not ok then return false, tostring(err) end
  return true
end

-- Records the session snapshot through `open --rex` (Task 0.3 bookkeeping).
-- The label written is the project's name: a snapshot, never a liveness
-- claim, which is why the open path asks session.list each time (spec §6.1).
-- A failure here is reported, not fatal -- the session is already open.
-- Returns the decoded record, or nil and a note for the result.
local function record_open(row, opts)
  if row.id == nil or row.id == "" then
    return nil, "the project has no id, so the session was not recorded"
  end
  local decoded, err = cli.run(
    { "open", tostring(row.id), "--rex", "--format", "json" }, run_opts(opts))
  if decoded == nil then
    return nil, "the session was not recorded: " .. cli.render(err)
  end
  return decoded
end

-- The row with this id, or nil.
--
-- Rex documents a prompt's answer as `text`, `ids`, or `cancelled`, so a
-- picker may hand back a single id or a list of them depending on the
-- prompt's mode. Taking the first id keeps a multi-select prompt from
-- silently becoming "no row found": every picker here is single-choice, and
-- the first id is the one a person meant when they picked one row.
local function first_id(answer)
  if type(answer) == "table" and answer.ids ~= nil then
    return (answer.ids or {})[1]
  end
  return answer
end

local function row_with_id(rows, id)
  id = first_id(id)
  if id == nil then return nil end
  for _, row in ipairs(rows) do
    if row.id == id then return row end
  end
end

-- The row with this id or name, or nil.
local function row_for(rows, id)
  for _, row in ipairs(rows) do
    if row.id == id or row.name == id then return row end
  end
end

-- A path the picker let through: registers it and returns the new row (or
-- nil, err). The full name/path input chain is Task 1.3's explorer_new; this
-- is just enough for a typed path.
local function register_path(path, opts)
  local row, err = cli.run({ "add", path, "--format", "json" }, run_opts(opts))
  if row == nil then return nil, err end
  if type(row) ~= "table" or row.id == nil or row.id == "" then
    return nil, { kind = "decode", detail = "the rex-explorer CLI did not return the added project" }
  end
  return row
end

-- Asks whether to open a project just registered. Returns true to open it,
-- false to leave it, or nil when the picker was cancelled.
local function ask_open(row)
  local name = tostring(row.name or row.root_path or "the project")
  local answer, why = rex.ui.pick({
    title = "Registered " .. name,
    placeholder = "Open it now?",
    items = {
      { id = M.OPEN_NOW, title = "Open " .. name, icon = "terminal" },
      { id = M.NOT_NOW, title = "Not now", icon = "folder" },
    },
  })
  if answer == nil then
    if why == "cancelled" then return nil end
    return nil, "can't ask whether to open it: " .. tostring(why)
  end
  return answer == M.OPEN_NOW
end

-- The configured layout as a built node for a new session, or nil when it
-- cannot be built. A failure is not fatal: the session then opens with the
-- bare shell, which is what it did before configured layouts existed.
-- Precedence matches explorer_layout: setup's `layout` option, else the
-- default (spec §4.4 -- the same description serves both paths).
local function configured_layout(row, opts)
  local chosen = layout.normalize(opts.layout) or layout.default(opts)
  local node = layout.compose(chosen, row, opts)
  if node == nil then return nil end
  return node
end

-- Defined with the other project-target helpers below; declared here so the
-- open actions can resolve an explicit `project_id` without a picker.
local target_project

-- Opens a project row: find or make its session (sessions.open asks the live
-- session.list, so a stored label that is no longer live simply misses), then
-- brings it to the front and records the snapshot. Returns the action result.
--
-- A NEW session opens with the configured layout (spec §4.4: explorer_layout
-- and session creation use the same description). An existing session is
-- never rearranged -- that is explorer_layout's job, on purpose.
local function open_row(ctx, row, opts, extra)
  local opened, err = sessions.open(row.name, row.root_path, function()
    return configured_layout(row, opts)
  end)
  if opened == nil then return cli.fail(err) end
  local shown, show_note = foreground(ctx, opened.session_id, opened.window_id)
  local recorded, record_note = record_open(row, opts)
  local result = {
    ok = true,
    project_id = row.id,
    path = row.root_path,
    name = row.name,
    session_id = opened.session_id,
    window_id = opened.window_id,
    created = opened.created,
    foregrounded = shown,
    recorded = recorded ~= nil,
    notes = items.join("; ", show_note, record_note),
  }
  for k, v in pairs(extra or {}) do result[k] = v end
  return result
end

-- A picked id from an `{ids = {...}}` answer: the first one, resolved to its
-- row. Shared by the pick paths so a multi-select prompt behaves like the
-- single-select one it was meant to be.
local function pick_project_by_id(rows, answer)
  local wanted = first_id(answer)
  if wanted == nil then return nil end
  local row = row_with_id(rows, wanted)
  if row == nil then
    return nil, nil, cli.fail("no project has the id " .. tostring(wanted))
  end
  return row
end

-- Asks for a project and returns its row, plus whether it was just
-- registered from a typed path. On failure it shows the error and returns
-- nil, nil and the failure result; nil alone means the picker was cancelled.
local function pick_project(ctx, opts)
  local rows, err = project_rows(opts)
  if rows == nil then
    return nil, nil, cli.fail(err)
  end

  local answer, why = rex.ui.pick({
    title = "Projects",
    placeholder = "Filter, or type a path",
    allow_other = true,
    items = items.ordered_project_items(rows),
  })
  if answer == nil then
    if why ~= "cancelled" then
      return nil, nil, cli.fail("can't ask for a project: " .. tostring(why))
    end
    return nil
  end

  if type(answer) == "table" then
    -- Two table shapes reach here: `{text = "typed path"}` from the
    -- allow_other input, and `{ids = {...}}` from a multi-select prompt.
    if answer.ids ~= nil then
      return pick_project_by_id(rows, answer)
    end
    local path = answer.text
    if path == nil or path == "" then return nil end
    local row, added_err = register_path(path, opts)
    if row == nil then
      return nil, nil, cli.fail(added_err)
    end
    return row, true
  end

  local row = row_with_id(rows, answer)
  if row == nil then
    return nil, nil, cli.fail("no project has the id " .. tostring(answer))
  end
  return row
end

--- `explorer_open` (spec §4.2): pick a project -- or type a path to register
--- one -- then find or make its session, bring it to the front (when a Rex
--- app ran the action), and record the session snapshot.
--- Returns { ok, project_id, path, name, session_id, window_id, created,
--- foregrounded, recorded, notes } or nil when cancelled. Never raises.
function M.open_projects(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not ui_available() then
    return { ok = false, error = "Rex's picker is not available; rex-explorer Lua adapter is degraded" }
  end

  local row, registered, failure = target_project(ctx, args, opts)
  if row == nil then return failure end

  if registered then
    local open_now, ask_err = ask_open(row)
    if ask_err ~= nil then return cli.fail(ask_err) end
    if open_now == nil then return nil end
    if not open_now then
      return {
        ok = true,
        registered = true,
        opened = false,
        project_id = row.id,
        path = row.root_path,
        name = row.name,
      }
    end
    local result = open_row(ctx, row, opts, { registered = true })
    return result
  end

  return open_row(ctx, row, opts)
end

--- `explorer_open_repo` (spec §4.1): pick a project (or register a typed
--- path), ask the CLI for its repositories, and open the picked one in a tab
--- of the project's session -- reusing a tab with that label when the live
--- session view already has one. Needs no Rex window of its own.
--- Returns { ok, project_id, repo_id, name, path, session_id, window_id,
--- reused, created_session, foregrounded, notes } or nil when cancelled.
function M.open_repo(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not ui_available() then
    return { ok = false, error = "Rex's picker is not available; rex-explorer Lua adapter is degraded" }
  end

  local row, registered, failure = target_project(ctx, args, opts)
  if row == nil then return failure end

  local repos, err = cli.run({ "repo", "list", tostring(row.id), "--format", "json" }, run_opts(opts))
  if repos == nil then return cli.fail(err) end
  if type(repos) ~= "table" then
    return cli.fail("the rex-explorer CLI did not return a list of repositories")
  end
  if #repos == 0 then
    return cli.fail("no repositories are registered for " .. tostring(row.name))
  end

  -- A directed open (the panel's repository row) names the repository by id
  -- or by its directory name; otherwise the picker asks. Matching by the
  -- basename keeps the panel free of registry ids while still allowing the
  -- stable id for scripts and key bindings.
  local wanted = args.repo
  if wanted == nil or wanted == "" then wanted = args.repo_id end
  local repo
  if wanted ~= nil and wanted ~= "" then
    wanted = tostring(wanted)
    for _, candidate in ipairs(repos) do
      if candidate.id == wanted or items.basename(candidate.root_path) == wanted then
        repo = candidate
        break
      end
    end
    if repo == nil then
      return cli.fail("no repository " .. wanted .. " in " .. tostring(row.name))
    end
  else
    local answer, why = rex.ui.pick({
      title = tostring(row.name) .. ": repositories",
      placeholder = "Filter",
      items = items.repo_items(repos),
    })
    if answer == nil then
      if why == "cancelled" then return nil end
      return cli.fail("can't ask for a repository: " .. tostring(why))
    end
    repo = row_with_id(repos, answer)
    if repo == nil then
      return cli.fail("no repository has the id " .. tostring(answer))
    end
  end

  -- A new session is made with the default layout, exactly as
  -- explorer_open does, so the repository's tab does not sit in a session
  -- whose first tab is a bare shell with no panel.
  local opened, open_err = sessions.open(row.name, row.root_path, function()
    return configured_layout(row, opts)
  end)
  if opened == nil then return cli.fail(open_err) end

  -- The tab's label: the repository's directory name. It is matched against
  -- the live session view -- never a stored snapshot -- so an existing tab is
  -- reused and a closed one is not imagined.
  local label = items.basename(repo.root_path) or tostring(repo.id)
  local existing, view_err = sessions.find_window(opened.session_id, label)
  if existing == nil and view_err ~= nil then
    return cli.fail("can't list the session's tabs: " .. tostring(view_err))
  end

  local window_id, reused = existing, true
  if window_id == nil then
    local made, made_err = sessions.new_tab(opened.session_id, label, repo.root_path)
    if made == nil then return cli.fail(made_err) end
    window_id, reused = made.window_id, false
  end

  local shown, show_note = foreground(ctx, opened.session_id, window_id)
  return {
    ok = true,
    project_id = row.id,
    repo_id = repo.id,
    name = label,
    path = repo.root_path,
    session_id = opened.session_id,
    window_id = window_id,
    reused = reused,
    created_session = opened.created,
    registered = registered or nil,
    foregrounded = shown,
    notes = items.join("; ", show_note),
  }
end

-- Asks for a line of text. Returns the trimmed text, nil when cancelled, or
-- nil plus the failure result after surfacing the error.
local function ask_text(title, placeholder, value, confirm)
  if not input_available() then
    return nil, nil, cli.fail("Rex's input is not available; rex-explorer Lua adapter is degraded")
  end
  local typed, why = rex.ui.input({
    title = title,
    placeholder = placeholder,
    value = value or "",
    confirm = confirm,
  })
  if typed == nil then
    if why == "cancelled" then return nil end
    return nil, nil, cli.fail("can't ask for " .. title:lower() .. ": " .. tostring(why))
  end
  typed = tostring(typed):gsub("^%s+", ""):gsub("%s+$", "")
  if typed == "" then return nil end
  return typed
end

-- What the focused pane's shell is in, from the terminal's process facts.
-- The prefill is a convenience, so any failure here is nil and a reason --
-- never an action failure. Returns the directory, or nil and why.
local function pane_cwd(ctx)
  if type(rex) ~= "table" or type(rex.block) ~= "table"
    or type(rex.block.call) ~= "function" then
    return nil, "rex.block.call is not available"
  end
  local params = {}
  if ctx.session_id ~= nil then params.session_id = ctx.session_id end
  if ctx.block_id ~= nil then params.block_id = ctx.block_id end
  local ok, p, err = pcall(rex.block.call, "com.superlogical.terminal", "process", params)
  if not ok then return nil, tostring(p) end
  if p == nil then return nil, err or "can't read the focused pane" end
  local dir = (p.foreground and p.foreground.cwd) or (p.child and p.child.cwd)
  if dir == nil or dir == "" then return nil, "the focused pane has no directory" end
  return dir
end

-- Registers a path under an optional name and checks the record came back.
-- Returns the Project record or nil and the error.
local function add_project(path, name, opts)
  local argv = { "add", path }
  if name ~= nil and name ~= "" then
    argv[#argv + 1] = "--name"
    argv[#argv + 1] = name
  end
  argv[#argv + 1] = "--format"
  argv[#argv + 1] = "json"
  local row, err = cli.run(argv, run_opts(opts))
  if row == nil then return nil, err end
  if type(row) ~= "table" or row.id == nil or row.id == "" then
    return nil, { kind = "decode", detail = "the rex-explorer CLI did not return the added project" }
  end
  return row
end

--- `explorer_new` (spec §4.1): ask for a name and a path (prefilled with the
--- focused pane's directory), register it, then offer to open it through the
--- same path `explorer_open` uses. Returns { ok, registered, opened,
--- project_id, path, name, ... } or nil when cancelled. Never raises.
function M.new_project(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not ui_available() then
    return { ok = false, error = "Rex's picker is not available; rex-explorer Lua adapter is degraded" }
  end

  local name, _, failure = ask_text(
    "Project name", "name for the new project", nil, "Register it")
  if name == nil then return failure end

  local cwd = pane_cwd(ctx)
  local path, _, path_failure = ask_text(
    "Project path", "path to register (empty: cancel)", cwd, "Register " .. name)
  if path == nil then return path_failure end

  local row, err = add_project(path, name, opts)
  if row == nil then return cli.fail(err) end

  local open_now, ask_err = ask_open(row)
  if ask_err ~= nil then return cli.fail(ask_err) end
  -- Cancelling the offer still leaves the project registered, so the action
  -- reports what happened rather than pretending nothing did.
  if not open_now then
    cli.confirm("Registered " .. tostring(row.name or path) .. "; not opened")
    return {
      ok = true,
      registered = true,
      opened = false,
      project_id = row.id,
      path = row.root_path,
      name = row.name,
    }
  end

  local result = open_row(ctx, row, opts, { registered = true })
  if result.ok then
    cli.confirm("Registered and opened " .. tostring(result.name or row.name))
  end
  return result
end

--- `explorer_add_repo` (spec §4.1): pick a project, type a repository path
--- (prefilled with the project root), associate it. Returns { ok, project_id,
--- repo_id, path, name } or nil when cancelled. Never raises.
function M.add_repo(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not ui_available() then
    return { ok = false, error = "Rex's picker is not available; rex-explorer Lua adapter is degraded" }
  end

  local row, _, failure = pick_project(ctx, opts)
  if row == nil then return failure end

  local path, _, path_failure = ask_text(
    "Repository path",
    "path for " .. tostring(row.name),
    row.root_path,
    "Add to " .. tostring(row.name))
  if path == nil then return path_failure end

  local repo, err = cli.run(
    { "repo", "add", tostring(row.id), path, "--format", "json" }, run_opts(opts))
  if repo == nil then return cli.fail(err) end
  if type(repo) ~= "table" or repo.id == nil or repo.id == "" then
    return cli.fail({ kind = "decode", detail = "the rex-explorer CLI did not return the added repository" })
  end

  local name = items.basename(repo.root_path) or tostring(repo.id)
  cli.confirm("Added repository " .. name .. " to " .. tostring(row.name))
  return {
    ok = true,
    project_id = row.id,
    repo_id = repo.id,
    name = name,
    path = repo.root_path,
  }
end

--- `explorer_remove` (spec §4.1): pick a project, confirm on a picker whose
--- single row says the files are untouched, then drop the registration.
--- Returns { ok, project_id, name } or nil when cancelled. Never raises.
function M.remove_project(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not ui_available() then
    return { ok = false, error = "Rex's picker is not available; rex-explorer Lua adapter is degraded" }
  end

  local row, _, failure = pick_project(ctx, opts)
  if row == nil then return failure end

  local name = tostring(row.name or row.root_path or "the project")
  local statement = "Remove registration for " .. name .. " — files are NOT deleted"
  local answer, why = rex.ui.pick({
    title = "Remove registration for " .. name,
    placeholder = "Filter",
    items = {
      { id = M.REMOVE, title = statement, icon = "folder" },
    },
  })
  if answer == nil then
    if why == "cancelled" then return nil end
    return cli.fail("can't confirm the removal: " .. tostring(why))
  end
  if answer ~= M.REMOVE then return nil end

  local removed, err = cli.run(
    { "remove", tostring(row.id), "--format", "json" }, run_opts(opts))
  if removed == nil then return cli.fail(err) end
  if type(removed) ~= "table" or removed.ok ~= true then
    return cli.fail({ kind = "decode", detail = "the rex-explorer CLI did not confirm the removal" })
  end

  cli.confirm("Removed " .. name .. "; files are untouched")
  return { ok = true, project_id = row.id, name = row.name }
end

--- `explorer_rename` (spec §4.1): pick a project, type its new name (the
--- field starts with the current one), rename it. Returns { ok, project_id,
--- name } or nil when cancelled. Never raises.
function M.rename_project(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not ui_available() then
    return { ok = false, error = "Rex's picker is not available; rex-explorer Lua adapter is degraded" }
  end

  local row, _, failure = pick_project(ctx, opts)
  if row == nil then return failure end

  local name, _, name_failure = ask_text(
    "New name",
    "new name for " .. tostring(row.name),
    row.name,
    "Rename")
  if name == nil then return name_failure end

  local renamed, err = cli.run(
    { "rename", tostring(row.id), name, "--format", "json" }, run_opts(opts))
  if renamed == nil then return cli.fail(err) end
  if type(renamed) ~= "table" or renamed.id == nil then
    return cli.fail({ kind = "decode", detail = "the rex-explorer CLI did not return the renamed project" })
  end

  cli.confirm("Renamed " .. tostring(row.name) .. " to " .. tostring(renamed.name))
  return { ok = true, project_id = renamed.id, name = renamed.name }
end

--- `explorer_favorite` (spec §4.1): pick a project and toggle its favorite
--- flag. Returns { ok, project_id, name, favorite } with the new state, or
--- nil when cancelled. Never raises.
function M.favorite_project(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not ui_available() then
    return { ok = false, error = "Rex's picker is not available; rex-explorer Lua adapter is degraded" }
  end

  local row, _, failure = pick_project(ctx, opts)
  if row == nil then return failure end

  local updated, err = cli.run(
    { "favorite", tostring(row.id), "--format", "json" }, run_opts(opts))
  if updated == nil then return cli.fail(err) end
  if type(updated) ~= "table" or updated.favorite == nil then
    return cli.fail({ kind = "decode", detail = "the rex-explorer CLI did not return the updated project" })
  end

  local state = updated.favorite and "favorited" or "unfavorited"
  cli.confirm(state .. " " .. tostring(updated.name or row.name))
  return {
    ok = true,
    project_id = updated.id or row.id,
    name = updated.name or row.name,
    favorite = updated.favorite,
  }
end

-- The project the action acts on: the row its `project_id` argument names
-- (by id or by name), or the picker's answer. Returns the row (and whether
-- it was just registered), or nil, nil and the failure result. A cancelled
-- picker is nil alone.
target_project = function(ctx, args, opts)
  local wanted = args.project_id
  if wanted ~= nil and wanted ~= "" then
    local rows, err = project_rows(opts)
    if rows == nil then return nil, nil, cli.fail(err) end
    local row = row_for(rows, wanted) or row_for(rows, tostring(wanted))
    if row == nil then
      return nil, nil, cli.fail("no project has the id or name " .. tostring(wanted))
    end
    return row
  end
  return pick_project(ctx, opts)
end

--- `explorer_status` (spec §4.1/§4.3): split a status pane below the pane the
--- action ran in, running `rex-explorer status --project <id>`. The project
--- comes from the action's `project_id` argument when it has one -- no
--- picker -- and from the picker otherwise. The pane never takes focus.
--- Returns { ok, project_id, name, session_id, block_id, window_id } or nil
--- when cancelled. Never raises.
function M.status_project(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not rex_available() then
    return { ok = false, error = "Rex's session API is not available; rex-explorer Lua adapter is degraded" }
  end
  if ctx.session_id == nil and ctx.block_id == nil then
    return cli.fail("the action has no pane to split: it wasn't run from a Rex window")
  end
  if ctx.session_id == nil then
    -- session.new_split needs the session; a bare block id is no substitute.
    return cli.fail("the action has no session to split in: it wasn't run from a Rex window")
  end

  local row, _, failure = target_project(ctx, args, opts)
  if row == nil then return failure end

  local node, block_err = layout.status_block(row, opts)
  if node == nil then
    return cli.fail("can't build the status pane: " .. tostring(block_err))
  end

  -- The pane goes below the action's own block, so the status sits in the
  -- window the user is looking at. An action has a block_id (verified: Rex
  -- hands ctx.block_id and ctx.session_id); without one, the session's
  -- active window is the fallback, and the server then picks that window's
  -- focused block.
  local window_id = ctx.window_id
  if ctx.block_id == nil and window_id == nil then
    local active, view_err = sessions.active_window(ctx.session_id)
    if active == nil then
      return cli.fail("can't find a pane to split: " .. tostring(view_err))
    end
    window_id = active
  end
  local placed, split_err = sessions.split(ctx.session_id, {
    anchor_id = ctx.block_id,
    window_id = ctx.block_id == nil and window_id or nil,
    layout = node,
    ratio = layout.split_ratio(),
    focus = false,
  })
  if placed == nil then
    return cli.fail("can't open the status pane: " .. tostring(split_err))
  end

  return {
    ok = true,
    project_id = row.id,
    name = row.name,
    session_id = ctx.session_id,
    window_id = ctx.window_id,
    block_id = placed.block_ids and placed.block_ids[1],
    anchor_id = placed.anchor_id,
    focus = false,
  }
end

--- `explorer_file_open`: quick-open a project file in the content-area
--- viewer. Uses the session's stored panel selection (or args.project_id),
--- otherwise opens the project picker; lists the project's relative paths
--- with `rex-explorer files`, narrows via input above the picker's 2,000-item
--- cap, then asks `rex-explorer open-file` to reuse or create the viewer.
--- Returns { ok, project_id, name, path, session_id, viewer_block_id, reused }
--- or nil when cancelled. Never raises.
function M.open_file(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not ui_available() then
    return { ok = false, error = "Rex's picker is not available; rex-explorer Lua adapter is degraded" }
  end
  if type(ctx.session_id) ~= "string" or ctx.session_id == "" then
    return cli.fail("explorer_file_open needs a Rex session; run it from a Rex window")
  end

  local function fetch_listing(argv)
    local out, err = cli.run(argv, run_opts(opts))
    if out == nil then return nil, cli.fail(err) end
    if type(out) ~= "table" or type(out.files) ~= "table" then
      return nil, cli.fail({
        kind = "decode",
        detail = "the rex-explorer CLI did not return a file listing",
      })
    end
    return out, nil
  end

  local listing, failure
  local project_id, project_name
  if args.project_id ~= nil and args.project_id ~= "" then
    listing, failure = fetch_listing(
      { "files", "--project", tostring(args.project_id), "--format", "json" })
    if listing == nil then return failure end
    if listing.project_id == nil then
      return cli.fail("no project has the id or name " .. tostring(args.project_id))
    end
    project_id, project_name = listing.project_id, listing.project_name
  else
    listing, failure = fetch_listing(
      { "files", "--session", tostring(ctx.session_id), "--format", "json" })
    if listing == nil then return failure end
    if listing.project_id == nil then
      local row, _, pick_failure = target_project(ctx, {}, opts)
      if row == nil then return pick_failure end
      project_id, project_name = row.id, row.name
      listing, failure = fetch_listing(
        { "files", "--project", tostring(project_id), "--format", "json" })
      if listing == nil then return failure end
      if listing.project_id == nil then
        return cli.fail("no project has the id or name " .. tostring(project_id))
      end
      project_id, project_name = listing.project_id, listing.project_name
    else
      project_id, project_name = listing.project_id, listing.project_name
    end
  end

  local query = nil
  while listing.truncated == true do
    if not input_available() then
      return cli.fail("Rex's input is not available; rex-explorer Lua adapter is degraded")
    end
    local typed, why = rex.ui.input({
      title = tostring(project_name) .. ": narrow files",
      placeholder = "Type part of a path",
      value = query or "",
      confirm = "Filter",
    })
    if typed == nil then
      if why == "cancelled" then return nil end
      return cli.fail("can't ask for a file filter: " .. tostring(why))
    end
    query = tostring(typed):match("^%s*(.-)%s*$")
    if query == "" then
      return cli.fail("more than 2000 files match; type part of a path to narrow the list")
    end
    listing, failure = fetch_listing({
      "files", "--project", tostring(project_id),
      "--query", query, "--format", "json",
    })
    if listing == nil then return failure end
  end

  local files = listing.files
  if #files == 0 then
    if query ~= nil then
      return cli.fail('no files match "' .. query .. '"')
    end
    return cli.fail("no files found in " .. tostring(project_name))
  end

  local items = {}
  for i, rel in ipairs(files) do
    items[i] = { id = rel, title = rel, icon = "document" }
  end
  local answer, why = rex.ui.pick({
    title = tostring(project_name) .. ": files",
    placeholder = "Filter files",
    items = items,
  })
  if answer == nil then
    if why == "cancelled" then return nil end
    return cli.fail("can't ask for a file: " .. tostring(why))
  end
  local rel = first_id(answer)
  local known = false
  for _, candidate in ipairs(files) do
    if candidate == rel then known = true; break end
  end
  if not known then
    return cli.fail("no file has the path " .. tostring(rel))
  end

  local argv = {
    "open-file",
    "--project", tostring(project_id),
    "--path", rel,
    "--session", tostring(ctx.session_id),
    "--side", panel.side(opts),
    "--format", "json",
  }
  if type(ctx.block_id) == "string" and ctx.block_id ~= "" then
    argv[#argv + 1] = "--anchor"
    argv[#argv + 1] = ctx.block_id
  end
  local opened, open_err = cli.run(argv, run_opts(opts))
  if opened == nil then return cli.fail(open_err) end
  if type(opened) ~= "table" or opened.ok ~= true
    or type(opened.viewer_block_id) ~= "string" or opened.viewer_block_id == "" then
    return cli.fail({
      kind = "decode",
      detail = "the rex-explorer CLI did not return a viewer block",
    })
  end
  return {
    ok = true,
    project_id = opened.project_id or project_id,
    name = project_name,
    path = rel,
    session_id = ctx.session_id,
    viewer_block_id = opened.viewer_block_id,
    reused = opened.reused == true,
  }
end

--- `explorer_git_open`: open or reuse the floating Git workspace layer for
--- the focused terminal's repository. `args.view` optionally chooses the
--- initial view (for example changes/graph/reflog/commit/file-diff) and optional
--- `args.sha`, `args.file`, `args.side` pass its view arguments to the CLI,
--- which validates them. Returns { ok, layer_id, block_id, created, repo,
--- session_id, view } or { ok = false, error }. Never raises.
function M.open_git(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if type(ctx.session_id) ~= "string" or ctx.session_id == "" then
    return cli.fail("explorer_git_open needs a Rex session; run it from a Rex window")
  end
  local repo, why = pane_cwd(ctx)
  if repo == nil then
    return cli.fail("can't find the focused terminal's directory: " .. tostring(why))
  end
  local view = "changes"
  if args.view ~= nil and args.view ~= "" then view = tostring(args.view) end
  local argv = {
    "git-workspace-open",
    "--session", tostring(ctx.session_id),
    "--repo", repo,
    "--view", view,
  }
  local function optional_arg(flag, value)
    if value ~= nil and tostring(value) ~= "" then
      argv[#argv + 1] = flag
      argv[#argv + 1] = tostring(value)
    end
  end
  optional_arg("--sha", args.sha)
  optional_arg("--file", args.file)
  optional_arg("--side", args.side)
  argv[#argv + 1] = "--format"
  argv[#argv + 1] = "json"
  local opened, err = cli.run(argv, run_opts(opts))
  if opened == nil then return cli.fail(err) end
  if type(opened) ~= "table" or type(opened.layer_id) ~= "string"
    or type(opened.block_id) ~= "string" then
    return cli.fail({
      kind = "decode",
      detail = "the rex-explorer CLI did not return a git workspace layer",
    })
  end
  cli.confirm("Git workspace " .. (opened.created and "opened" or "shown"))
  return {
    ok = true,
    layer_id = opened.layer_id,
    block_id = opened.block_id,
    created = opened.created == true,
    repo = repo,
    session_id = ctx.session_id,
    view = view,
  }
end

--- `explorer_git_session_changes`: open the Git workspace on the focused
--- pane's agent session changes. Uses the focused pane's block id so the
--- workspace can resolve the pane's base commit and worktree from storage.
function M.open_git_session_changes(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if type(ctx.session_id) ~= "string" or ctx.session_id == "" then
    return cli.fail("explorer_git_session_changes needs a Rex session; run it from a Rex window")
  end
  local block = ctx.block_id
  if type(block) ~= "string" or block == "" then
    return cli.fail("explorer_git_session_changes needs the focused pane block")
  end
  local repo, why = pane_cwd(ctx)
  if repo == nil then
    return cli.fail("can't find the focused terminal's directory: " .. tostring(why))
  end
  local argv = {
    "git-workspace-open",
    "--session", tostring(ctx.session_id),
    "--repo", repo,
    "--view", "session-changes",
    "--block", block,
    "--format", "json",
  }
  local opened, err = cli.run(argv, run_opts(opts))
  if opened == nil then return cli.fail(err) end
  if type(opened) ~= "table" or type(opened.layer_id) ~= "string"
    or type(opened.block_id) ~= "string" then
    return cli.fail({
      kind = "decode",
      detail = "the rex-explorer CLI did not return a git workspace layer",
    })
  end
  cli.confirm("Git workspace " .. (opened.created and "opened" or "shown"))
  return {
    ok = true,
    layer_id = opened.layer_id,
    block_id = opened.block_id,
    created = opened.created == true,
    repo = repo,
    session_id = ctx.session_id,
    view = "session-changes",
    agent_block = block,
  }
end

--- `explorer_git_confirm`: UI-only confirmation dialog for the Git
--- workspace (design §11.1). Argument/availability errors return
--- `{ confirmed = false, why = ... }`. Errors raised by `rex.ui.pick`
--- itself escape as Lua errors (not wrapped in pcall: that breaks Rex's
--- yield across the picker); rex.action has no error hook, so the Rust
--- caller's `rex do` call fails and treats the dialog as "no".
function M.git_confirm(ctx, args)
  local ok, spec = pcall(function()
    args = args or {}
    local confirm = {
      id = "confirm",
      title = tostring(args.confirm or "Confirm"),
      icon = "terminal",
    }
    local cancel = { id = "cancel", title = "Cancel", icon = "folder" }
    -- Destructive dialogs put Cancel first so Enter never confirms a
    -- discard by accident.
    local items = args.danger == true and { cancel, confirm } or { confirm, cancel }
    return {
      title = tostring(args.title or "Git: Confirm"),
      placeholder = tostring(args.detail or ""),
      items = items,
    }
  end)
  if not ok then
    return { confirmed = false, why = tostring(spec) }
  end
  if type(rex) ~= "table" or type(rex.ui) ~= "table"
    or type(rex.ui.pick) ~= "function" then
    return { confirmed = false, why = "rex.ui.pick is not available" }
  end
  local answer, why = rex.ui.pick(spec)
  return { confirmed = answer == "confirm", why = why }
end

--- `explorer_git_input`: UI-only text input dialog for the Git workspace
--- (design §11.1). Argument/availability errors return
--- `{ text = nil, why = ... }`. Errors raised by `rex.ui.input` itself
--- escape as Lua errors (no pcall: it breaks yields); rex.action has no
--- error hook, so the Rust caller's `rex do` call fails and treats the
--- dialog as "no".
function M.git_input(ctx, args)
  local ok, spec = pcall(function()
    args = args or {}
    return {
      title = tostring(args.title or "Git: Input"),
      placeholder = tostring(args.placeholder or ""),
      value = tostring(args.value or ""),
    }
  end)
  if not ok then
    return { text = nil, why = tostring(spec) }
  end
  if type(rex) ~= "table" or type(rex.ui) ~= "table"
    or type(rex.ui.input) ~= "function" then
    return { text = nil, why = "rex.ui.input is not available" }
  end
  local text, why = rex.ui.input(spec)
  return { text = text, why = why }
end

--- `explorer_pick`: generic UI-only picker dialog for the sidebar. The
--- `items` argument is either a table or a JSON list of
--- `{ id, title, subtitle?, icon?, destructive? }` entries. Returns `{ id, why }`;
--- argument/availability errors return `{ id = nil, why = ... }`. Errors
--- raised by `rex.ui.pick` itself escape (pcall breaks the yield), matching
--- the other UI-only actions. Never runs the CLI or git.
function M.pick(ctx, args)
  local ok, spec = pcall(function()
    args = args or {}
    local raw = args.items
    if type(raw) ~= "table" then
      if type(rex) ~= "table" or type(rex.json) ~= "table"
        or type(rex.json.decode) ~= "function" then
        error("rex.json.decode is not available")
      end
      raw = rex.json.decode(tostring(raw or "[]"))
    end
    if type(raw) ~= "table" then error("invalid picker items") end
    local items = {}
    for _, item in ipairs(raw) do
      if type(item) == "table" and item.id ~= nil then
        local entry = {
          id = tostring(item.id),
          title = tostring(item.title or item.id),
        }
        if item.subtitle ~= nil then entry.subtitle = tostring(item.subtitle) end
        if item.icon ~= nil then entry.icon = tostring(item.icon) end
        if item.destructive == true then entry.destructive = true end
        items[#items + 1] = entry
      end
    end
    if #items == 0 then error("no choices to pick") end
    return {
      title = tostring(args.title or "Pick"),
      placeholder = tostring(args.placeholder or ""),
      items = items,
    }
  end)
  if not ok then return { id = nil, why = tostring(spec) } end
  if type(rex) ~= "table" or type(rex.ui) ~= "table"
    or type(rex.ui.pick) ~= "function" then
    return { id = nil, why = "rex.ui.pick is not available" }
  end
  local answer, why = rex.ui.pick(spec)
  return { id = answer, why = why }
end

--- `explorer_git_pick`: UI-only picker dialog for the Git workspace (merge
--- mainline parent selection). Argument/availability errors return
--- `{ id = nil, why = ... }`. `options` is a JSON-encoded list of
--- `{ id, title }` entries. Errors raised by `rex.ui.pick` itself escape.
function M.git_pick(ctx, args)
  local ok, spec = pcall(function()
    args = args or {}
    if type(rex) ~= "table" or type(rex.json) ~= "table"
      or type(rex.json.decode) ~= "function" then
      error("rex.json.decode is not available")
    end
    local decoded = rex.json.decode(tostring(args.options or "[]"))
    if type(decoded) ~= "table" then error("invalid picker options") end
    local items = {}
    for _, item in ipairs(decoded) do
      if type(item) == "table" and item.id ~= nil then
        local entry = {
          id = tostring(item.id),
          title = tostring(item.title or item.id),
          icon = "terminal",
        }
        if item.subtitle ~= nil then entry.subtitle = tostring(item.subtitle) end
        items[#items + 1] = entry
      end
    end
    if #items == 0 then error("no choices to pick") end
    return {
      title = tostring(args.title or "Git: Pick"),
      placeholder = tostring(args.detail or ""),
      items = items,
    }
  end)
  if not ok then return { id = nil, why = tostring(spec) } end
  if type(rex) ~= "table" or type(rex.ui) ~= "table"
    or type(rex.ui.pick) ~= "function" then
    return { id = nil, why = "rex.ui.pick is not available" }
  end
  local answer, why = rex.ui.pick(spec)
  return { id = answer, why = why }
end

--- `explorer_layout` (spec §4.1/§4.4): pick a project, find or make its
--- session, and open the configured layout (shell left, status right) in a
--- new window of it -- existing windows are left exactly as they are.
--- The layout is `opts.layout` when set (setup's own option), else the
--- default (0.6 horizontal, shell + `status --refresh 5`).
--- Returns { ok, project_id, name, session_id, window_id, block_ids,
--- created_session, ratio } or nil when cancelled. Never raises.
function M.layout_project(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not rex_available() then
    return { ok = false, error = "Rex's session API is not available; rex-explorer Lua adapter is degraded" }
  end

  local row, registered, failure = target_project(ctx, args, opts)
  if row == nil then return failure end

  -- Precedence (plan Task 1.4): setup's `layout` option wins; the default is
  -- used when it is absent or unreadable. The Rust config has no [layout]
  -- section yet, so there is nothing else to consult -- see the report.
  local chosen = layout.normalize(opts.layout) or layout.default(opts)
  local node, compose_err = layout.compose(chosen, row, opts)
  if node == nil then
    return cli.fail("can't build the layout: " .. tostring(compose_err))
  end

  -- A new session opens straight into the layout: passing compose means the
  -- session's *first* window is the shell + panel split, not a bare shell
  -- with the layout bolted on as a second tab. That second tab was what made
  -- a reopened project show two tabs, one of them without a panel.
  local opened, open_err = sessions.open(row.name, row.root_path, function()
    return node
  end)
  if opened == nil then
    return cli.fail("can't open the project's session: " .. tostring(open_err))
  end

  local made
  if not opened.created then
    -- An existing session is never rearranged (V3 §4.4): the layout goes in
    -- a new tab, and its old windows stay exactly as they were.
    local window_err
    made, window_err = sessions.new_window(
      opened.session_id, node, layout.status_label(row), false)
    if made == nil then
      return cli.fail("can't open the layout's window: " .. tostring(window_err))
    end
  else
    -- The create already built the layout's window; `sessions.open` hands
    -- back its id and blocks, so no second tab is added.
    made = { window_id = opened.window_id, block_ids = opened.block_ids or {} }
  end

  local shown, show_note = foreground(ctx, opened.session_id, made.window_id)
  cli.confirm("Applied the layout to " .. tostring(row.name))
  return {
    ok = true,
    project_id = row.id,
    name = row.name,
    path = row.root_path,
    session_id = opened.session_id,
    window_id = made.window_id,
    block_ids = made.block_ids,
    created_session = opened.created,
    registered = registered or nil,
    ratio = chosen.ratio,
    focus = false,
    foregrounded = shown,
    notes = items.join("; ", show_note),
  }
end

--- `explorer_discover` (spec §4.1): scan the configured roots, pick one of
--- the candidates the registry does not already have, register it, and offer
--- to open it through the same path `explorer_open` uses. Already-registered
--- candidates are filtered out. Returns { ok, registered, opened, ... } or
--- nil when cancelled. Never raises.
function M.discover_projects(ctx, args, opts)
  if not rex_available() then
    return { ok = false, error = "Rex is not available; rex-explorer is degraded" }
  end
  local candidates, err = cli.run({ "discover", "--format", "json" }, run_opts(opts))
  if candidates == nil then
    return { ok = false, error = tostring((err and err.detail) or err) }
  end
  if type(candidates) ~= "table" then
    return { ok = false, error = "the rex-explorer CLI did not return discovery candidates" }
  end

  local fresh = {}
  for _, candidate in ipairs(candidates) do
    if not candidate.already_registered then fresh[#fresh + 1] = candidate end
  end
  if #fresh == 0 then
    return { ok = true, registered = false, note = "no new candidates in the configured roots" }
  end

  local picker_items = {}
  for _, candidate in ipairs(fresh) do
    picker_items[#picker_items + 1] = {
      id = candidate.path,
      title = candidate.name,
      subtitle = candidate.is_git and "git" or nil,
      icon = candidate.is_git and "folder" or "folder",
      detail = candidate.path,
    }
  end

  local answer, why = rex.ui.pick({
    title = "Discover",
    placeholder = "Filter candidates",
    items = picker_items,
  })
  if answer == nil then
    if why ~= "cancelled" then
      return { ok = false, error = "can't ask for a candidate: " .. tostring(why) }
    end
    return nil
  end

  local chosen
  for _, candidate in ipairs(fresh) do
    if candidate.path == answer then chosen = candidate break end
  end
  if chosen == nil then
    return { ok = false, error = "no candidate has the path " .. tostring(answer) }
  end

  local row, add_err = add_project(chosen.path, chosen.name, opts)
  if row == nil then
    return cli.fail(add_err)
  end
  return open_row(ctx, row, opts, { registered = true })
end

--- `explorer_refresh` (spec §4.1): re-check every registered project's
--- availability and confirm the count. Returns { ok, unavailable } or an
--- error table. Never raises.
function M.refresh_projects(ctx, args, opts)
  if not rex_available() then
    return { ok = false, error = "Rex is not available; rex-explorer is degraded" }
  end
  local result, err = cli.run({ "refresh", "--format", "json" }, run_opts(opts))
  if result == nil then
    return { ok = false, error = tostring((err and err.detail) or err) }
  end
  if type(result) ~= "table" then
    return { ok = false, error = "the rex-explorer CLI did not return a refresh result" }
  end
  local unavailable = result.unavailable or 0
  cli.confirm("Refreshed; " .. tostring(unavailable) .. " unavailable")
  return { ok = true, unavailable = unavailable }
end

--- Toggles the workspace sidebar panel beside the active window's
--- focused pane, without taking focus. Find-or-create across the whole
--- session (detached blocks included), so it never duplicates and relocates
--- rather than recreates. See panel.lua for the verified lifecycle.
function M.toggle_panel(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not rex_available() then
    return { ok = false, error = "Rex's session API is not available; rex-explorer Lua adapter is degraded" }
  end
  local result, err = panel.toggle(opts, ctx.session_id)
  if result == nil then
    return cli.fail("can't toggle the projects panel: " .. tostring(err))
  end
  return { ok = true, state = result.state, block_id = result.block_id }
end

--- `explorer_session_switch` (spec §7.1: sessions are the unit of work, so
--- switching between them belongs in the palette beside everything else):
--- lists every live session, picks one, and brings it to the front through
--- the same `rex.client.queue("session.select")` path `explorer_open` uses.
--- The list comes from `session.list` -- the same verified server method
--- sessions.lua already asks; nothing new is depended on.
--- `args.session_id` skips the picker, so a key binding can jump straight to
--- one session (and scripts, which have no picker, can still switch).
--- Returns { ok = true, session_id, label } or nil when cancelled. Never raises.
function M.switch_session(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not ui_available() then
    return { ok = false, error = "Rex's picker is not available; rex-explorer Lua adapter is degraded" }
  end

  local listed, lerr = sessions.list()
  if listed == nil then
    return cli.fail("can't list Rex sessions: " .. tostring(lerr))
  end

  local wanted = args.session_id
  if type(wanted) == "string" then wanted = wanted:match("^%s*(.-)%s*$") end
  if wanted ~= nil and wanted ~= "" then
    -- Directed switch: the id must name a live session, so a stale binding
    -- is an error rather than a silent no-op.
    local label = nil
    for _, s in ipairs(listed) do
      if s.session_id == wanted then label = s.label end
    end
    if label == nil then
      return cli.fail("no live Rex session has the id " .. tostring(wanted))
    end
    local shown, note = foreground(ctx, tostring(wanted))
    if not shown then
      return cli.fail("can't switch sessions: " .. tostring(note))
    end
    return { ok = true, session_id = tostring(wanted), label = label }
  end

  -- The current session is first so a person who opens the picker by
  -- accident sees what they are already in, and so the ordering is stable
  -- for the same server state.
  local current = ctx.session_id
  local rows, seen = {}, {}
  local function add(s)
    if s == nil or type(s.session_id) ~= "string" or s.session_id == "" then return end
    if seen[s.session_id] then return end
    seen[s.session_id] = true
    rows[#rows + 1] = {
      id = s.session_id,
      title = (type(s.label) == "string" and s.label ~= "") and s.label or s.session_id,
      subtitle = s.session_id == current and "current" or nil,
      icon = "terminal",
    }
  end
  if current ~= nil then
    for _, s in ipairs(listed) do
      if s.session_id == current then add(s) end
    end
  end
  for _, s in ipairs(listed) do add(s) end
  if #rows == 0 then
    return cli.fail("no Rex sessions are open; open a project first")
  end

  local answer, why = rex.ui.pick({
    title = "Rex sessions",
    placeholder = "Filter",
    items = rows,
  })
  if answer == nil then
    if why == "cancelled" then return nil end
    return cli.fail("can't ask for a session: " .. tostring(why))
  end
  local picked = first_id(answer)
  if picked == nil then return cli.fail("the picker returned no session") end

  local label = nil
  for _, row in ipairs(rows) do
    if row.id == picked then label = row.title end
  end
  if label == nil then
    return cli.fail("no session has the id " .. tostring(picked))
  end

  local shown, note = foreground(ctx, tostring(picked))
  if not shown then
    return cli.fail("can't switch sessions: " .. tostring(note))
  end
  return { ok = true, session_id = tostring(picked), label = label }
end

--- `explorer_session_new` (spec §7.1): creates a session and shows it. The
--- name comes from `rex.ui.input` -- Rex's own input, as everywhere else.
--- The session is created through `session.create` with no initial windows:
--- Rex gives a session its first shell itself, which is the same shape a
--- session made from the app has.
--- Returns { ok = true, session_id, label } or nil when cancelled. Never raises.
function M.new_session(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not ui_available() or not input_available() then
    return { ok = false, error = "Rex's picker is not available; rex-explorer Lua adapter is degraded" }
  end

  local typed, why = rex.ui.input({
    title = "New session label",
    placeholder = "e.g. scratch",
  })
  if typed == nil then
    if why == "cancelled" then return nil end
    return cli.fail("can't ask for a session label: " .. tostring(why))
  end
  local name = type(typed) == "table" and typed.text or typed
  if type(name) ~= "string" or name:match("^%s*$") then
    return cli.fail("a session needs a label")
  end
  local label = sessions.label(name)
  if label == nil then
    return cli.fail("a session needs a label with at least one letter or digit")
  end

  -- `session.create` is reached through rex.call, not rex.session: it is a
  -- plain server method (sessions.lua already creates through it), so this
  -- needs no new Rex dependency. The new session gets the same shell + panel
  -- layout `explorer_layout` composes, so a session made anywhere looks like
  -- one opened from a project (and has a panel the toggle can find).
  --
  -- The layout is built before the session exists, so its panel cannot be
  -- told the session id; the panel resolves it from REX_BLOCK.
  local create = { label = label }
  local node = layout.compose(layout.default(opts), { name = label }, opts)
  if node ~= nil then create.initial_windows = { { layout = node } } end
  local ok, made, merr = pcall(rex.call, "session.create", create)
  if not ok then return cli.fail("can't create the session: " .. tostring(made)) end
  if type(made) ~= "table" or type(made.session_id) ~= "string" then
    return cli.fail("can't create the session: " .. tostring(merr or "no session id came back"))
  end

  local shown, note = foreground(ctx, made.session_id)
  return {
    ok = true,
    session_id = made.session_id,
    label = label,
    foregrounded = shown,
    notes = shown and nil or note,
  }
end

--- `explorer_panel_menu`: the sidebar's quick menu. Picks an action in
--- Rex's own picker: toggle visibility, or move the sidebar to the left or
--- right. Moving stores the side for this session (live panels follow on
--- the next tick) and moves the panel block immediately. Returns the picked
--- action's result, nil on cancel, or a failure table. Never raises.
function M.panel_menu(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not ui_available() then
    return { ok = false, error = "Rex's picker is not available; rex-explorer Lua adapter is degraded" }
  end
  if not rex_available() then
    return { ok = false, error = "Rex's session API is not available; rex-explorer Lua adapter is degraded" }
  end
  local current = panel.side(opts)
  local answer, why = rex.ui.pick({
    title = "Sidebar",
    placeholder = "Choose an action",
    items = {
      { id = "toggle", title = "Toggle sidebar", subtitle = "Hide or show the sidebar" },
      { id = "left", title = "Move sidebar left",
        subtitle = current == "left" and "current" or nil },
      { id = "right", title = "Move sidebar right",
        subtitle = current == "right" and "current" or nil },
    },
  })
  if answer == nil then
    if why == "cancelled" then return nil end
    return cli.fail("can't ask for a sidebar action: " .. tostring(why))
  end
  local choice = first_id(answer)
  if choice == "toggle" then
    return M.toggle_panel(ctx, args, opts)
  end
  if choice == "left" or choice == "right" then
    local result, err = panel.set_side(choice, opts, ctx.session_id)
    if result == nil then
      return cli.fail("can't move the sidebar: " .. tostring(err))
    end
    -- Keep the shared setup table in sync for later toggle/layout calls in
    -- this Rex config generation.
    opts.panel_side = choice
    return { ok = true, side = choice, state = result.state, block_id = result.block_id }
  end
  return cli.fail("unknown sidebar action: " .. tostring(choice))
end

--- `explorer_panel_select` (the panel's "Select Project", the one panel
--- capability the right-sidebar spec asks for beyond the toggle):
--- picks a project and stores it as the panel's selection for this session.
--- A live panel re-reads the selection on its next refresh tick, so the
--- change lands without restarting the pane (no lost scrollback). Needs no
--- Rex window and takes no focus.
--- Returns { ok = true, selected = … } or nil when cancelled. Never raises.
function M.select_panel_project(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  if not ui_available() then
    return { ok = false, error = "Rex's picker is not available; rex-explorer Lua adapter is degraded" }
  end

  local rows, err = project_rows(opts)
  if rows == nil then return cli.fail(err) end
  if #rows == 0 then
    return cli.fail("no projects are registered; add one before selecting")
  end

  local answer, why = rex.ui.pick({
    title = "Panel project",
    placeholder = "Filter",
    items = items.ordered_project_items(rows),
  })
  if answer == nil then
    if why == "cancelled" then return nil end
    return cli.fail("can't ask for a project: " .. tostring(why))
  end
  local row = row_with_id(rows, answer)
  if row == nil then return cli.fail("no project has the id " .. tostring(answer)) end
  if ctx.session_id == nil then
    return cli.fail("no Rex session to store the panel's selection in")
  end

  local stored, store_err = panel.select(opts, ctx.session_id, tostring(row.id))
  if stored == nil then
    return cli.fail("can't store the panel's selection: " .. tostring(store_err))
  end
  return { ok = true, selected = row.id, name = row.name }
end

-- Lists the enabled plugins' palette actions through the CLI, recording the
-- failure in M.plugin_actions_error. context is "load" at setup and nil when
-- retried from an action. Returns the list, or nil and the error table.
local function plugin_action_rows(opts, context)
  local listed, err = cli.run(
    { "plugin", "actions", "--format", "json" }, run_opts(opts, context))
  if listed == nil then
    M.plugin_actions_error = cli.render(err)
    return nil, err
  end
  if type(listed) ~= "table" then
    M.plugin_actions_error = "the rex-explorer CLI did not return a list of plugin actions"
    return nil
  end
  return listed
end

--- The palette actions the enabled plugins declare (V3 §8.1: a plugin's
--- action lands in Rex's command palette, not on a page).
---
--- Read once, at config load: Rex registers actions when init.lua runs, so
--- this is the one moment a plugin's rows can join the catalog. One bounded
--- CLI pass, in the load context (plain rex.exec, never rex.exec.session),
--- and a failure is not fatal -- the built-in catalog registers regardless
--- and the reason is kept in M.plugin_actions_error. A spawn failure (no
--- usable exec at load) leaves M.plugin_actions_pending set so the first
--- explorer_* action retries from its own session context.
--- Returns the action list (possibly empty). Never raises.
function M.plugin_actions(opts)
  local listed, err = plugin_action_rows(opts, "load")
  if listed == nil then
    if err ~= nil and err.kind == "spawn" then
      M.plugin_actions_pending = true
    end
    return {}
  end
  M.plugin_actions_pending = false
  return listed
end

--- The human-readable line a plugin's `command.execute` answered with.
--- `plugin run` prints `{ "result": { "result": { "message": … } } }` (the
--- runtime's envelope around the plugin's own `{result: …}`), but the inner
--- shape belongs to the plugin, so this only reports a plain string and
--- stays quiet otherwise. Returns nil when there is nothing to show.
local function plugin_message(out)
  if type(out) ~= "table" then return nil end
  local inner = out.result
  if type(inner) == "table" then inner = inner.result end
  if type(inner) == "table" and type(inner.message) == "string" then
    return inner.message
  end
  if type(inner) == "string" then return inner end
  return nil
end

--- Runs one plugin action (its `command.execute` on the plugin's host) and
--- returns { ok = true, action, result } or { ok = false, error }. The
--- project comes from `args.project_id` when the palette (or a binding)
--- supplied one, and from Rex's picker otherwise — the palette's own row is
--- clicked without arguments, so every plugin action needs a way to find
--- its project or it would only ever report "missing project root".
--- Pass `args.project_id = ""` to run project-less on purpose.
--- Never raises.
function M.run_plugin_action(ctx, args, opts)
  ctx, args, opts = ctx or {}, args or {}, opts or {}
  local action_id = args.action_id
  if type(action_id) ~= "string" or action_id == "" then
    return cli.fail("no plugin action was named")
  end

  local argv = { "plugin", "run", action_id }
  local wanted = args.project_id
  local row = nil
  if wanted ~= nil and wanted ~= "" then
    local rows, err = project_rows(opts)
    if rows == nil then return cli.fail(err) end
    row = row_for(rows, wanted)
    if row == nil then
      return cli.fail("no project has the id or name " .. tostring(wanted))
    end
  else
    -- No argument: ask. The picker's fleet is the same one every other
    -- action uses, and cancelling is a clean nil — not a plugin call that
    -- could only answer "missing project root".
    local picked, _, failure = pick_project(ctx, opts)
    if picked == nil then return failure end
    row = picked
  end
  if row ~= nil then
    argv[#argv + 1] = "--project"
    argv[#argv + 1] = tostring(row.id)
  end

  local out, err = cli.run(argv, run_opts(opts))
  if out == nil then return cli.fail(err) end
  -- No confirm line on success. `cli.confirm` is `rex.ui.input`, a modal
  -- that waits for a person; opening one after every click reads as "the
  -- click did nothing" and, while it is open, Rex silently drops the next
  -- client.action (documented in docs/right-sidebar.md). The plugin's own
  -- message goes back in the result instead, where `rex do` prints it and a
  -- key binding that cares can read it.
  return {
    ok = true,
    action = action_id,
    project_id = row and row.id,
    message = plugin_message(out),
    result = out,
  }
end

--- Registers one palette action per plugin-declared action (V3 §8.1). The
--- name is namespaced (`explorer_plugin_<id>` with dots folded to
--- underscores) so it can never collide with the built-in `explorer_*`
--- catalog or another plugin's row, and so the palette shows where it came
--- from. Returns how many were registered.
function M.register_plugin_actions(opts, listed)
  local registered = 0
  for _, action in ipairs(listed or {}) do
    local id = action.id
    local title = action.title
    if type(id) == "string" and id ~= "" and type(title) == "string" and title ~= "" then
      local name = "explorer_plugin_" .. id:gsub("[^%w_]", "_")
      rex.action({
        name = name,
        title = title,
        description = "Plugin action " .. id
          .. (action.plugin_id and (" from " .. tostring(action.plugin_id)) or ""),
        keywords = "project plugin " .. id:gsub("[%._%-]", " "),
        category = opts.category,
        args = { action_id = "string", project_id = "string?" },
        run = function(ctx, args)
          return M.run_plugin_action(ctx, {
            action_id = (args and args.action_id) or id,
            project_id = args and args.project_id,
          }, opts)
        end,
      })
      registered = registered + 1
    end
  end
  return registered
end

-- Retries the plugin action listing once, from the first explorer_* action's
-- session context, when config load had no usable exec. Registration through
-- rex.action is pcall-guarded: if this Rex does not allow actions to be added
-- after load, the reason stays in M.plugin_actions_error instead of failing
-- the action or warning on reload.
local function ensure_plugin_actions(opts)
  if not M.plugin_actions_pending then return end
  M.plugin_actions_pending = false
  local listed = plugin_action_rows(opts, nil)
  if listed == nil then return end
  M.plugin_actions_error = nil
  local ok, err = pcall(M.register_plugin_actions, opts, listed)
  if not ok then M.plugin_actions_error = tostring(err) end
end

--- Registers the catalog in the command palette.
--- Returns the module. Outside Rex (or when rex.action is missing) it
--- registers nothing and stays in degraded mode.
function M.setup(opts)
  opts = opts or {}
  if not rex_available() then
    M.degraded = true
    return M
  end
  M.degraded = false
  -- Every built-in action runs through this wrapper so a plugin listing that
  -- could not run at load is retried once, from the action's session context.
  local function action(spec)
    local run = spec.run
    if type(run) == "function" then
      spec.run = function(ctx, args)
        ensure_plugin_actions(opts)
        return run(ctx, args)
      end
    end
    return rex.action(spec)
  end
  action({
    name = "explorer_open",
    title = "Projects: Open…",
    description = "Pick a project, or type a path to register one, and open its session",
    keywords = "project open rex-explorer",
    category = opts.category,
    args = { project_id = "string?" },
    run = function(ctx, args)
      return M.open_projects(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_open_repo",
    title = "Projects: Open Repository…",
    description = "Pick a repository in a project and open it in a tab of the project's session",
    keywords = "project repository repo open rex-explorer",
    category = opts.category,
    args = { project_id = "string?", repo = "string?" },
    run = function(ctx, args)
      return M.open_repo(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_new",
    title = "Projects: New…",
    description = "Type a name and a path to register a project, then choose whether to open it",
    keywords = "project new add register rex-explorer",
    category = opts.category,
    run = function(ctx, args)
      return M.new_project(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_add_repo",
    title = "Projects: Add Repository…",
    description = "Pick a project and type a repository path to associate it",
    keywords = "project repository repo add rex-explorer",
    category = opts.category,
    run = function(ctx, args)
      return M.add_repo(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_remove",
    title = "Projects: Remove…",
    description = "Pick a project and remove its registration; files are untouched",
    keywords = "project remove unregister delete rex-explorer",
    category = opts.category,
    run = function(ctx, args)
      return M.remove_project(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_rename",
    title = "Projects: Rename…",
    description = "Pick a project and type its new name",
    keywords = "project rename rex-explorer",
    category = opts.category,
    run = function(ctx, args)
      return M.rename_project(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_favorite",
    title = "Projects: Favorite…",
    description = "Pick a project and toggle its favorite flag",
    keywords = "project favorite star rex-explorer",
    category = opts.category,
    run = function(ctx, args)
      return M.favorite_project(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_panel",
    title = "Projects: Toggle Panel",
    description = "Show or hide the workspace sidebar (panel_side = right or left; keeps the terminal's focus)",
    keywords = "project panel sidebar toggle rex-explorer",
    category = opts.category,
    run = function(ctx, args)
      return M.toggle_panel(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_panel_select",
    title = "Projects: Select Panel Project…",
    description = "Pick the project the sidebar panel shows (a live panel follows on its next refresh)",
    keywords = "project panel sidebar select focus rex-explorer",
    category = opts.category,
    run = function(ctx, args)
      return M.select_panel_project(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_panel_menu",
    title = "Sidebar: Actions…",
    description = "Pick an action: toggle the sidebar, or move it left/right",
    keywords = "panel sidebar toggle left right position menu",
    category = opts.category,
    run = function(ctx, args)
      return M.panel_menu(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_status",
    title = "Projects: Status",
    description = "Split a status pane below this one for the current project, without taking focus",
    keywords = "project status pane split rex-explorer",
    category = opts.category,
    args = { project_id = "string?" },
    run = function(ctx, args)
      return M.status_project(ctx, args, opts)
    end,
  })
   action({
     name = "explorer_file_open",
     title = "Projects: Open File…",
     description = "Pick a project and a file, then open it in the content-area viewer",
     keywords = "project file open quick fuzzy rex-explorer",
     category = opts.category,
     args = { project_id = "string?" },
     run = function(ctx, args)
       return M.open_file(ctx, args, opts)
     end,
   })
   action({
     name = "explorer_layout",
     title = "Projects: Apply Layout…",
    description = "Pick a project and open its configured layout (shell + status) in a new window",
    keywords = "project layout pane split rex-explorer",
    category = opts.category,
    args = { project_id = "string?" },
    run = function(ctx, args)
      return M.layout_project(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_discover",
    title = "Projects: Discover…",
    description = "Scan the configured roots, then pick a candidate to register (and open)",
    keywords = "project discover scan register rex-explorer",
    category = opts.category,
    run = function(ctx, args)
      return M.discover_projects(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_refresh",
    title = "Projects: Refresh",
    description = "Re-check every registered project's availability",
    keywords = "project refresh availability rex-explorer",
    category = opts.category,
    run = function(ctx, args)
      return M.refresh_projects(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_session_switch",
    title = "Projects: Switch Session…",
    description = "Pick a live Rex session and bring it to the front",
    keywords = "session switch goto rex store front rex-explorer",
    category = opts.category,
    args = { session_id = "string?" },
    run = function(ctx, args)
      return M.switch_session(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_session_new",
    title = "Projects: New Session…",
    description = "Type a label, create a Rex session, and show it",
    keywords = "session new create store rex-explorer",
    category = opts.category,
    run = function(ctx, args)
      return M.new_session(ctx, args, opts)
    end,
  })
  action({
    name = "explorer_git_open",
    title = "Git: Open Workspace",
    description = "Open or reuse the floating Git workspace for the focused terminal's repository",
    keywords = "git workspace diff graph reflog rex-explorer",
    category = opts.category,
    args = { view = "string?", sha = "string?", file = "string?", side = "string?" },
    run = function(ctx, args)
      local ok, result = pcall(M.open_git, ctx, args, opts)
      if not ok then return cli.fail(tostring(result)) end
      return result
    end,
  })
  action({
    name = "explorer_git_session_changes",
    title = "Git: Session Changes",
    description = "Open the Git workspace on the focused pane's agent session changes",
    keywords = "git session agent changes diff rex-explorer",
    category = opts.category,
    run = function(ctx, args)
      local ok, result = pcall(M.open_git_session_changes, ctx, args, opts)
      if not ok then return cli.fail(tostring(result)) end
      return result
    end,
  })
  -- UI-only dialogs for the Git workspace pane (design §11.1). rex.action
  -- has no hidden flag (checked `rex actions --json`), so the titles are
  -- explicit ("Git: Confirm", "Git: Input") if run from the palette. It also
  -- has no error hook; UI errors escape the action and the Rust `rex do`
  -- caller treats the failed call as "no".
  action({
    name = "explorer_git_confirm",
    title = "Git: Confirm",
    description = "Git workspace dialog: confirm or cancel an operation",
    keywords = "git confirm dialog rex-explorer",
    category = opts.category,
    args = { title = "string", detail = "string?", confirm = "string", danger = "boolean?" },
    run = function(ctx, args)
      return M.git_confirm(ctx, args)
    end,
  })
  action({
    name = "explorer_git_input",
    title = "Git: Input",
    description = "Git workspace dialog: type a commit message",
    keywords = "git input dialog message rex-explorer",
    category = opts.category,
    args = { title = "string", placeholder = "string?", value = "string?" },
    run = function(ctx, args)
      return M.git_input(ctx, args)
    end,
  })
  action({
    name = "explorer_git_pick",
    title = "Git: Pick",
    description = "Git workspace dialog: choose one option",
    keywords = "git pick dialog mainline rex-explorer",
    category = opts.category,
    args = { title = "string", detail = "string?", options = "string" },
    run = function(ctx, args)
      return M.git_pick(ctx, args)
    end,
  })
  action({
    name = "explorer_pick",
    title = "Sidebar: Pick",
    description = "Sidebar dialog: choose one option",
    keywords = "sidebar pick dialog rex-explorer",
    category = opts.category,
    args = { title = "string", placeholder = "string?", items = "string" },
    run = function(ctx, args)
      return M.pick(ctx, args)
    end,
  })
  -- Default toggle shortcut: Cmd+Shift+E on macOS, Ctrl+Shift+E on
  -- Windows/Linux — VS Code's Focus on Explorer view chord (changed
  -- 2026-12-19 from Cmd+Option+P, which collided with nothing but carried
  -- no muscle memory). `panel_key = false` (or "") opts
  -- out, and a string overrides the key. Binding failures are reported on
  -- the module instead of hiding the action catalog.
  M.panel_bind_error = nil
  local panel_key = opts.panel_key
  if panel_key == nil then
    panel_key = M.default_panel_key(host_os())
  end
  if panel_key ~= false and panel_key ~= "" and type(rex.bind) == "function" then
    local ok, err = pcall(rex.bind, panel_key, "explorer_panel")
    if not ok then M.panel_bind_error = tostring(err) end
  end
  -- Sidebar quick menu: no default key. Its former Cmd+Shift+P /
  -- Ctrl+Shift+P chord is Rex's command palette, and a plugin must not claim
  -- a system shortcut. A non-empty `panel_menu_key` opts in; nil, false, or
  -- "" binds nothing (the action stays reachable from the palette and
  -- `rex do`).
  M.panel_menu_bind_error = nil
  local menu_key = opts.panel_menu_key
  if type(menu_key) == "string" and menu_key ~= "" and type(rex.bind) == "function" then
    local ok, err = pcall(rex.bind, menu_key, "explorer_panel_menu")
    if not ok then M.panel_menu_bind_error = tostring(err) end
  end
  -- Last, so a slow plugin never delays the built-in catalog. A failure is
  -- reported, not raised: the catalog above is already registered.
  M.plugin_actions_error = nil
  M.plugin_actions_pending = false
  M.register_plugin_actions(opts, M.plugin_actions(opts))
  return M
end

return M
