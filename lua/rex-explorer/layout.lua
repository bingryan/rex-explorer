-- The project layout (spec V3 §4.4): a shell and a status pane, described by
-- a `[layout.default]`-shaped table and turned into rex.layout nodes here.
--
-- Only the two pane kinds the spec names are supported: `shell` (a terminal
-- in the project root) and `status` (`rex-explorer status --project <id>`,
-- re-rendering with `--refresh N`). No TOML is parsed in Lua -- the Rust CLI
-- owns the config (spec §11); this module only translates an already-decoded
-- description.

local cli = require("rex-explorer.cli")
local sessions = require("rex-explorer.sessions")

local M = {}

M.SHELL = sessions.SHELL
M.DEFAULT_KIND = "horizontal"
M.DEFAULT_RATIO = 0.6
M.DEFAULT_REFRESH = 5
-- The panel's share of the window when the default layout places it (the
-- same default panel.lua uses; a configured panel_ratio overrides it).
M.PANEL_SHARE = 0.28
-- The label the composed panel pane carries. The same string the panel
-- lifecycle's discovery matches (`panel.LABEL`), so a session opened with the
-- default layout has a panel the `explorer_panel` toggle finds and hides.
M.PANEL_LABEL = "rex-explorer panel"

--- Which side the panel pane goes on: opts.panel_side "left" or default
--- "right".
local function panel_side(opts)
  local side = opts and opts.panel_side
  if side == "left" then return "left" end
  return "right"
end

--- Which sizes the Files view shows: "all" (default), "files" or "off".
local function files_size(opts)
  local mode = opts and opts.files_size
  if mode == "files" or mode == "off" then return mode end
  return "all"
end

--- Whether git-ignored rows are dimmed (default true).
local function files_dim_ignored(opts)
  return not (opts ~= nil and opts.files_dim_ignored == false)
end

-- The share of the current pane's space the status pane takes (spec §4.3
-- says 30%). session.new_split's ratio is the fraction the *before* side gets,
-- and the status pane goes after, so the call passes 1 - this.
M.STATUS_SHARE = 0.3

--- The ratio to give session.new_split so the new (after) pane takes the
--- status pane's share of the space.
function M.split_ratio()
  return 1 - M.STATUS_SHARE
end

-- The default layout: a horizontal split, 0.6 to the shell on the left and
-- the panel (spec §4.4's status pane, grown into the whole sidebar) on the
-- right. The panel renders the selected project's status at its bottom, so
-- nothing the status pane showed is lost -- and every session now opens with
-- the same right-hand sidebar instead of a bare status pane.
--
-- `before`/`after` take a `kind`: "shell", "status" or "panel". "panel" runs
-- `rex-explorer panel --refresh N` in the pane and is what the default uses;
-- "status" stays supported for a configured layout that wants the single
-- project's status only (spec §4.3's standalone split).
--
-- The ratio is the left pane's share. With the panel on the right it is
-- `1 - panel_ratio`, so a session opened from the layout gives the panel the
-- same width the toggle's own split does (0.28 → 0.72 on the left). A
-- configured `[layout.default]` keeps its own ratio untouched.
--
-- `setup({ panel = false })` turns the sidebar off for new sessions: the
-- default becomes a single shell, and the split is not built at all. The
-- `explorer_panel` action still creates one on demand, so this is a default,
-- not a lock. It is read from opts on every call, so a config reload picks a
-- change up without restarting anything.
function M.default(opts)
  if opts ~= nil and opts.panel == false then
    return { kind = "single", before = { kind = "shell" } }
  end
  local share = (opts and opts.panel_ratio)
  if type(share) ~= "number" or share <= 0 or share >= 1 then
    share = M.PANEL_SHARE
  end
  local panel_pane = {
    kind = "panel",
    refresh = (opts and opts.panel_refresh) or M.DEFAULT_REFRESH,
  }
  if panel_side(opts) == "left" then
    return {
      kind = M.DEFAULT_KIND,
      ratio = share,
      before = panel_pane,
      after = { kind = "shell" },
    }
  end
  return {
    kind = M.DEFAULT_KIND,
    ratio = 1 - share,
    before = { kind = "shell" },
    after = panel_pane,
  }
end

-- One pane of the description, or nil when the kind is not one the spec
-- supports. A status or panel pane refreshes every DEFAULT_REFRESH seconds
-- unless it says otherwise; a shell has no refresh.
local function pane_of(spec)
  if type(spec) ~= "table" then return nil end
  if spec.kind ~= "shell" and spec.kind ~= "status" and spec.kind ~= "panel" then
    return nil
  end
  local pane = { kind = spec.kind }
  if spec.kind ~= "shell" then
    pane.refresh = tonumber(spec.refresh) or M.DEFAULT_REFRESH
  end
  return pane
end

