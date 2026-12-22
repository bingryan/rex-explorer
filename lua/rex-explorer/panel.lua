-- Right-sidebar panel lifecycle (right-sidebar spec §8; the probes behind
-- every claim are in docs/archive/research/panel-lifecycle.md).
--
-- Rex owns the block; this module only decides where it should be. It keeps
-- no state: every toggle re-discovers the truth from the server, because
-- `session.list_blocks` covers the whole session *including detached
-- blocks* (verified live) — so a stale reference cannot exist by
-- construction, and there is nothing to clean up when a window closes or
-- the panel is closed by hand.
--
--   no panel    → create beside the active window's focused pane (right or left)
--   panel here  → hide   (session.detach_block — the process keeps running)
--   panel away  → show here (session.move_block beside the anchor)

local cli = require("rex-explorer.cli")

local M = {}

-- The panel block's label: the discovery key in session.list_blocks.
M.LABEL = "rex-explorer panel"

-- The panel's share of the window width. 0.28 ≈ 40 columns on a 145-column
-- window — the width a sidebar reads as (the Rex left sidebar's own width is
-- a client setting, not exposed by the server API).
M.DEFAULT_PANEL_SHARE = 0.28

-- Seconds between panel frame redraws (the CLI's --refresh).
M.DEFAULT_REFRESH = 5

-- Which side of the window the sidebar sits on. setup's `panel_side` option;
-- right keeps the historical placement, left mirrors it.
M.DEFAULT_SIDE = "right"

--- The configured panel side: "left" or "right" (default right).
function M.side(opts)
  local side = opts and opts.panel_side
  if side == "left" or side == "right" then return side end
  return M.DEFAULT_SIDE
end

-- Which sizes the Files view shows: "all" (default), "files" or "off".
M.DEFAULT_FILES_SIZE = "all"

--- The configured files size mode: "all" (default), "files" or "off".
function M.files_size(opts)
  local mode = opts and opts.files_size
  if mode == "files" or mode == "off" then return mode end
  return M.DEFAULT_FILES_SIZE
end

--- Whether git-ignored rows are dimmed (default true).
function M.files_dim_ignored(opts)
  return not (opts ~= nil and opts.files_dim_ignored == false)
end

-- The Rex shell block's flavor (verified, research/rex-api-compatibility.md).
local SHELL = "com.superlogical.terminal.shell"

-- A rex.session call, caught, with its error as a string. Mirrors the
-- sessions.lua rule: a failure is nil + reason, never a raise.
local function call(method, args)
  if type(rex) ~= "table" or type(rex.session) ~= "table"
    or type(rex.session[method]) ~= "function" then
    return nil, ("rex.session.%s is not available"):format(method)
  end
  local ok, r, err = pcall(rex.session[method], args or {})
  if not ok then return nil, tostring(r) end
  if r == nil then
    return nil, tostring(err or (method .. " returned nothing"))
  end
  return r
end

--- The panel's command argv for opts: the CLI's `panel --refresh N`, run
--- through the same login-shell wrapper as every other CLI call (the Rex
--- server's environment may lack the user's PATH; see cli.lua). The width
--- is not passed here: the renderer reads the pane's own `stty` size, which
--- tracks the fitted split (REX_EXPLORER_COLUMNS remains an override for
--- callers that know the width up front).
function M.command(opts, session_id)
  local refresh = (opts and opts.panel_refresh) or M.DEFAULT_REFRESH
  local args = { "panel", "--refresh", tostring(refresh) }
  -- The session id keys the stored "selected project" file the pane
  -- re-reads every tick (M.select writes it), so a live panel follows a
  -- palette selection without restarting.
  if type(session_id) == "string" and session_id ~= "" then
    args[#args + 1] = "--session"
    args[#args + 1] = session_id
  end
  -- One panel per tab: Rex's "New Tab" makes a bare shell, and no server
  -- event can add a pane to it. With this flag the panel fills in every
  -- other tab of its session on each tick.
  if opts ~= nil and opts.panel_tabs == true then
    args[#args + 1] = "--ensure-tabs"
  end
  if M.side(opts) == "left" then
    args[#args + 1] = "--side"
    args[#args + 1] = "left"
  end
  if M.files_size(opts) ~= M.DEFAULT_FILES_SIZE then
    args[#args + 1] = "--files-size"
    args[#args + 1] = M.files_size(opts)
  end
  if not M.files_dim_ignored(opts) then
    args[#args + 1] = "--files-dim-ignored"
    args[#args + 1] = "false"
  end
  return cli.argv(cli.bin(opts), args)
end

--- Stores the panel's selected project for a session (the
--- `explorer_panel_select` action's core). A live panel re-reads the file
--- on its next refresh tick; an empty reference clears the selection and
--- the panel falls back to the most recently opened project. Returns
--- { ok = true, selected = … } or nil and the reason. Never raises.
function M.select(opts, session_id, reference)
  if type(session_id) ~= "string" or session_id == "" then
    return nil, "no Rex session to store the panel's selection in"
  end
  local args = {
    "panel",
    "--select", tostring(reference or ""),
    "--session", session_id,
  }
  local out, err = cli.run(args, opts)
  if out == nil then return nil, err end
  return out
end

--- The panel block, or nil when none exists: the session's block list
--- (detached blocks included), matching by label. A listing that can't be
--- read is an error (nil, reason), never "absent" — guessing absent would
--- create a duplicate.
function M.find(session_id)
  local listed, err = call("list_blocks", { session_id = session_id })
  if listed == nil then return nil, err end
  for _, b in ipairs(listed.blocks or {}) do
    if b.label == M.LABEL then return b end
  end
end

local function error_text(err)
  if type(err) == "table" then
    return tostring(err.detail or err.kind or err)
  end
  return tostring(err)
end

--- Records (or forgets) the panel block deliberately hidden in a window.
--- The marker is what keeps `--ensure-tabs` from treating that hidden tab
--- as a new tab and spawning a replacement panel. Best effort on the
--- read/forget paths; hide requires the remember path to succeed.
local function remember_hidden(opts, session_id, window_id, block_id)
  local out, err = cli.run({
    "panel",
    "--remember-hidden", block_id,
    "--session", session_id,
    "--window", window_id,
  }, opts)
  if out == nil then return nil, err end
  return true
end

local function forget_hidden(opts, session_id, block_id)
  cli.run({
    "panel",
    "--forget-hidden", block_id,
    "--session", session_id,
  }, opts)
end

local function remembered_hidden(opts, session_id, window_id)
  local out = cli.run({
    "panel",
    "--hidden-panel",
    "--session", session_id,
    "--window", window_id,
  }, opts)
  if type(out) ~= "table" then return nil end
  local block_id = out.block_id
  if type(block_id) == "string" and block_id ~= "" then return block_id end
  return nil
end

--- The panel's share of the window width, from opts.panel_ratio or the
--- default. Bounded so a bad config can't collapse either pane.
local function panel_share(opts)
  local share = (opts and opts.panel_ratio)
  if type(share) ~= "number" or share <= 0 or share >= 1 then
    share = M.DEFAULT_PANEL_SHARE
  end
  return share
end

--- Resizes the split so the panel gets `panel_share(opts)` of the window,
--- as a correction after `new_split` / `move_block` have already placed it.
---
--- Both calls take the *before* pane's share (measured on 2026-12-16,
--- api_revision 24: `new_split{ratio=0.72}` settled at before 0.72 / after
--- 0.28, `move_block{ratio=0.5}` at half each), so `M.create` and `M.show`
--- pass `1 - share` and normally need no fix-up. This stays as a guard: an
--- earlier build was believed to ignore the ratio, a wrong width is visible
--- and irritating, and the call only runs on a toggle, never on a refresh
--- tick. Returns true when the call went through.
local function fit_ratio(anchor, panel_block_id, opts, session_id)
  if anchor.anchor_id == nil or anchor.anchor_id == "" then return false end
  local share = panel_share(opts)
  -- The resize goes through the CLI, not rex.session: the server refuses a
  -- resize from an action's principal (live-probed: the call returns OK but
  -- the layout ratio never moves — the app owns the block), while a separate
  -- `rex` process has the owner's permission.
  local argv = cli.argv(cli.bin(opts), {
    "panel",
    "--fit-block", tostring(panel_block_id),
    "--fit-anchor", tostring(anchor.anchor_id),
    "--fit-share", tostring(share),
    "--fit-side", M.side(opts),
  })
  if type(rex) ~= "table" or rex.exec == nil then return false end
  local ok, r = pcall(rex.exec, argv, { timeout = 20 })
  if not ok or type(r) ~= "table" then return false end
  return r.ok == true
end

--- The active window and its focused block — the anchor the panel splits
--- beside. Returns { window_id, anchor_id } or nil and the reason.
function M.anchor(session_id)
  local view, verr = call("view", { session_id = session_id })
  if view == nil then return nil, verr end
  local active = view.active_window_id
  for _, w in ipairs(view.windows or {}) do
    if w.window_id == active and w.focused_block_id ~= nil then
      return { window_id = active, anchor_id = w.focused_block_id }
    end
  end
  if active == nil then return nil, "no active window to place the panel beside" end
  return { window_id = active, anchor_id = nil }
end

--- Creates the panel beside anchor.anchor_id (or the window's focused
--- block), on the configured side, without taking focus, then fits its width
--- (M.fit_ratio). Returns { block_id } or nil and the reason. Never raises.
function M.create(anchor, opts, session_id)
  -- The ratio is the before pane's share. A right-hand panel goes after the
  -- anchor (the anchor keeps 1 - share); a left-hand panel goes before it
  -- and itself takes `share` as the before pane.
  local side = M.side(opts)
  local split_side = side == "left" and "before" or "after"
  local ratio
  if side == "left" then
    ratio = panel_share(opts)
  else
    ratio = 1 - panel_share(opts)
  end
  local layout_node = {
    flavor = SHELL,
    label = M.LABEL,
    options = { command = M.command(opts, session_id) },
  }
  -- A layout node is { block = { … } }, not the bare block table — the same
  -- rule sessions.lua's layout_of follows (raw API rejects a bare flavor:
  -- "layout must contain exactly one of block or split").
  local ok, layout = pcall(rex.layout.block, layout_node)
  if not ok or layout == nil then
    return nil, "can't build the panel's layout: " .. tostring(layout)
  end
  local split_args = {
    session_id = session_id,
    direction = "horizontal",
    side = split_side,
    ratio = ratio,
    focus = false,
    layout = layout,
  }
  if anchor.anchor_id ~= nil and anchor.anchor_id ~= "" then
    split_args.anchor_id = anchor.anchor_id
  elseif anchor.window_id ~= nil and anchor.window_id ~= "" then
    split_args.window_id = anchor.window_id
  else
    return nil, "no pane to place the panel beside"
  end
  local made, err = call("new_split", split_args)
  if made == nil then return nil, err end
  local block_id = (made.block_ids or {})[1]
  if block_id == nil then return nil, "the panel pane was created without an id" end
  -- The split already gave the panel its share (the ratio above is the
  -- anchor's, and the server honours it); this only corrects a settle that
  -- landed elsewhere, the way it would have before the ratio was trusted.
  fit_ratio(anchor, block_id, opts, session_id)
  return { block_id = block_id }
end

--- Hides the panel: detach it from its window. The process keeps running
--- (verified live), so showing it again loses nothing. The hidden marker is
--- written first so a backfill tick racing the detach still leaves the tab
--- alone; a detach failure clears the marker again. Returns
--- { state = "hidden" } or nil and the reason.
function M.hide(panel, session_id, opts)
  if panel.window_id == nil or panel.window_id == "" then
    return nil, "no window to hide the panel in"
  end
  local marked, mark_err = remember_hidden(opts, session_id, panel.window_id, panel.block_id)
  if not marked then
    return nil, "can't record the hidden panel: " .. error_text(mark_err)
  end
  local done, err = call("detach_block", { block_id = panel.block_id, session_id = session_id })
  if done == nil then
    forget_hidden(opts, session_id, panel.block_id)
    return nil, err
  end
  return { state = "hidden", block_id = panel.block_id }
end

--- Shows the panel beside anchor: move it there (it may be detached or in
--- another window — both verified). Returns { state = "shown" } or nil and
--- the reason.
function M.show(panel, anchor, opts, session_id)
  if anchor.anchor_id == nil or anchor.anchor_id == "" then
    return nil, "no pane to place the panel beside"
  end
  local side = M.side(opts)
  local split_side = side == "left" and "before" or "after"
  local ratio
  if side == "left" then
    ratio = panel_share(opts)
  else
    ratio = 1 - panel_share(opts)
  end
  local moved, err = call("move_block", {
    block_id = panel.block_id,
    anchor_block_id = anchor.anchor_id,
    session_id = session_id,
    direction = "horizontal",
    side = split_side,
    -- The before pane's share, like new_split: measured 2026-12-16 on
    -- api_revision 24 (ratio 0.5 settled at half each).
    ratio = ratio,
  })
  if moved == nil then return nil, err end
  -- Guards against a settle that ignored the ratio; see fit_ratio.
  fit_ratio(anchor, panel.block_id, opts, session_id)
  -- The panel is placed again; its tab is no longer deliberately hidden.
  -- Best effort: the backfill also ignores a marker whose block is placed.
  forget_hidden(opts, session_id, panel.block_id)
  return { state = "shown", block_id = panel.block_id }
end

--- Moves the sidebar to `side` ("left" or "right") in the active window.
--- Stores the side for this session first so a live panel switches its own
--- viewer/backfill placement on the next tick; then moves the existing panel
--- block, or creates one there when the session has none. Returns
--- { state, side, block_id } or nil and the reason. Never raises.
function M.set_side(side, opts, session_id)
  if side ~= "left" and side ~= "right" then
    return nil, "no such sidebar side: " .. tostring(side)
  end
  if type(session_id) ~= "string" or session_id == "" then
    return nil, "no Rex session to set the sidebar side in"
  end
  local stored, store_err = cli.run({
    "panel",
    "--set-side", side,
    "--session", session_id,
  }, opts)
  if stored == nil then
    return nil, "can't store the sidebar side: " .. error_text(store_err)
  end
  local scoped = {}
  for k, v in pairs(opts or {}) do scoped[k] = v end
  scoped.panel_side = side

  local anchor, aerr = M.anchor(session_id)
  if anchor == nil then return nil, aerr end
  local listed, lerr = call("list_blocks", { session_id = session_id })
  if listed == nil then return nil, lerr end

  local here, detached, elsewhere
  for _, b in ipairs(listed.blocks or {}) do
    if b.label == M.LABEL then
      if b.window_id ~= nil and b.window_id ~= "" and b.window_id == anchor.window_id then
        if here == nil then here = b end
      elseif b.window_id == nil or b.window_id == "" then
        if detached == nil then detached = b end
      elseif elsewhere == nil then
        elsewhere = b
      end
    end
  end
  local panel = here or detached or elsewhere
  if panel == nil then
    local made, err = M.create(anchor, scoped, session_id)
    if made == nil then return nil, err end
    return { state = "created", side = side, block_id = made.block_id }
  end
  local shown, err = M.show(panel, anchor, scoped, session_id)
  if shown == nil then return nil, err end
  return { state = shown.state, side = side, block_id = shown.block_id }
end

--- One toggle of the right sidebar (the explorer_panel action's core).
--- opts: setup options (command, panel_ratio, panel_refresh); session_id is
--- the action's session (nil lets Rex fill it in). Returns
--- { state = "created"|"shown"|"hidden", block_id } or nil and the reason.
--- Never raises, and never creates a second panel.
function M.toggle(opts, session_id)
  local anchor, aerr = M.anchor(session_id)
  if anchor == nil then return nil, aerr end
  local listed, lerr = call("list_blocks", { session_id = session_id })
  if listed == nil then return nil, lerr end

  local here, detached, elsewhere
  for _, b in ipairs(listed.blocks or {}) do
    if b.label == M.LABEL then
      if b.window_id ~= nil and b.window_id == anchor.window_id then
        if here == nil then here = b end
      elseif b.window_id == nil or b.window_id == "" then
        if detached == nil then detached = b end
      elseif elsewhere == nil then
        elsewhere = b
      end
    end
  end

  -- Placed in the active window (the user may even have focused it) → hide.
  if here ~= nil then
    return M.hide(here, session_id, opts)
  end

  -- A panel hidden in this very tab comes back first, so a marker written
  -- for this window always restores its own block.
  local panel
  local hidden_id = nil
  if anchor.window_id ~= nil and anchor.window_id ~= "" then
    hidden_id = remembered_hidden(opts, session_id, anchor.window_id)
  end
  if hidden_id ~= nil then
    for _, b in ipairs(listed.blocks or {}) do
      if b.block_id == hidden_id and b.label == M.LABEL
        and (b.window_id == nil or b.window_id == "") then
        panel = b
        break
      end
    end
  end

  -- Otherwise a detached panel (or one placed in another window) is moved
  -- here rather than creating a duplicate.
  panel = panel or detached or elsewhere
  if panel == nil then
    local made, err = M.create(anchor, opts, session_id)
    if made == nil then return nil, err end
    return { state = "created", block_id = made.block_id }
  end
  return M.show(panel, anchor, opts, session_id)
end

return M
