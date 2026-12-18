-- The session of a project: found by its label or made with a new window.
--
-- Session per project (spec V3 §7.1): the session's label is the project's
-- slugified name, the convention rex-workspaces holds for repositories. A
-- stored label is only a snapshot, never a liveness claim -- what is live is
-- asked of session.list each time (spec §6.1).

local M = {}

-- The Rex shell block's flavor (verified, spec §3.2).
M.SHELL = "com.superlogical.terminal.shell"

--- What a project is called as a session: its name, slugified to letters,
--- digits and hyphens (session labels carry no spaces or punctuation).
--- "My Project!" and "my-project" are the same session.
function M.label(name)
  local slug = tostring(name or ""):lower():gsub("[^%w]+", "-"):gsub("^-+", ""):gsub("-+$", "")
  if slug == "" then return nil, "no session label from the project's name" end
  return slug
end

-- A rex.call, caught, with its error as a string.
local function call(method, args)
  if type(rex) ~= "table" or type(rex.call) ~= "function" then
    return nil, "rex.call is not available"
  end
  local ok, r, err = pcall(rex.call, method, args or {})
  if not ok then return nil, tostring(r) end
  if r == nil then return nil, tostring(err or (method .. " returned nothing")) end
  return r
end

--- The live sessions, or nil and the reason. The shape is what
--- `rex api call session.list` prints: { sessions = { { session_id, label } } }.
function M.list()
  local listed, err = call("session.list", {})
  if listed == nil then return nil, err end
  return listed.sessions or {}
end

--- The session with the label, or nil when none is live. Also returns the
--- reason a lookup couldn't happen, as the caller decides whether that ends
--- the action or means "closed".
function M.find(label)
  local sessions, err = M.list()
  if sessions == nil then return nil, err end
  for _, s in ipairs(sessions) do
    if s.label == label then return s.session_id end
  end
end

-- The session's first window: one shell in the given directory. The
-- configured layout is a separate window, opened by explorer_layout
-- (layout.lua), so an existing session is never rearranged.
local function layout_of(path)
  local layout = {
    flavor = M.SHELL,
    options = {},
  }
  if path and path ~= "" then layout.options.cwd = path end
  local ok, made = pcall(rex.layout.block, layout)
  if not ok then return nil, tostring(made) end
  if made == nil then return nil, "rex.layout.block returned nothing" end
  return made
end

--- Makes the project's session with its first window. Returns the same
--- result as M.open. Called when find misses; a label taken between the
--- search and the create fails the call, which the caller reports.
---
--- `compose` is a function returning an already-built layout node (layout.lua's
--- M.compose), called only when a session is actually made -- an existing
--- session is never rearranged, and building the layout for one would be work
--- thrown away. A function rather than a node because layout.lua requires this
--- module; calling back avoids the cycle.
function M.create(label, path, compose)
  local layout, err = nil, nil
  if compose ~= nil then layout = compose() end
  if layout == nil then layout, err = layout_of(path) end
  if layout == nil then return nil, err end
  local made, merr = call("session.create", {
    label = label,
    initial_windows = { { layout = layout } },
  })
  if made == nil then return nil, merr end
  local window = (type(made.initial_windows) == "table" and made.initial_windows[1]) or {}
  return {
    session_id = made.session_id,
    window_id = window.window_id,
    block_ids = window.block_ids,
    created = true,
  }
end

--- The live windows (tabs) of a session, or nil and the reason -- from
--- session.view, a server method like session.list, so no attach is needed.
--- The shape is { { window_id, label, ... } }; what else is there is ignored.
function M.windows(session_id)
  local view, err = M.view(session_id)
  if view == nil then return nil, err end
  return view.windows or {}
end

--- The whole session view: the windows, their layouts, and the active window
--- (rex api describe session.view). Returns it, or nil and the reason.
function M.view(session_id)
  local view, err = call("session.view", { session_id = session_id })
  if view == nil then return nil, err end
  return view
end

--- The session's active window id, or nil: the first window when the view
--- names no active one. A view that can't be read is nil and the reason.
function M.active_window(session_id)
  local view, err = M.view(session_id)
  if view == nil then return nil, err end
  if view.active_window_id ~= nil then return view.active_window_id end
  local windows = view.windows or {}
  return windows[1] and windows[1].window_id
end

--- The id of the session's window labelled label, or nil. A window that
--- can't be listed is an error (nil, reason), never "absent": reusing a tab
--- on a guess would duplicate it.
function M.find_window(session_id, label)
  local windows, err = M.windows(session_id)
  if windows == nil then return nil, err end
  for _, w in ipairs(windows) do
    if w.label == label then return w.window_id end
  end