--- A `[layout.default]`-shaped table (spec §4.4) as the internal shape
--- { kind, ratio, before, after }, or nil when it cannot be read. The spec's
--- left/right spellings are accepted as before/after, and the directions as
--- horizontal (side by side) or vertical (one above the other).
function M.normalize(spec)
  if type(spec) ~= "table" then return nil end
  -- A single pane: the `panel = false` default, and a config that wants one
  -- pane only. It carries `before` (or `pane`/`left`) and no `after`.
  local single = spec.pane or spec.left or spec.top
  if spec.kind == "single" then single = single or spec.before end
  if single ~= nil and (spec.after == nil and spec.right == nil and spec.bottom == nil) then
    local only = pane_of(single)
    if only == nil then return nil end
    return { kind = "single", ratio = 1, before = only }
  end
  local before = pane_of(spec.before or spec.left or spec.top)
  local after = pane_of(spec.after or spec.right or spec.bottom)
  if before == nil or after == nil then return nil end
  local kind = spec.kind
  if kind ~= "horizontal" and kind ~= "vertical" then kind = M.DEFAULT_KIND end
  local ratio = tonumber(spec.ratio) or M.DEFAULT_RATIO
  if ratio <= 0 or ratio >= 1 then ratio = M.DEFAULT_RATIO end
  return { kind = kind, ratio = ratio, before = before, after = after }
end

--- The argv a status pane runs: the configured binary and the project's id,
--- with `--refresh N` when it re-renders (nil = one render, spec §4.3).
function M.status_command(project_id, refresh, opts)
  local words = { cli.bin(opts), "status", "--project", tostring(project_id) }
  if refresh ~= nil then
    words[#words + 1] = "--refresh"
    words[#words + 1] = tostring(refresh)
  end
  return words
end

--- The label the status pane and its window carry.
function M.status_label(project)
  local name = project and (project.name or project.root_path) or "project"
  return "Projects: " .. tostring(name)
end

-- A terminal block node for one pane. kind is "shell", "status" or "panel";
-- refresh is the pane's re-render interval (nil = one render); label names
-- it. Returns the node, or nil and the reason. Never raises.
function M.block(kind, project, opts, label, refresh)
  if type(rex) ~= "table" or type(rex.layout) ~= "table"
    or type(rex.layout.block) ~= "function" then
    return nil, "rex.layout.block is not available"
  end
  local options = {}
  if project.root_path ~= nil and project.root_path ~= "" then
    options.cwd = project.root_path
  end
  if kind == "status" then
    options.command = M.status_command(project.id, refresh, opts)
  elseif kind == "panel" then
    -- The panel discovers its own session (REX_BLOCK) so it can run in a
    -- layout built before the session existed; no --session to pass here.
    options.command = M.panel_command(refresh, opts)
  end
  local spec = { flavor = M.SHELL, options = options }
  if label ~= nil and label ~= "" then spec.label = label end
  local ok, made = pcall(rex.layout.block, spec)
  if not ok then return nil, tostring(made) end
  if made == nil then return nil, "rex.layout.block returned nothing" end
  return made
end

--- The panel pane's argv: the configured binary and `panel --refresh N`, one
--- render when refresh is nil. The session id is deliberately absent — a
--- layout is built before the session exists, and the panel resolves its own
--- pane's session from `REX_BLOCK`.
function M.panel_command(refresh, opts)
  local words = { cli.bin(opts), "panel" }
  if refresh ~= nil then
    words[#words + 1] = "--refresh"
    words[#words + 1] = tostring(refresh)
  end
  -- One panel per tab: the pane fills in every other tab of its session
  -- (found from REX_BLOCK), so a tab opened with Rex's "New Tab" gets a
  -- sidebar on the next tick.
  if opts ~= nil and opts.panel_tabs == true then
    words[#words + 1] = "--ensure-tabs"
  end
  if panel_side(opts) == "left" then
    words[#words + 1] = "--side"
    words[#words + 1] = "left"
  end
  if files_size(opts) ~= "all" then
    words[#words + 1] = "--files-size"
    words[#words + 1] = files_size(opts)
  end
  if not files_dim_ignored(opts) then
    words[#words + 1] = "--files-dim-ignored"
    words[#words + 1] = "false"
  end
  return words
end

--- The block node of a project's status pane, for the standalone
--- `explorer_status` split: one render, no `--refresh`.
function M.status_block(project, opts)
  return M.block("status", project, opts, M.status_label(project), nil)
end

-- The label a pane carries in the composed layout: the status and panel
-- panes are named, a shell is not.
local function pane_label(pane, project)
  if pane.kind == "status" then return M.status_label(project) end
  if pane.kind == "panel" then return M.PANEL_LABEL end
end

--- The rex.layout node for a normalized description: the before pane on the
--- left (horizontal) or top (vertical), the after pane on the right or
--- bottom. Returns the node, or nil and the reason. Never raises.
function M.compose(chosen, project, opts)
  if type(rex) ~= "table" or type(rex.layout) ~= "table" then
    return nil, "rex.layout is not available"
  end
  local first, ferr = M.block(chosen.before.kind, project, opts,
    pane_label(chosen.before, project), chosen.before.refresh)
  if first == nil then return nil, ferr end
  -- One pane: nothing to split, so the block node is the whole layout.
  if chosen.kind == "single" then return first end
  local second, serr = M.block(chosen.after.kind, project, opts,
    pane_label(chosen.after, project), chosen.after.refresh)
  if second == nil then return nil, serr end

  local joiner = chosen.kind == "vertical" and rex.layout.vertical or rex.layout.horizontal
  if type(joiner) ~= "function" then
    return nil, "rex.layout." .. chosen.kind .. " is not available"
  end
  local ok, made = pcall(joiner, chosen.ratio, first, second)
  if not ok then return nil, tostring(made) end
  if made == nil then return nil, "rex.layout." .. chosen.kind .. " returned nothing" end
  return made
end

return M