end

-- rex.session.new_window, retried once after session.attach when this app is
-- not attached to the target session (the same step rex-workspaces takes).
local function new_window(params)
  if type(rex) ~= "table" or type(rex.session) ~= "table"
    or type(rex.session.new_window) ~= "function" then
    return nil, "rex.session.new_window is not available"
  end
  local ok, made, err = pcall(rex.session.new_window, params)
  if not ok then return nil, tostring(made) end
  if made == nil and err ~= nil and tostring(err):find("not attached", 1, true) then
    local attached_ok = pcall(rex.call, "session.attach", { session_id = params.session_id })
    if attached_ok then
      ok, made, err = pcall(rex.session.new_window, params)
      if not ok then return nil, tostring(made) end
    end
  end
  if made == nil then return nil, tostring(err or "rex.session.new_window failed") end
  return made
end

--- Opens a tab (a window in Rex's CLI terms) in an existing session with an
--- already-composed layout. Returns { window_id, block_ids } or nil and the
--- reason. Never raises.
function M.new_window(session_id, layout, label, focus)
  if layout == nil then return nil, "no layout to open" end
  local params = { session_id = session_id, layout = layout }
  if label ~= nil and label ~= "" then params.window_label = tostring(label) end
  if focus ~= nil then params.focus = focus end
  local made, err = new_window(params)
  if made == nil then return nil, err end
  return { window_id = made.window_id, block_ids = made.block_ids }
end

--- Opens a tab (a window in Rex's CLI terms) in an existing session: one
--- shell in path, labelled label. Returns { window_id } or nil and the
--- reason. Never raises.
function M.new_tab(session_id, label, path)
  local layout, err = layout_of(path)
  if layout == nil then return nil, err end
  local made, merr = M.new_window(session_id, layout, label)
  if made == nil then return nil, merr end
  return { window_id = made.window_id }
end

--- Splits a block of an existing session (spec §4.3), placing params.layout
--- in a new pane below it. params: { anchor_id?, window_id?, layout, ratio?,
--- focus? }; focus defaults to false -- the status pane must not take focus
--- (plan Task 1.4). Returns { anchor_id, block_ids, split_ids } or nil and
--- the reason. Never raises.
function M.split(session_id, params)
  if type(rex) ~= "table" or type(rex.session) ~= "table"
    or type(rex.session.new_split) ~= "function" then
    return nil, "rex.session.new_split is not available"
  end
  params = params or {}
  if params.layout == nil then return nil, "no layout to place" end
  if (params.anchor_id == nil or params.anchor_id == "")
    and (params.window_id == nil or params.window_id == "") then
    -- Without either, the server would split whatever window is active --
    -- not necessarily the pane the action was run from.
    return nil, "no pane to split: the action has neither a block nor a window"
  end
  local call = {
    session_id = session_id,
    direction = "vertical",
    side = "after",
    layout = params.layout,
    focus = params.focus == true,
  }
  if params.anchor_id ~= nil and params.anchor_id ~= "" then
    call.anchor_id = tostring(params.anchor_id)
  end
  if params.window_id ~= nil and params.window_id ~= "" then
    call.window_id = tostring(params.window_id)
  end
  if params.ratio ~= nil then call.ratio = params.ratio end
  local ok, made, err = pcall(rex.session.new_split, call)
  if not ok then return nil, tostring(made) end
  if made == nil and err ~= nil and tostring(err):find("not attached", 1, true) then
    local attached_ok = pcall(rex.call, "session.attach", { session_id = session_id })
    if attached_ok then
      ok, made, err = pcall(rex.session.new_split, call)
      if not ok then return nil, tostring(made) end
    end
  end
  if made == nil then return nil, tostring(err or "rex.session.new_split failed") end
  return { anchor_id = made.anchor_id, block_ids = made.block_ids, split_ids = made.split_ids }
end

--- The project's session: found by its label, or made when none is live.
--- name is the project's name, path its root (the first window's shell's
--- working directory). Returns { session_id, window_id, created } -- created
--- says the session was made rather than found -- or nil and the reason.
--- Never raises.
function M.open(name, path, compose)
  local label, err = M.label(name)
  if label == nil then return nil, err end
  local found, ferr = M.find(label)
  if found then
    return { session_id = found, created = false }
  end
  -- A lookup that couldn't happen is not "closed": creating then would make
  -- a duplicate. The reason goes back to the caller.
  if found == nil and ferr ~= nil then return nil, ferr end
  return M.create(label, path, compose)
end

return M
