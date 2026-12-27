-- Deterministic unit tests for the rex-explorer Lua adapter.
-- Run with: luajit lua/tests/test_rex_explorer.lua (Lua 5.1 compatible).

package.path = "lua/?.lua;lua/?/init.lua;" .. package.path

local count = 0
local failures = 0

local function reload()
  package.loaded["rex-explorer"] = nil
  package.loaded["rex-explorer.cli"] = nil
  package.loaded["rex-explorer.items"] = nil
  package.loaded["rex-explorer.layout"] = nil
  package.loaded["rex-explorer.sessions"] = nil
  return require("rex-explorer")
end

local function check(cond, msg)
  if not cond then error("FAIL: " .. msg, 2) end
end

local function eq(actual, expected, msg)
  if actual ~= expected then
    error("FAIL: " .. msg .. ": expected " .. tostring(expected) .. ", got " .. tostring(actual), 2)
  end
end

local function test(name, fn)
  local ok, err = pcall(fn)
  if not ok then
    failures = failures + 1
    io.stderr:write("FAIL " .. name .. ": " .. tostring(err) .. "\n")
  else
    count = count + 1
    io.stdout:write("ok " .. count .. " - " .. name .. "\n")
  end
end

local function make_rex()
  local calls = {
    actions = {},
    layout_blocks = {},
    layout_splits = {},
    new_windows = {},
    new_splits = {},
    block_calls = {},
    exec_calls = {},
    json_decodes = {},
    ui_picks = {},
    ui_inputs = {},
    rex_calls = {},
    client_queues = {},
    bindings = {},
    views = {},
    list_blocks_calls = {},
    detaches = {},
    moves = {},
    resizes = {},
  }
  local rex = {}
  rex.action = function(spec)
    calls.actions[#calls.actions + 1] = spec
    return spec
  end
  rex.bind = function(key, action, args)
    calls.bindings[#calls.bindings + 1] = { key = key, action = action, args = args }
    return true
  end
  -- What the cli module runs commands through. The fake captures the argv;
  -- a test sets calls.exec_result -- a string is a successful run's stdout,
  -- a table is a whole exec result (ok/stdout/stderr/code), nil means the
  -- command never ran -- or calls.exec_throws. calls.exec_for (argv) routes
  -- per command and wins when set.
  rex.exec = setmetatable({}, {
    __call = function(_self, argv, _opts)
      calls.exec_calls[#calls.exec_calls + 1] = argv
      if calls.exec_throws then error("exec exploded", 0) end
      if calls.exec_for then
        local r = calls.exec_for(argv)
        if r ~= nil then
          if type(r) == "string" then
            return { ok = true, stdout = r, stderr = "", code = 0 }
          end
          return r
        end
      end
      if calls.exec_result == nil then return nil, "no exec result set" end
      local r = calls.exec_result
      if type(r) == "string" then
        return { ok = true, stdout = r, stderr = "", code = 0 }
      end
      return r
    end,
  })
  rex.json = {
    decode = function(text)
      calls.json_decodes[#calls.json_decodes + 1] = text
      if calls.json_error then error("json exploded", 0) end
      -- calls.json_results maps an output text to the table it decodes to,
      -- so the fixtures need not be written in JSON syntax.
      if calls.json_results ~= nil and calls.json_results[text] ~= nil then
        return calls.json_results[text]
      end
      if calls.json_result ~= nil then return calls.json_result end
      if text == "[]" then return {} end
      return (loadstring("return " .. text))()
    end,
  }
  rex.ui = {
    pick = function(spec)
      calls.ui_picks[#calls.ui_picks + 1] = spec
      -- calls.pick_results queues the answers, each { value = ... } or
      -- { cancelled = true }; calls.pick_result is the fallback for every
      -- call once the queue is empty.
      if calls.pick_results ~= nil and #calls.pick_results > 0 then
        local entry = table.remove(calls.pick_results, 1)
        if entry.cancelled then return nil, "cancelled" end
        if entry.error then return nil, entry.error end
        return entry.value
      end
      if calls.pick_result ~= nil then return calls.pick_result end
      return nil, "cancelled"
    end,
    input = function(spec)
      calls.ui_inputs[#calls.ui_inputs + 1] = spec
      -- calls.input_results queues the answers, each { value = ... } or
      -- { cancelled = true }; calls.input_result is the fallback once the
      -- queue is empty.
      if calls.input_results ~= nil and #calls.input_results > 0 then
        local entry = table.remove(calls.input_results, 1)
        if entry.cancelled then return nil, "cancelled" end
        if entry.error then return nil, entry.error end
        return entry.value
      end
      if calls.input_result ~= nil then return calls.input_result end
      return nil, "cancelled"
    end,
  }
  rex.call = function(method, args)
    calls.rex_calls[#calls.rex_calls + 1] = { method = method, args = args }
    local handler = calls.rex_results and calls.rex_results[method]
    if handler == nil then return nil, "no fake for " .. method end
    return handler(args)
  end
  -- What foregrounding swings: rex.client.queue. The action results say
  -- whether it was attempted (a script has no client_id and is skipped).
  rex.client = {
    queue = function(action, args)
      calls.client_queues[#calls.client_queues + 1] = { action = action, args = args }
      if calls.client_throws then error("client exploded", 0) end
      return true
    end,
  }
  rex.layout = {
    block = function(spec)
      calls.layout_blocks[#calls.layout_blocks + 1] = spec
      if calls.layout_throws then error("layout exploded", 0) end
      -- The real Rex returns { block = spec }; `spec` and `kind` are carried
      -- too so the older assertions can read through the wrapper.
      return { kind = "block", block = spec, spec = spec }
    end,
    -- The verified composition helpers (real Rex returns { split = {...} });
    -- the fake records the call and returns the same shape.
    horizontal = function(ratio, a, b)
      calls.layout_splits[#calls.layout_splits + 1] = {
        direction = "horizontal", ratio = ratio, before = a, after = b }
      if calls.layout_join_throws then error("horizontal exploded", 0) end
      return { split = { direction = "horizontal", ratio = ratio, before = a, after = b } }
    end,
    vertical = function(ratio, a, b)
      calls.layout_splits[#calls.layout_splits + 1] = {
        direction = "vertical", ratio = ratio, before = a, after = b }
      if calls.layout_join_throws then error("vertical exploded", 0) end
      return { split = { direction = "vertical", ratio = ratio, before = a, after = b } }
    end,
  }
  rex.session = {
    new_window = function(params)
      calls.new_windows[#calls.new_windows + 1] = params
      if calls.new_window_throws then error("new_window exploded", 0) end
      if calls.new_window_error then return nil, calls.new_window_error end
      if calls.window_result ~= nil then return calls.window_result end
      return {
        window_id = "window:1",
        session_id = params.session_id,
        window_label = params.window_label,
        block_ids = { "block:1", "block:2" },
      }
    end,
    new_split = function(params)
      calls.new_splits[#calls.new_splits + 1] = params
      if calls.new_split_throws then error("new_split exploded", 0) end
      if calls.new_split_error then return nil, calls.new_split_error end
      if calls.split_result ~= nil then return calls.split_result end
      return {
        anchor_id = params.anchor_id,
        block_ids = { "block:status" },
        split_ids = { "split:1" },
      }
    end,
    view = function(params)
      calls.views[#calls.views + 1] = params
      if calls.view_error then return nil, calls.view_error end
      return calls.view_result or {
        active_window_id = "window:active",
        windows = {
          { window_id = "window:active", focused_block_id = "block:term" },
        },
      }
    end,
    list_blocks = function(params)
      calls.list_blocks_calls[#calls.list_blocks_calls + 1] = params
      if calls.list_blocks_error then return nil, calls.list_blocks_error end
      return calls.list_blocks_result or { blocks = {} }
    end,
    detach_block = function(params)
      calls.detaches[#calls.detaches + 1] = params
      if calls.detach_error then return nil, calls.detach_error end
      return { revision = 2 }
    end,
    move_block = function(params)
      calls.moves[#calls.moves + 1] = params
      if calls.move_error then return nil, calls.move_error end
      return { created_split_id = "split:2" }
    end,
    resize_pane = function(params)
      calls.resizes[#calls.resizes + 1] = params
      if calls.resize_error then return nil, calls.resize_error end
      return { revision = 3 }
    end,
  }
  rex.block = {
    call = function(flavor, method, params)
      calls.block_calls[#calls.block_calls + 1] = {
        flavor = flavor,
        method = method,
        params = params,
      }
      if calls.process_error then return nil, calls.process_error end
      return calls.process or {}
    end,
  }
  return rex, calls
end

local function load_with_rex()
  local rex, calls = make_rex()
  _G.rex = rex
  local M = reload()
  return M, calls
end

-- ---------------------------------------------------------------------------
-- V3 Task 1.1: cli.lua — login-shell spawn, decode, typed error tables.
-- ---------------------------------------------------------------------------

local function load_cli()
  local rex, calls = make_rex()
  _G.rex = rex
  local cli = require("rex-explorer.cli")
  return cli, calls
end

test("cli.run spawns the CLI through a login shell", function()
  local cli, calls = load_cli()
  calls.exec_result = "[]"
  local decoded, err = cli.run({ "list", "--format", "json" })
  eq(type(decoded), "table", "empty array decoded to a table")
  eq(#decoded, 0, "empty array decoded empty")
  eq(next(decoded), nil, "empty array has no entries")
  eq(err, nil, "no error")
  eq(#calls.exec_calls, 1, "one exec call")
  local argv = calls.exec_calls[1]
  eq(argv[1], "sh", "argv[1] is sh")
  eq(argv[2], "-c", "argv[2] is -c")
  eq(argv[3], [[exec "${SHELL:-sh}" -lc "$1"]], "login-shell exec pattern")
  -- sh -c puts the slot after the script at $0 and the next at $1, so a
  -- placeholder name fills $0 and the whole quoted command string is $1;
  -- without the placeholder the command lands in $0 and the shell runs
  -- nothing (found live; the real-shell form is verified against `sh -c`).
  eq(argv[4], "rex-explorer", "argv[4] is the $0 placeholder, not the command")
  eq(argv[5], "'rex-explorer' 'list' '--format' 'json'", "quoted command string as $1")
  eq(#argv, 5, "no extra argv entries")
  eq(calls.json_decodes[1], "[]", "output decoded with rex.json.decode")
end)

test("cli.argv quotes every word for the login shell", function()
  local cli = load_cli()
  local argv = cli.argv("rex-explorer", { "add", "/tmp/a b", "it's" })
  eq(argv[5], [['rex-explorer' 'add' '/tmp/a b' 'it'\''s']], "spaces and quotes survive as one word each")
end)

test("cli.run honors command option and REX_EXPLORER_BIN env override", function()
  local cli, calls = load_cli()
  calls.exec_result = "[]"
  cli.run({}, { command = "my-rex-explorer" })
  eq(calls.exec_calls[1][5], "'my-rex-explorer'", "opts.command wins over default")

  calls.exec_calls = {}
  local real_getenv = cli.getenv
  cli.getenv = function(name)
    if name == "REX_EXPLORER_BIN" then return "env-rex-explorer" end
    return real_getenv(name)
  end
  cli.run({})
  cli.getenv = real_getenv
  eq(calls.exec_calls[1][5], "'env-rex-explorer'", "env override wins over opts")
end)

test("cli.run prefers rex.exec.session when present", function()
  local rex, calls = make_rex()
  _G.rex = rex
  local cli = require("rex-explorer.cli")
  local session_execs = {}
  rex.exec.session = function(argv, _opts)
    session_execs[#session_execs + 1] = argv
    return { ok = true, output = "[]" }
  end
  local decoded = cli.run({})
  eq(type(decoded), "table", "decoded via session exec")
  eq(#decoded, 0, "session exec output decoded empty")
  eq(#session_execs, 1, "session exec used")
  eq(#calls.exec_calls, 0, "plain rex.exec not used when session exec exists")
end)

test("cli.run with load context skips rex.exec.session and uses rex.exec", function()
  local rex, calls = make_rex()
  _G.rex = rex
  local cli = require("rex-explorer.cli")
  local session_calls = 0
  rex.exec.session = function()
    session_calls = session_calls + 1
    error("rex.exec.session: there is no session to run the command in.", 0)
  end
  calls.exec_result = "[]"
  local decoded, err = cli.run({}, { context = "load" })
  eq(type(decoded), "table", "decoded via plain rex.exec")
  eq(err, nil, "no error at load")
  eq(session_calls, 0, "rex.exec.session not called in load context")
  eq(#calls.exec_calls, 1, "plain rex.exec used in load context")
end)

test("cli.run falls back to rex.exec when rex.exec.session has no session", function()
  local rex, calls = make_rex()
  _G.rex = rex
  local cli = require("rex-explorer.cli")
  local session_calls = 0
  rex.exec.session = function()
    session_calls = session_calls + 1
    error("rex.exec.session: there is no session to run the command in.", 0)
  end
  calls.exec_result = "[]"
  local decoded, err = cli.run({})
  eq(type(decoded), "table", "decoded via fallback")
  eq(err, nil, "no error after fallback")
  eq(session_calls, 1, "session exec tried first")
  eq(#calls.exec_calls, 1, "plain rex.exec retried once")
end)

test("cli.run falls back when rex.exec.session returns a no-session error", function()
  local rex, calls = make_rex()
  _G.rex = rex
  local cli = require("rex-explorer.cli")
  rex.exec.session = function()
    return nil, "there is no session to run the command in"
  end
  calls.exec_result = "[]"
  local decoded, err = cli.run({})
  eq(type(decoded), "table", "decoded via fallback")
  eq(err, nil, "no error after returned-error fallback")
  eq(#calls.exec_calls, 1, "plain rex.exec retried once")
end)

test("cli.run falls back when rex.exec.session cannot make API calls", function()
  local rex, calls = make_rex()
  _G.rex = rex
  local cli = require("rex-explorer.cli")
  local session_calls = 0
  rex.exec.session = function()
    session_calls = session_calls + 1
    error("rex.exec.session: this script cannot make API calls, so it cannot create a terminal.", 0)
  end
  calls.exec_result = "[]"
  local decoded, err = cli.run({})
  eq(type(decoded), "table", "decoded via fallback")
  eq(err, nil, "no error after API-call fallback")
  eq(session_calls, 1, "session exec tried first")
  eq(#calls.exec_calls, 1, "plain rex.exec retried once")
end)

test("cli.run does not fall back for other rex.exec.session failures", function()
  local rex, calls = make_rex()
  _G.rex = rex
  local cli = require("rex-explorer.cli")
  rex.exec.session = function()
    error("rex.exec.session: remote session unreachable", 0)
  end
  calls.exec_result = "[]"
  local decoded, err = cli.run({})
  eq(decoded, nil, "no fallback result")
  eq(err.kind, "spawn", "session failure surfaced")
  check(tostring(err.detail):find("remote session unreachable", 1, true) ~= nil,
    "original failure carried")
  eq(#calls.exec_calls, 0, "plain rex.exec never called for a non-context failure")
end)

test("cli.run does not fall back for a generic nonzero session exit", function()
  local rex, calls = make_rex()
  _G.rex = rex
  local cli = require("rex-explorer.cli")
  rex.exec.session = function()
    return { ok = false, output = "Error: permission denied", code = 3 }
  end
  calls.exec_result = "[]"
  local decoded, err = cli.run({})
  eq(decoded, nil, "no fallback result")
  eq(err.kind, "exit", "session exit surfaced")
  check(tostring(err.detail):find("permission denied", 1, true) ~= nil,
    "original failure carried")
  eq(#calls.exec_calls, 0, "plain rex.exec never called for a generic exit")
end)

test("cli.run does not surface the no-session warning when the fallback fails", function()
  local rex, calls = make_rex()
  _G.rex = rex
  local cli = require("rex-explorer.cli")
  rex.exec.session = function()
    error("rex.exec.session: there is no session to run the command in.", 0)
  end
  calls.exec_result = { ok = false, stdout = "", stderr = "Error: real failure", code = 2 }
  local decoded, err = cli.run({})
  eq(decoded, nil, "no decode on fallback failure")
  eq(err.kind, "exit", "exit error from the fallback")
  check(tostring(err.detail):find("real failure", 1, true) ~= nil, "fallback failure carried")
  check(tostring(err.detail):find("no session", 1, true) == nil, "session warning not surfaced")
end)

test("cli.run on nonzero exit returns an exit error table, never raises", function()
  local cli, calls = load_cli()
  calls.exec_result = { ok = false, stdout = "", stderr = "Error: project not found: ghost", code = 1 }
  local decoded, err = cli.run({ "info", "ghost", "--format", "json" })
  eq(decoded, nil, "no decode on failure")
  eq(type(err), "table", "error is a table")
  eq(err.kind, "exit", "exit kind")
  check(tostring(err.detail):find("project not found", 1, true) ~= nil, "stderr carried in detail")
  eq(#calls.json_decodes, 0, "no decode attempted")
  local rendered = cli.render(err)
  check(rendered:find("the rex-explorer CLI failed", 1, true) ~= nil, "rendered line names the CLI")
  check(rendered:find("project not found", 1, true) ~= nil, "rendered line carries the reason")
end)

test("cli.run on missing binary returns a spawn error table", function()
  local cli, calls = load_cli()
  calls.exec_result = nil
  local decoded, err = cli.run({ "list" })
  eq(decoded, nil, "no result")
  eq(err.kind, "spawn", "spawn kind")
  check(type(err.detail) == "string" and #err.detail > 0, "spawn detail carries reason")
  local rendered = cli.render(err)
  check(rendered:find("can't run the rex-explorer CLI", 1, true) ~= nil, "rendered spawn line")
end)

test("cli.run on bad JSON returns a decode error table, no raise", function()
  local cli, calls = load_cli()
  calls.exec_result = "<html>totally not json</html>"
  local decoded, err = cli.run({ "list", "--format", "json" })
  eq(decoded, nil, "no result on bad JSON")
  eq(err.kind, "decode", "decode kind")
  check(
    tostring(err.detail):find("unexpected output from rex-explorer", 1, true) ~= nil,
    "decode detail names the binary"
  )
  check(
    tostring(err.detail):find("totally not json", 1, true) ~= nil,
    "decode detail carries the output"
  )
end)

test("cli.run when rex.json.decode throws returns a decode error, no raise", function()
  local cli, calls = load_cli()
  calls.exec_result = "[{}"
  calls.json_error = true
  local decoded, err = cli.run({})
  eq(decoded, nil, "no result when decode throws")
  eq(err.kind, "decode", "decode kind")
end)

test("cli.run without rex.json returns a decode error", function()
  local rex, calls = make_rex()
  rex.json = nil
  _G.rex = rex
  local cli = require("rex-explorer.cli")
  calls.exec_result = "[]"
  local decoded, err = cli.run({})
  eq(decoded, nil, "no result without json")
  eq(err.kind, "decode", "decode kind")
  check(tostring(err.detail):find("rex.json.decode is missing", 1, true) ~= nil, "reason named")
end)

test("cli.run without any rex exec returns a spawn error, no raise", function()
  _G.rex = nil
  local cli = require("rex-explorer.cli")
  local decoded, err = cli.run({})
  eq(decoded, nil, "no result without rex")
  eq(err.kind, "spawn", "spawn kind")
  check(type(err.detail) == "string" and #err.detail > 0, "spawn detail present")
end)

test("cli.run passes the exec timeout through", function()
  local cli, calls = load_cli()
  calls.exec_result = "[]"
  cli.run({})
  local seen = {}
  local real_exec = _G.rex.exec
  _G.rex.exec = function(argv, opts)
    seen.opts = opts
    return real_exec(argv, opts)
  end
  cli.run({})
  _G.rex.exec = real_exec
  eq(seen.opts.timeout, 20, "timeout passed to exec")
end)

test("cli.fail surfaces the message through rex.ui.input confirm and returns ok=false", function()
  local cli, calls = load_cli()
  calls.exec_result = "not json"
  local _, err = cli.run({})
  local res = cli.fail(err)
  eq(res.ok, false, "fail returns ok=false")
  check(type(res.error) == "string" and #res.error > 0, "fail returns error string")
  eq(#calls.ui_inputs, 1, "one ui.input call")
  local spec = calls.ui_inputs[1]
  eq(spec.title, "rex-explorer", "input title")
  eq(spec.confirm, cli.render(err), "confirm carries the rendered error")
  eq(#calls.ui_picks, 0, "no pick call")
end)

test("cli.fail never raises even when rex.ui.input throws", function()
  local cli, calls = load_cli()
  _G.rex.ui.input = function() error("ui exploded", 0) end
  local res = cli.fail("some failure")
  eq(res.ok, false, "still returns ok=false")
  eq(res.error, "some failure", "message carried")
end)

test("cli.fail with no Rex UI returns ok=false without raising", function()
  _G.rex = nil
  local cli = require("rex-explorer.cli")
  local res = cli.fail("no rex")
  eq(res.ok, false, "ok false")
  eq(res.error, "no rex", "error carried")
end)

-- ---------------------------------------------------------------------------
-- V3 Task 1.1: items.lua — picker row assembly from listing rows.
-- ---------------------------------------------------------------------------

local function load_items()
  local rex, calls = make_rex()
  _G.rex = rex
  local items = require("rex-explorer.items")
  return items
end

local ROW = {
  id = "prj-1",
  name = "sandx",
  description = nil,
  root_path = "/Users/x/Projects/sandx",
  created_at = "2026-12-01T00:00:00Z",
  updated_at = "2026-12-01T00:00:00Z",
  last_opened_at = "2026-12-10T00:00:00Z",
  favorite = true,
  available = true,
  metadata = nil,
  open = { session_label = "sandx" },
}

test("items.join keeps the parts that are there", function()
  local items = load_items()
  eq(items.join(" · ", "main", nil, "", "modified"), "main · modified", "nil and empty dropped")
  eq(items.join(" · ", nil, nil), nil, "all nil gives nil")
  eq(items.join(" · ", "a", "b", "c"), "a · b · c", "all kept")
end)

test("items.make_project_item maps an open project row", function()
  local items = load_items()
  local item = items.make_project_item(ROW)
  eq(item.id, "prj-1", "id")
  eq(item.title, "sandx", "title = name")
  eq(item.icon, "terminal", "icon terminal when open")
  eq(item.subtitle, "in sandx", "subtitle carries the session label")
  check(item.detail ~= nil and item.detail ~= "", "detail present")
  check(item.detail:find("/Users/x/Projects/sandx", 1, true) ~= nil, "detail carries the path")
  check(item.detail:find("opened", 1, true) ~= nil, "detail carries last-opened")
end)

test("items.make_project_item maps a closed project row", function()
  local items = load_items()
  local row = {}
  for k, v in pairs(ROW) do row[k] = v end
  row.open = nil
  row.last_opened_at = nil
  local item = items.make_project_item(row)
  eq(item.icon, "folder", "icon folder when closed")
  eq(item.subtitle, nil, "no subtitle without facts or a session")
  eq(item.detail, "/Users/x/Projects/sandx", "detail is the path alone")
end)

test("items.make_project_item maps a row with null open and favorite off", function()
  local items = load_items()
  local row = {}
  for k, v in pairs(ROW) do row[k] = v end
  row.open = nil
  row.favorite = false
  local item = items.make_project_item(row)
  eq(item.icon, "folder", "null open means closed")
  eq(item.id, "prj-1", "id still carried")
end)

test("items.make_project_item counts repositories from facts", function()
  local items = load_items()
  local row = {}
  for k, v in pairs(ROW) do row[k] = v end
  row.open = nil
  row.last_opened_at = nil
  row.facts = { repositories = { { name = "a" }, { name = "b" }, { name = "c" } } }
  local item = items.make_project_item(row)
  check(item.detail:find("3 repos", 1, true) ~= nil, "plural repos count")
  row.facts.repositories = { { name = "a" } }
  item = items.make_project_item(row)
  check(item.detail:find("1 repo", 1, true) ~= nil, "singular repo count")
end)

test("items.make_project_item joins fact subtitle and detail parts when present", function()
  local items = load_items()
  local row = {}
  for k, v in pairs(ROW) do row[k] = v end
  row.facts = {
    subtitle_parts = { "main", "modified" },
    detail_parts = { "2 repos" },
  }
  local item = items.make_project_item(row)
  eq(item.subtitle, "main · modified · in sandx", "facts parts then the session")
  check(item.detail:find("2 repos", 1, true) ~= nil, "the facts' own detail part is joined in")

  -- Rows without a facts key (the current CLI, before V3.2's --facts) keep
  -- the old shape.
  local plain = items.make_project_item(ROW)
  eq(plain.subtitle, "in sandx", "no facts leaves the session line")
end)

test("items.project_items maps every row in order", function()
  local items = load_items()
  local rows = { ROW, ROW }
  rows[2] = {}
  for k, v in pairs(ROW) do rows[2][k] = v end
  rows[2].id = "prj-2"
  rows[2].open = nil
  local list = items.project_items(rows)
  eq(#list, 2, "one item per row")
  eq(list[1].id, "prj-1", "order preserved")
  eq(list[2].id, "prj-2", "order preserved 2")
  eq(list[1].icon, "terminal", "first open")
  eq(list[2].icon, "folder", "second closed")
  eq(#items.project_items(nil), 0, "no rows gives no items")
  eq(#items.project_items({}), 0, "empty rows gives empty items")
end)

-- ---------------------------------------------------------------------------
-- V3 Task 1.1: sessions.lua — find-or-create by slugified label.
-- ---------------------------------------------------------------------------

local function load_sessions()
  local rex, calls = make_rex()
  _G.rex = rex
  local sessions = require("rex-explorer.sessions")
  return sessions, calls
end

test("sessions.label slugifies the project name", function()
  local sessions = load_sessions()
  eq(sessions.label("My Project!"), "my-project", "spaces and punctuation to hyphens")
  eq(sessions.label("sandx"), "sandx", "plain name unchanged")
  eq(sessions.label("A  --  B"), "a-b", "runs of non-word chars collapse")
  eq(sessions.label("!!!"), nil, "nothing left gives nil")
  check((select(2, sessions.label(""))):find("no session label", 1, true) ~= nil, "reason given")
end)

test("sessions.find matches the label among live sessions", function()
  local sessions, calls = load_sessions()
  calls.rex_results = {
    ["session.list"] = function()
      return { sessions = {
        { session_id = "session:a", label = "other" },
        { session_id = "session:b", label = "sandx" },
      } }
    end,
  }
  eq(sessions.find("sandx"), "session:b", "found by label")
  eq(sessions.find("ghost"), nil, "missing label gives nil")
end)

test("sessions.open finds the session and never creates", function()
  local sessions, calls = load_sessions()
  calls.rex_results = {
    ["session.list"] = function()
      return { sessions = { { session_id = "session:b", label = "sandx" } } }
    end,
  }
  local opened = sessions.open("sandx", "/Users/x/Projects/sandx")
  check(opened ~= nil, "open returns a result")
  eq(opened.session_id, "session:b", "found session id")
  eq(opened.created, false, "not created")
  local methods = {}
  for _, c in ipairs(calls.rex_calls) do methods[#methods + 1] = c.method end
  eq(#methods, 1, "only session.list called")
  eq(methods[1], "session.list", "no create call")
end)

test("sessions.open with no live match creates via session.create once", function()
  local sessions, calls = load_sessions()
  calls.rex_results = {
    ["session.list"] = function() return { sessions = {} } end,
    ["session.create"] = function(args)
      return {
        session_id = "session:new",
        initial_windows = { { window_id = "window:w1", block_ids = { "block:b1" }, revision = 1 } },
      }
    end,
  }
  local opened = sessions.open("SandX", "/Users/x/Projects/sandx")
  check(opened ~= nil, "open returns a result")
  eq(opened.session_id, "session:new", "created session id")
  eq(opened.window_id, "window:w1", "created window id")
  eq(opened.created, true, "created flag")
  local creates = 0
  for _, c in ipairs(calls.rex_calls) do
    if c.method == "session.create" then
      creates = creates + 1
      eq(c.args.label, "sandx", "create uses slugified label")
      eq(#c.args.initial_windows, 1, "one initial window")
      -- The fake rex.layout.block returns { kind = "block", spec = spec };
      -- the real Rex returns the layout itself, so this reads through it.
      local layout = c.args.initial_windows[1].layout
      local opts = (layout.options or (layout.spec and layout.spec.options)) or {}
      eq(opts.cwd, "/Users/x/Projects/sandx", "window shell in project root")
    end
  end
  eq(creates, 1, "exactly one create call")
end)

test("sessions.open opens a new session with the composed layout", function()
  local sessions, calls = load_sessions()
  calls.rex_results = {
    ["session.list"] = function() return { sessions = {} } end,
    ["session.create"] = function(args)
      return {
        session_id = "session:new",
        initial_windows = { { window_id = "window:w1", block_ids = { "block:b1" }, revision = 1 } },
      }
    end,
  }
  local composed = { split = { direction = "horizontal" } }
  local built = 0
  local opened = sessions.open("SandX", "/Users/x/Projects/sandx", function()
    built = built + 1
    return composed
  end)
  eq(built, 1, "the layout is built once, only because the session was made")
  check(opened ~= nil, "open returns a result")
  for _, c in ipairs(calls.rex_calls) do
    if c.method == "session.create" then
      eq(c.args.initial_windows[1].layout, composed,
        "the session opens with the configured layout, not the bare shell")
    end
  end
end)

test("sessions.open falls back to the bare shell without a composed layout", function()
  local sessions, calls = load_sessions()
  calls.rex_results = {
    ["session.list"] = function() return { sessions = {} } end,
    ["session.create"] = function(args)
      return {
        session_id = "session:new",
        initial_windows = { { window_id = "window:w1", block_ids = { "block:b1" } } },
      }
    end,
  }
  local opened = sessions.open("SandX", "/Users/x/Projects/sandx")
  check(opened ~= nil, "open returns a result")
  for _, c in ipairs(calls.rex_calls) do
    if c.method == "session.create" then
      check(c.args.initial_windows[1].layout ~= nil, "a layout is still given")
      check(#calls.layout_splits == 0, "no split composed for the bare shell")
    end
  end
end)

test("sessions.open surfaces a session.list failure instead of creating", function()
  local sessions, calls = load_sessions()
  -- No fake for session.list: rex.call returns nil, "no fake for ...".
  local opened, err = sessions.open("sandx", "/p")
  eq(opened, nil, "no result on lookup failure")
  check(type(err) == "string" and #err > 0, "reason returned")
  for _, c in ipairs(calls.rex_calls) do
    check(c.method ~= "session.create", "no create when the lookup failed")
  end
end)

test("sessions.open never raises when rex.call throws", function()
  local sessions, calls = load_sessions()
  _G.rex.call = function() error("rex.call exploded", 0) end
  local opened, err = sessions.open("sandx", "/p")
  eq(opened, nil, "no result")
  check(tostring(err):find("rex.call exploded", 1, true) ~= nil, "throw captured as reason")
end)

test("sessions.create uses a shell block layout via rex.layout.block", function()
  local sessions, calls = load_sessions()
  calls.rex_results = {
    ["session.create"] = function(args)
      return { session_id = "session:x", initial_windows = { { window_id = "window:1" } } }
    end,
  }
  sessions.create("sandx", "/Users/x/p")
  eq(#calls.layout_blocks, 1, "one layout block built")
  local layout = calls.layout_blocks[1]
  eq(layout.flavor, "com.superlogical.terminal.shell", "shell flavor")
  eq(layout.options.cwd, "/Users/x/p", "cwd is the project root")
  local create_args
  for _, c in ipairs(calls.rex_calls) do
    if c.method == "session.create" then create_args = c.args end
  end
  eq(create_args.label, "sandx", "session label set")
  -- The fake rex.layout.block returns { kind = "block", spec = spec }; the
  -- real Rex returns the layout itself, so this reads through the wrapper.
  local layout = create_args.initial_windows[1].layout
  eq((layout.flavor or layout.spec.flavor), "com.superlogical.terminal.shell", "layout passed")
end)

-- ---------------------------------------------------------------------------
-- V3 Task 1.2: items — favorites-first ordering and repository rows.
-- ---------------------------------------------------------------------------

test("items.ordered_project_items puts favorites first, then recency", function()
  local items = load_items()
  local rows = {
    { id = "old", name = "old", favorite = false, last_opened_at = "2026-12-01T00:00:00Z" },
    { id = "fav-old", name = "fav-old", favorite = true, last_opened_at = "2026-12-02T00:00:00Z" },
    { id = "new", name = "new", favorite = false, last_opened_at = "2026-12-15T00:00:00Z" },
    { id = "fav-new", name = "fav-new", favorite = true, last_opened_at = "2026-12-14T00:00:00Z" },
    { id = "never", name = "never", favorite = false, last_opened_at = nil },
  }
  local list = items.ordered_project_items(rows)
  local ids = {}
  for i, item in ipairs(list) do ids[i] = item.id end
  eq(table.concat(ids, ","), "fav-new,fav-old,new,old,never", "favorites, each by recency, then the rest")
  eq(rows[1].id, "old", "the rows are not reordered")
end)

test("items.ordered_project_items keeps the CLI order on ties", function()
  local items = load_items()
  local rows = {
    { id = "a", name = "a", favorite = false },
    { id = "b", name = "b", favorite = false },
    { id = "c", name = "c", favorite = true },
    { id = "d", name = "d", favorite = true },
  }
  local list = items.ordered_project_items(rows)
  eq(list[1].id, "c", "first favorite stays first")
  eq(list[2].id, "d", "second favorite stays second")
  eq(list[3].id, "a", "unopened keep their order")
  eq(list[4].id, "b", "unopened keep their order 2")
  eq(#items.ordered_project_items(nil), 0, "no rows gives no items")
end)

 local FILES = {
  project_id = "prj-a",
  project_name = "sandx",
  root_path = "/Users/x/Projects/sandx",
  query = nil,
  files = { "src/lib.rs", "README.md" },
  total = 2,
  truncated = false,
}

local OPEN_FILE = {
  ok = true,
  project_id = "prj-a",
  root_path = "/Users/x/Projects/sandx",
  path = "src/lib.rs",
  viewer_block_id = "block:viewer",
  reused = false,
}

local REPOS = {
  {
    id = "repo-1",
    root_path = "/Users/x/Projects/sandx/control-api",
    remote_url = "git@example.com:sandx/control-api.git",
    default_branch = "main",
    created_at = "2026-12-15T10:30:00.123456Z",
    updated_at = "2026-12-15T10:30:00.123456Z",
  },
  {
    id = "repo-2",
    root_path = "/Users/x/Projects/sandx/node-agent/",
    remote_url = nil,
    default_branch = nil,
    created_at = "2026-12-15T10:30:00.123456Z",
    updated_at = "2026-12-15T10:30:00.123456Z",
  },
}

test("items.make_repo_item maps a repository row", function()
  local items = load_items()
  local item = items.make_repo_item(REPOS[1])
  eq(item.id, "repo-1", "id")
  eq(item.title, "control-api", "title is the directory name")
  eq(item.subtitle, "main", "subtitle is the default branch")
  eq(item.icon, "branch", "branch icon")
  check(item.detail:find("/Users/x/Projects/sandx/control-api", 1, true) ~= nil, "detail carries the path")

  local bare = items.make_repo_item(REPOS[2])
  eq(bare.title, "node-agent", "trailing slash trimmed")
  eq(bare.subtitle, nil, "no default branch gives no subtitle")
end)

test("items.repo_items maps every repository row in order", function()
  local items = load_items()
  local list = items.repo_items(REPOS)
  eq(#list, 2, "one item per row")
  eq(list[1].title, "control-api", "order preserved")
  eq(list[2].title, "node-agent", "order preserved 2")
  eq(#items.repo_items(nil), 0, "no rows gives no items")
end)

-- ---------------------------------------------------------------------------
-- V3 Task 1.2: explorer_open and explorer_open_repo actions.
-- ---------------------------------------------------------------------------

local PROJECT_ROWS = {
  {
    id = "prj-a",
    name = "sandx",
    root_path = "/Users/x/Projects/sandx",
    last_opened_at = "2026-12-10T00:00:00Z",
    favorite = false,
    open = nil,
  },
  {
    id = "prj-b",
    name = "other",
    root_path = "/Users/x/Projects/other",
    last_opened_at = nil,
    favorite = true,
    open = { session_label = "other" },
  },
}

-- The load_with_rex plus the fixture outputs the two actions read: the
-- listing, the repo listing, a project record for `open --rex`, and the live
-- session list. A test overrides what it needs on the returned calls table.
local function load_actions(overrides)
  local M, calls = load_with_rex()
  overrides = overrides or {}
  local text_for = {
    list = overrides.list or PROJECT_ROWS,
    repos = overrides.repos or REPOS,
    add = overrides.add or {
      id = "prj-new", name = "newproject", root_path = "/typed/path", favorite = false },
    open = overrides.open or { id = "prj-a", name = "sandx", root_path = "/Users/x/Projects/sandx" },
    repo_add = overrides.repo_add or {
      id = "repo-new", root_path = "/Users/x/Projects/sandx/api", default_branch = nil },
    remove = overrides.remove or { ok = true, action = "remove", id = "prj-a" },
    rename = overrides.rename or {
      id = "prj-a", name = "sandx-v3", root_path = "/Users/x/Projects/sandx", favorite = false },
     favorite = overrides.favorite or {
       id = "prj-a", name = "sandx", root_path = "/Users/x/Projects/sandx", favorite = true },
     files = overrides.files or FILES,
     open_file = overrides.open_file or OPEN_FILE,
     git_open = overrides.git_open or {
       layer_id = "layer:git", block_id = "block:git", created = true },
   }
  local outputs = {
    list = "LIST",
    repos = "REPOS",
    add = "ADD",
    open = "OPEN",
    repo_add = "REPO_ADD",
     remove = "REMOVE",
     rename = "RENAME",
     favorite = "FAVORITE",
     files = "FILES",
     open_file = "OPEN_FILE",
     git_open = "GIT_OPEN",
   }
  calls.json_results = {}
  for key, text in pairs(outputs) do calls.json_results[text] = text_for[key] end
  local route_default = function(argv)
    local joined = table.concat(argv, " ")
    -- The repo commands are checked before the project ones: their argv
    -- carries both words.
    if joined:find("'repo' 'list'", 1, true) then return outputs.repos end
    if joined:find("'repo' 'add'", 1, true) then return outputs.repo_add end
     -- setup's own pass over the plugins' palette actions (V3 §8.1).
     if joined:find("'plugin' 'actions'", 1, true) then return "[]" end
     if joined:find("'git-workspace-open'", 1, true) then return outputs.git_open end
     if joined:find("'open-file'", 1, true) then return outputs.open_file end
     if joined:find("'files'", 1, true) then return outputs.files end
     if joined:find("'remove'", 1, true) then return outputs.remove end
    if joined:find("'rename'", 1, true) then return outputs.rename end
    if joined:find("'favorite'", 1, true) then return outputs.favorite end
    if joined:find("'list'", 1, true) then return outputs.list end
    if joined:find("'add'", 1, true) then return outputs.add end
    if joined:find("'open'", 1, true) then return outputs.open end
    return nil
  end
  calls.exec_for = overrides.exec_for or route_default
  -- An override may handle only its own command; everything else falls back
  -- to the default routing so action paths that chain commands keep working.
  local override_exec_for = overrides.exec_for
  if override_exec_for ~= nil then
    calls.exec_for = function(argv)
      local r = override_exec_for(argv)
      if r ~= nil then
        if type(r) == "string" then
          return { ok = true, stdout = r, stderr = "", code = 0 }
        end
        return r
      end
      return route_default(argv)
    end
  end
  calls.rex_results = overrides.rex_results or {
    ["session.list"] = function()
      return { sessions = overrides.sessions or {} }
    end,
    ["session.create"] = function()
      return {
        session_id = "session:made",
        initial_windows = { { window_id = "window:first" } },
      }
    end,
    ["session.view"] = function()
      return { windows = overrides.windows or {} }
    end,
  }
  -- The ctx a Rex app hands an action that it ran (client_id is what lets
  -- the action switch what the app shows; block_id is the pane it ran in).
  local defaults = {
    opts = {},
    ctx = {
      session_id = "session:here",
      block_id = "block:here",
      window_id = "window:here",
      client_id = "client:1",
    },
  }
  for k, v in pairs(defaults) do if overrides[k] == nil then overrides[k] = v end end
  -- setup itself makes one CLI call (the plugins' palette actions, V3
  -- §8.1). It is kept apart so the per-test exec assertions stay about what
  -- the action did, not what loading the catalog did.
  M.setup(overrides.opts)
  calls.setup_exec_calls = calls.exec_calls
  calls.exec_calls = {}
  return M, calls, overrides
end

-- The argv of every exec call, as one string, for asserting what the CLI saw.
local function exec_joined(calls)
  local parts = {}
  for i, argv in ipairs(calls.exec_calls) do parts[i] = table.concat(argv, " ") end
  return table.concat(parts, " || ")
end

test("panel shortcut defaults per platform: Cmd+Shift+E on macOS, Ctrl+Shift+E elsewhere", function()
  local M = load_with_rex()
  eq(M.default_panel_key("macos"), "cmd+shift+e", "macOS takes VS Code's Focus on Explorer chord")
  eq(M.default_panel_key("windows"), "ctrl+shift+e", "Windows keeps the same chord with Ctrl")
  eq(M.default_panel_key("linux"), "ctrl+shift+e", "Linux takes the Ctrl+Shift+E default")
end)

test("setup binds only explorer_panel by default; the sidebar menu has no default shortcut", function()
  local M, calls = load_actions()
  eq(#calls.bindings, 1, "only the toggle binding is registered")
  eq(calls.bindings[1].action, "explorer_panel", "toggles the panel")
  local os_name = (type(jit) == "table" and jit.os == "OSX") and "macos" or "linux"
  eq(calls.bindings[1].key, M.default_panel_key(os_name), "platform-native toggle chord on this host")
  eq(calls.bindings[1].args, nil, "the toggle action takes no arguments")
  local registered = false
  for _, action in ipairs(calls.actions) do
    if action.name == "explorer_panel_menu" then registered = true end
  end
  eq(registered, true, "the menu action stays registered without a default bind")
end)

test("setup panel_key and panel_menu_key override or opt in", function()
  local _, calls = load_actions({ opts = { panel_key = "alt+b" } })
  eq(#calls.bindings, 1, "custom toggle with no default menu binding")
  eq(calls.bindings[1].key, "alt+b", "custom toggle chord wins")
  eq(calls.bindings[1].action, "explorer_panel", "still toggles the panel")

  local _, off = load_actions({ opts = { panel_key = false } })
  eq(#off.bindings, 0, "false disables the toggle shortcut")
  local _, empty = load_actions({ opts = { panel_key = "", panel_menu_key = "" } })
  eq(#empty.bindings, 0, "empty strings disable both shortcuts")
  local _, menu_off = load_actions({ opts = { panel_menu_key = false } })
  eq(#menu_off.bindings, 1, "false leaves only the toggle shortcut")
  eq(menu_off.bindings[1].action, "explorer_panel", "toggle shortcut stays")
  local _, menu_only = load_actions({ opts = { panel_menu_key = "alt+m" } })
  eq(#menu_only.bindings, 2, "opt-in menu plus the default toggle")
  eq(menu_only.bindings[1].action, "explorer_panel", "toggle comes first")
  eq(menu_only.bindings[2].key, "alt+m", "custom menu chord wins")
  eq(menu_only.bindings[2].action, "explorer_panel_menu", "still opens the menu")
end)

test("setup without rex.bind registers actions but skips the shortcut", function()
  local rex, calls = make_rex()
  rex.bind = nil
  _G.rex = rex
  local M = reload()
  M.setup({})
  eq(#calls.bindings, 0, "no binding without rex.bind")
  eq(#calls.actions, 23, "actions still registered")
  eq(M.degraded, false, "not degraded by the missing binding")
end)

test("setup registers the V3 action catalog", function()
  local M, calls = load_actions()
  eq(#calls.actions, 23, "twenty-three actions registered")
  local names = {}
  for i, a in ipairs(calls.actions) do names[i] = a.name end
  eq(table.concat(names, ","),
    "explorer_open,explorer_open_repo,explorer_new,explorer_add_repo,explorer_remove,explorer_rename,explorer_favorite,explorer_panel,explorer_panel_select,explorer_panel_menu,explorer_status,explorer_file_open,explorer_layout,explorer_discover,explorer_refresh,explorer_session_switch,explorer_session_new,explorer_git_open,explorer_git_session_changes,explorer_git_confirm,explorer_git_input,explorer_git_pick,explorer_pick",
    "the V3 action names")
  eq(calls.actions[1].title, "Projects: Open…", "open title")
  eq(calls.actions[2].title, "Projects: Open Repository…", "open repo title")
  eq(calls.actions[3].title, "Projects: New…", "new title")
  eq(calls.actions[4].title, "Projects: Add Repository…", "add repo title")
  eq(calls.actions[5].title, "Projects: Remove…", "remove title")
  eq(calls.actions[6].title, "Projects: Rename…", "rename title")
  eq(calls.actions[7].title, "Projects: Favorite…", "favorite title")
  eq(calls.actions[8].title, "Projects: Toggle Panel", "panel title")
  eq(calls.actions[9].title, "Projects: Select Panel Project…", "panel select title")
  eq(calls.actions[10].title, "Sidebar: Actions…", "sidebar menu title")
  eq(calls.actions[11].title, "Projects: Status", "status title")
  eq(calls.actions[12].title, "Projects: Open File…", "file open title")
  eq(calls.actions[13].title, "Projects: Apply Layout…", "layout title")
  eq(calls.actions[14].title, "Projects: Discover…", "discover title")
  eq(calls.actions[15].title, "Projects: Refresh", "refresh title")
  eq(calls.actions[16].title, "Projects: Switch Session…", "session switch title")
  eq(calls.actions[16].args.session_id, "string?",
    "the switch declares an optional session id, so a key can name one")
  eq(calls.actions[17].title, "Projects: New Session…", "session new title")
  eq(calls.actions[18].title, "Git: Open Workspace", "git open title")
  eq(calls.actions[18].args.view, "string?", "git open declares its optional view")
  eq(calls.actions[19].title, "Git: Session Changes", "git session changes title")
  eq(calls.actions[20].title, "Git: Confirm", "git confirm title")
  eq(calls.actions[20].args.title, "string", "confirm title arg")
  eq(calls.actions[20].args.detail, "string?", "confirm detail arg")
  eq(calls.actions[20].args.confirm, "string", "confirm label arg")
  eq(calls.actions[20].args.danger, "boolean?", "confirm danger arg")
  eq(calls.actions[21].title, "Git: Input", "git input title")
  eq(calls.actions[21].args.title, "string", "input title arg")
  eq(calls.actions[21].args.placeholder, "string?", "input placeholder arg")
  eq(calls.actions[21].args.value, "string?", "input value arg")
  eq(calls.actions[22].title, "Git: Pick", "git pick title")
  eq(calls.actions[22].args.title, "string", "pick title arg")
  eq(calls.actions[22].args.detail, "string?", "pick detail arg")
  eq(calls.actions[22].args.options, "string", "pick options arg")
  eq(calls.actions[23].title, "Sidebar: Pick", "generic pick title")
  eq(calls.actions[23].args.title, "string", "generic pick title arg")
  eq(calls.actions[23].args.placeholder, "string?", "generic pick placeholder arg")
  eq(calls.actions[23].args.items, "string", "generic pick items arg")
  eq(calls.actions[1].args.project_id, "string?", "open declares its optional project id")
  eq(calls.actions[2].args.project_id, "string?", "open repo declares its optional project id")
  eq(calls.actions[2].args.repo, "string?", "open repo declares its optional repository")
  eq(calls.actions[11].args.project_id, "string?", "status declares its optional project id")
  eq(calls.actions[12].args.project_id, "string?", "file open declares its optional project id")
  eq(calls.actions[13].args.project_id, "string?", "layout declares its optional project id")
  for _, a in ipairs(calls.actions) do
    check(type(a.run) == "function", a.name .. " has run")
    check(tostring(a.name) ~= "projects.open", "legacy action is gone")
  end
  eq(M.open, nil, "the legacy M.open is gone")
end)

test("explorer_open: a NEW session opens with the configured layout", function()
  -- Spec §4.4: explorer_layout and session creation use one description.
  local M, calls, o = load_actions({
    sessions = {},  -- no live session, so open creates one
    opts = { layout = { kind = "vertical", ratio = 0.5,
      left = { kind = "shell" }, right = { kind = "status" } } },
  })
  calls.pick_results = { { value = "prj-a" } }
  calls.rex_results["session.create"] = function(args)
    return { session_id = "session:new",
      initial_windows = { { window_id = "window:w1", block_ids = { "block:b1" } } } }
  end
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(type(res), "table", "a result table")
  eq(res.ok, true, "ok")
  eq(res.created, true, "the session was created")

  eq(#calls.layout_splits, 1, "the configured panes were composed")
  local split = calls.layout_splits[1]
  eq(split.direction, "vertical", "the configured direction")
  eq(split.ratio, 0.5, "the configured ratio")
  local kinds = { split.before.kind, split.after.kind }
  eq(table.concat(kinds, ","), "block,block", "two composed blocks")

  for _, c in ipairs(calls.rex_calls) do
    if c.method == "session.create" then
      check(c.args.initial_windows[1].layout ~= nil, "the session opens with a layout")
      check(c.args.initial_windows[1].layout.split ~= nil,
        "the configured composition, not the bare shell")
      eq(c.args.initial_windows[1].layout.split.direction, "vertical",
        "the session carries the configured direction")
    end
  end
end)

test("explorer_open: an EXISTING session is never rearranged", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
    opts = { layout = { kind = "vertical", ratio = 0.5,
      left = { kind = "shell" }, right = { kind = "status" } } },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(res.created, false, "found, not created")
  eq(#calls.layout_splits, 0, "no layout composed for an existing session")
  eq(#calls.layout_blocks, 0, "no layout node built at all")
end)

test("explorer_open: happy path opens the session and records it", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(type(res), "table", "a result table")
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-a", "project id")
  eq(res.session_id, "session:sandx", "live session found")
  eq(res.created, false, "found, not created")
  eq(res.foregrounded, true, "foregrounded via client.queue")
  eq(res.recorded, true, "bookkeeping recorded")

  -- Picker: the verified spec §4.2 shape, items favorites-first.
  eq(#calls.ui_picks, 1, "one picker")
  local spec = calls.ui_picks[1]
  eq(spec.title, "Projects", "picker title")
  eq(spec.placeholder, "Filter, or type a path", "picker placeholder")
  eq(spec.allow_other, true, "free text allowed")
  eq(#spec.items, 2, "one item per project row")
  eq(spec.items[1].id, "prj-b", "the favorite sorts first")
  eq(spec.items[2].id, "prj-a", "then the rest")

  -- The CLI: list first, then the bookkeeping open.
  local joined = exec_joined(calls)
  check(joined:find("'list' '--format' 'json'", 1, true) ~= nil, "list --format json called")
  check(joined:find("'open' 'prj-a' '--rex' '--format' 'json'", 1, true) ~= nil, "open --rex bookkeeping called")
  check(joined:find("'add'", 1, true) == nil, "no add on the happy path")

  -- Sessions: one live-list ask, no create; client.queue foregrounds.
  local creates = 0
  for _, c in ipairs(calls.rex_calls) do
    if c.method == "session.create" then creates = creates + 1 end
  end
  eq(creates, 0, "no session created")
  eq(#calls.client_queues, 1, "one client.queue")
  eq(calls.client_queues[1].action, "session.select", "session.select")
  eq(calls.client_queues[1].args.session_id, "session:sandx", "selected the project's session")
end)

test("explorer_open: a project_id argument skips the picker", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
  })
  local res = M.open_projects(o.ctx, { project_id = "prj-a" }, o.opts)
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-a", "resolved the named project")
  eq(res.session_id, "session:sandx", "found its live session")
  eq(#calls.ui_picks, 0, "no picker opened")
  eq(#calls.ui_inputs, 0, "no confirm opened")
end)

test("explorer_open: a project_id argument still creates a missing session", function()
  local M, calls, o = load_actions()
  local res = M.open_projects(o.ctx, { project_id = "sandx" }, o.opts)
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-a", "resolved by project name too")
  eq(res.created, true, "created because none was live")
  eq(#calls.ui_picks, 0, "no picker opened")
end)

test("explorer_open: an unknown project_id argument is reported, not raised", function()
  local M, calls, o = load_actions()
  local res = M.open_projects(o.ctx, { project_id = "nope" }, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("no project has the id or name nope", 1, true) ~= nil,
    "names the missing project")
  eq(#calls.ui_picks, 0, "no picker opened")
end)

test("explorer_open: a script with no client still opens and records", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
    ctx = { session_id = "session:here" },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.foregrounded, false, "no app to foreground")
  check(type(res.notes) == "string" and res.notes:find("nothing was brought", 1, true) ~= nil,
    "the gap is reported")
  eq(#calls.client_queues, 0, "no client.queue attempted")
end)

test("explorer_open: a typed path registers then opens on request", function()
  local M, calls, o = load_actions({
    sessions = {},
  })
  calls.pick_results = { { value = { text = "/typed/path" } }, { value = M.OPEN_NOW } }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.registered, true, "registered flag")
  eq(res.project_id, "prj-new", "the added project")
  local joined = exec_joined(calls)
  check(joined:find("'add' '/typed/path' '--format' 'json'", 1, true) ~= nil, "add called with the path")
  eq(#calls.ui_picks, 2, "a second picker offers to open")
  eq(calls.ui_picks[2].title, "Registered newproject", "offer names the project")
  eq(#calls.rex_calls > 0, true, "session work happened")
  eq(res.session_id, "session:made", "session created")
  eq(res.created, true, "created because nothing was live")
end)

test("explorer_open: a typed path can be registered without opening", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = { text = "/typed/path" } }, { value = M.NOT_NOW } }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.registered, true, "registered")
  eq(res.opened, false, "not opened")
  for _, c in ipairs(calls.rex_calls) do
    check(c.method ~= "session.create", "no session made")
  end
  check(exec_joined(calls):find("'open'", 1, true) == nil, "no open bookkeeping")
end)

test("explorer_open: a stored label that is still live is foregrounded, not recreated", function()
  local M, calls, o = load_actions({
    list = { { id = "prj-a", name = "sandx", root_path = "/p", favorite = false,
      open = { session_label = "sandx" } } },
    sessions = { { session_id = "session:live", label = "sandx" } },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.session_id, "session:live", "the live session")
  eq(res.created, false, "not created")
  for _, c in ipairs(calls.rex_calls) do
    check(c.method ~= "session.create", "no duplicate session")
  end
end)

test("explorer_open: a stored label absent from the live list creates a fresh session", function()
  local M, calls, o = load_actions({
    -- The snapshot says sandx is open, but nothing live has that label.
    list = { { id = "prj-a", name = "sandx", root_path = "/p", favorite = false,
      open = { session_label = "sandx" } } },
    sessions = { { session_id = "session:someone-else", label = "someone-else" } },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.created, true, "stale snapshot treated as closed")
  eq(res.session_id, "session:made", "fresh session")
  local creates = 0
  for _, c in ipairs(calls.rex_calls) do
    if c.method == "session.create" then
      creates = creates + 1
      eq(c.args.label, "sandx", "created with the slugified name")
    end
  end
  eq(creates, 1, "exactly one create")
end)

test("explorer_open: a session.list failure is surfaced, never a create", function()
  local M, calls, o = load_actions()
  calls.rex_results = {} -- no fake: rex.call returns nil, "no fake for session.list"
  calls.pick_results = { { value = "prj-a" } }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false, not raised")
  check(type(res.error) == "string" and #res.error > 0, "readable error")
  eq(#calls.ui_inputs, 1, "error shown on the confirm line")
  for _, c in ipairs(calls.rex_calls) do
    check(c.method ~= "session.create", "no duplicate on a failed lookup")
  end
end)

test("explorer_open: a list CLI failure is surfaced, no raise, no picker", function()
  local M, calls, o = load_actions()
  calls.exec_for = function()
    return { ok = false, stdout = "", stderr = "Error: database is locked", code = 1 }
  end
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(type(res), "table", "a result table, not a raise")
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("database is locked", 1, true) ~= nil, "the CLI's reason")
  eq(#calls.ui_picks, 0, "no picker fed broken output")
  eq(#calls.ui_inputs, 1, "error surfaced on the confirm line")
end)

test("explorer_open: a cancelled picker returns cleanly", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { cancelled = true } }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(res, nil, "nil on cancel")
  eq(#calls.ui_inputs, 0, "no error shown")
  check(exec_joined(calls):find("'open'", 1, true) == nil, "nothing recorded")
end)

test("explorer_open: an unknown picked id is reported, not raised", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-ghost" } }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("prj-ghost", 1, true) ~= nil, "names the id")
  eq(#calls.ui_inputs, 1, "shown on the confirm line")
end)

test("explorer_open: a failing bookkeeping call does not undo the open", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
  })
  local normal = calls.exec_for
  calls.exec_for = function(argv)
    if table.concat(argv, " "):find("'open'", 1, true) then
      return { ok = false, stdout = "", stderr = "Error: project not found", code = 1 }
    end
    return normal(argv)
  end
  calls.pick_results = { { value = "prj-a" } }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(res.ok, true, "the open still succeeded")
  eq(res.recorded, false, "recording reported as failed")
  check(type(res.notes) == "string" and res.notes:find("not recorded", 1, true) ~= nil, "note says so")
end)

test("explorer_open_repo: repo picker shape and a new tab in the project session", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
    windows = { { window_id = "window:shell", label = "shell" } },
  })
  calls.pick_results = { { value = "prj-a" }, { value = "repo-1" } }
  local res = M.open_repo(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.repo_id, "repo-1", "repo id")
  eq(res.name, "control-api", "tab label from the directory name")
  eq(res.reused, false, "no tab had the label")
  eq(res.session_id, "session:sandx", "project session")
  eq(res.window_id, "window:1", "the new tab's window")

  eq(#calls.ui_picks, 2, "project picker then repo picker")
  local repo_picker = calls.ui_picks[2]
  eq(repo_picker.title, "sandx: repositories", "repo picker title")
  eq(#repo_picker.items, 2, "one item per repo")
  eq(repo_picker.items[1].id, "repo-1", "repo id carried")
  eq(repo_picker.items[1].title, "control-api", "repo name shown")
  eq(repo_picker.items[1].icon, "branch", "branch icon")

  local joined = exec_joined(calls)
  check(joined:find("'repo' 'list' 'prj-a' '--format' 'json'", 1, true) ~= nil, "repo list asked with the project id")
  eq(#calls.new_windows, 1, "one tab opened")
  local params = calls.new_windows[1]
  eq(params.session_id, "session:sandx", "tab in the project session")
  eq(params.window_label, "control-api", "tab label is the repo name")
  local layout = params.layout
  local spec = layout.spec or layout
  eq(spec.flavor, "com.superlogical.terminal.shell", "shell pane")
  eq(spec.options.cwd, "/Users/x/Projects/sandx/control-api", "shell in the repo's directory")
end)

test("explorer_open_repo: direct project_id and repo skip both pickers", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
    windows = { { window_id = "window:shell", label = "shell" } },
  })
  local res = M.open_repo(o.ctx, { project_id = "prj-a", repo = "control-api" }, o.opts)
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-a", "named project")
  eq(res.repo_id, "repo-1", "matched repository by directory name")
  eq(res.name, "control-api", "tab label")
  eq(#calls.ui_picks, 0, "no pickers opened")
  eq(#calls.ui_inputs, 0, "no confirms opened")
  eq(#calls.new_windows, 1, "opened its tab")
end)

test("explorer_open_repo: an unknown direct repo is reported, not raised", function()
  local M, calls, o = load_actions()
  local res = M.open_repo(o.ctx, { project_id = "prj-a", repo = "missing-repo" }, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("no repository missing-repo in sandx", 1, true) ~= nil,
    "names the missing repository")
  eq(#calls.ui_picks, 0, "no pickers opened")
  eq(#calls.new_windows, 0, "no tab opened")
end)

test("explorer_open_repo: a picker failure other than cancel is surfaced", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { error = "the app went away" } }
  local res = M.open_repo(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("the app went away", 1, true) ~= nil, "the reason")
  eq(#calls.ui_inputs, 1, "shown on the confirm line")
end)

test("explorer_open_repo: an existing tab with the label is reused, no duplicate", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
    windows = {
      { window_id = "window:shell", label = "shell" },
      { window_id = "window:repo", label = "control-api" },
    },
  })
  calls.pick_results = { { value = "prj-a" }, { value = "repo-1" } }
  local res = M.open_repo(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.reused, true, "reused")
  eq(res.window_id, "window:repo", "the existing tab")
  eq(#calls.new_windows, 0, "no tab opened")
  eq(calls.client_queues[1].args.window_id, "window:repo", "foregrounds the existing tab")
end)

test("explorer_open_repo: the session is created when none is live", function()
  local M, calls, o = load_actions({ sessions = {}, windows = {} })
  calls.pick_results = { { value = "prj-a" }, { value = "repo-1" } }
  local res = M.open_repo(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.created_session, true, "session made for the project")
  eq(res.session_id, "session:made", "created session")
  eq(#calls.new_windows, 1, "tab opened in it")
end)

test("explorer_open_repo: a session.view failure stops before opening a tab", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
  })
  local base = calls.rex_results
  calls.rex_results = {
    ["session.list"] = base["session.list"],
    ["session.view"] = function() return nil, "session is gone" end,
  }
  calls.pick_results = { { value = "prj-a" }, { value = "repo-1" } }
  local res = M.open_repo(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("session is gone", 1, true) ~= nil, "the reason")
  eq(#calls.new_windows, 0, "no tab on an unlived view")
end)

test("explorer_open_repo: a project with no repositories is reported", function()
  local M, calls, o = load_actions({ repos = {} })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.open_repo(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("no repositories", 1, true) ~= nil, "says why")
  eq(#calls.ui_picks, 1, "no repo picker on an empty list")
end)

test("explorer_open_repo: a cancelled repo picker returns cleanly", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" }, { cancelled = true } }
  local res = M.open_repo(o.ctx, {}, o.opts)
  eq(res, nil, "nil on cancel")
  eq(#calls.new_windows, 0, "no tab")
  eq(#calls.ui_inputs, 0, "no error shown")
end)

-- ---------------------------------------------------------------------------
-- V3 Task 1.3: explorer_new, explorer_add_repo, explorer_remove,
-- explorer_rename, explorer_favorite.
-- ---------------------------------------------------------------------------

-- The CLI argv calls that mutate the registry, so a cancel test can prove
-- none happened.
local function mutation_joined(calls)
  local parts = {}
  for _, argv in ipairs(calls.exec_calls) do
    local joined = table.concat(argv, " ")
    if joined:find("'add'", 1, true) or joined:find("'repo' 'add'", 1, true)
      or joined:find("'remove'", 1, true) or joined:find("'rename'", 1, true)
      or joined:find("'favorite'", 1, true) then
      parts[#parts + 1] = joined
    end
  end
  return table.concat(parts, " || ")
end

test("explorer_new: happy path asks name then path, adds, and opens", function()
  local M, calls, o = load_actions({
    sessions = {},
  })
  calls.process = { foreground = { cwd = "/Users/x/Projects/here" } }
  calls.input_results = { { value = "My App" }, { value = "/Users/x/Projects/my-app" } }
  calls.pick_results = { { value = M.OPEN_NOW } }
  local res = M.new_project(o.ctx, {}, o.opts)
  eq(type(res), "table", "a result table")
  eq(res.ok, true, "ok")
  eq(res.registered, true, "registered")
  eq(res.project_id, "prj-new", "the added project")
  eq(res.session_id, "session:made", "opened through the open path")
  eq(res.created, true, "session made")

  -- Inputs: name first, then the path prefilled from the focused pane.
  eq(#calls.ui_inputs >= 3, true, "two inputs and a confirmation line")
  eq(calls.ui_inputs[1].title, "Project name", "name input title")
  check(type(calls.ui_inputs[1].placeholder) == "string", "name input has guidance")
  eq(calls.ui_inputs[2].title, "Project path", "path input title")
  eq(calls.ui_inputs[2].value, "/Users/x/Projects/here", "path prefilled from the pane")
  eq(#calls.block_calls, 1, "pane read once")
  eq(calls.block_calls[1].flavor, "com.superlogical.terminal", "terminal block flavor")
  eq(calls.block_calls[1].method, "process", "process method")
  eq(calls.block_calls[1].params.session_id, "session:here", "pane read in the action's session")

  -- The CLI contract: add with the name, then the open bookkeeping.
  local joined = exec_joined(calls)
  check(joined:find("'add' '/Users/x/Projects/my-app' '--name' 'My App' '--format' 'json'", 1, true) ~= nil,
    "add carries the path and name")
  check(joined:find("'open' 'prj-new' '--rex' '--format' 'json'", 1, true) ~= nil,
    "open bookkeeping uses the shared path")
  eq(#calls.ui_picks, 1, "the offer picker was the only picker")
  local last = calls.ui_inputs[#calls.ui_inputs]
  check(tostring(last.confirm):find("Registered and opened", 1, true) ~= nil,
    "a confirmation line names the outcome")
end)

test("explorer_new: the open step is explorer_open's own code path", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "newproject" } },
  })
  calls.input_results = { { value = "newproject" }, { value = "/typed/path" } }
  calls.pick_results = { { value = M.OPEN_NOW } }
  local res = M.new_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.session_id, "session:sandx", "the live session was found, not recreated")
  eq(res.created, false, "found")
  eq(res.foregrounded, true, "foregrounded like explorer_open")
  eq(#calls.client_queues, 1, "client.queue used")
  eq(calls.client_queues[1].action, "session.select", "session.select")
  eq(res.recorded, true, "snapshot recorded")
end)

test("explorer_new: Not now registers without opening", function()
  local M, calls, o = load_actions()
  calls.input_results = { { value = "newproject" }, { value = "/typed/path" } }
  calls.pick_results = { { value = M.NOT_NOW } }
  local res = M.new_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.registered, true, "registered")
  eq(res.opened, false, "not opened")
  eq(#calls.new_windows, 0, "no window")
  check(exec_joined(calls):find("'open'", 1, true) == nil, "no bookkeeping")
  local last = calls.ui_inputs[#calls.ui_inputs]
  check(tostring(last.confirm):find("not opened", 1, true) ~= nil, "confirmation says so")
end)

test("explorer_new: a cancelled name input returns cleanly, no CLI call", function()
  local M, calls, o = load_actions()
  calls.input_results = { { cancelled = true } }
  local res = M.new_project(o.ctx, {}, o.opts)
  eq(res, nil, "nil on cancel")
  eq(#calls.ui_inputs, 1, "only the cancelled name input")
  eq(#calls.exec_calls, 0, "no CLI call")
  eq(#calls.ui_picks, 0, "no offer picker")
end)

test("explorer_new: a cancelled path input returns cleanly, nothing added", function()
  local M, calls, o = load_actions()
  calls.input_results = { { value = "newproject" }, { cancelled = true } }
  local res = M.new_project(o.ctx, {}, o.opts)
  eq(res, nil, "nil on cancel")
  eq(mutation_joined(calls), "", "no add call")
  eq(#calls.ui_picks, 0, "no offer picker")
end)

test("explorer_new: an unreadable pane degrades to an empty prefill", function()
  local M, calls, o = load_actions()
  calls.process_error = "the pane is gone"
  calls.input_results = { { value = "newproject" }, { value = "/typed/path" } }
  calls.pick_results = { { value = M.NOT_NOW } }
  local res = M.new_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "the pane failure is not an action failure")
  eq(calls.ui_inputs[2].value, "", "empty prefill")
  eq(#calls.block_calls, 1, "pane was tried")
end)

test("explorer_new: a throwing pane read degrades to an empty prefill", function()
  local M, calls, o = load_actions()
  _G.rex.block.call = function() error("block exploded", 0) end
  calls.input_results = { { value = "newproject" }, { cancelled = true } }
  local res = M.new_project(o.ctx, {}, o.opts)
  eq(res, nil, "the path input was cancelled")
  eq(calls.ui_inputs[2].value, "", "empty prefill")
end)

test("explorer_new: an add failure is surfaced and no offer picker appears", function()
  local M, calls, o = load_actions()
  local normal = calls.exec_for
  calls.exec_for = function(argv)
    if table.concat(argv, " "):find("'add'", 1, true) then
      return { ok = false, stdout = "", stderr = "Error: path does not exist: /nowhere", code = 1 }
    end
    return normal(argv)
  end
  calls.input_results = { { value = "newproject" }, { value = "/nowhere" } }
  local res = M.new_project(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("path does not exist", 1, true) ~= nil, "the CLI's reason")
  eq(#calls.ui_picks, 0, "no offer picker")
  eq(#calls.ui_inputs, 3, "two inputs and the error line")
  check(tostring(calls.ui_inputs[3].confirm):find("path does not exist", 1, true) ~= nil,
    "error shown on the confirm line")
end)

test("explorer_add_repo: happy path associates the typed path", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" } }
  calls.input_results = { { value = "/Users/x/Projects/sandx/api" } }
  local res = M.add_repo(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-a", "project")
  eq(res.repo_id, "repo-new", "repository record")
  eq(res.name, "api", "name from the directory")
  eq(res.path, "/Users/x/Projects/sandx/api", "path from the record")

  eq(calls.ui_inputs[1].value, "/Users/x/Projects/sandx", "prefilled with the project root")
  local joined = exec_joined(calls)
  check(joined:find("'repo' 'add' 'prj-a' '/Users/x/Projects/sandx/api' '--format' 'json'", 1, true) ~= nil,
    "repo add carries the project id and path")
  local last = calls.ui_inputs[#calls.ui_inputs]
  check(tostring(last.confirm):find("Added repository api", 1, true) ~= nil, "confirmation line")
end)

test("explorer_add_repo: a cancelled project picker returns cleanly", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { cancelled = true } }
  local res = M.add_repo(o.ctx, {}, o.opts)
  eq(res, nil, "nil on cancel")
  eq(#calls.ui_inputs, 0, "no input asked")
  eq(mutation_joined(calls), "", "no repo add")
end)

test("explorer_add_repo: a cancelled path input returns cleanly", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" } }
  calls.input_results = { { cancelled = true } }
  local res = M.add_repo(o.ctx, {}, o.opts)
  eq(res, nil, "nil on cancel")
  eq(mutation_joined(calls), "", "no repo add")
end)

test("explorer_add_repo: an empty path input is treated as cancel", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" } }
  calls.input_results = { { value = "   " } }
  local res = M.add_repo(o.ctx, {}, o.opts)
  eq(res, nil, "nil for a blank path")
  eq(mutation_joined(calls), "", "no repo add")
end)

test("explorer_add_repo: a CLI failure is surfaced, nothing registered", function()
  local M, calls, o = load_actions()
  local normal = calls.exec_for
  calls.exec_for = function(argv)
    if table.concat(argv, " "):find("'repo' 'add'", 1, true) then
      return { ok = false, stdout = "", stderr = "Error: project not found: ghost", code = 1 }
    end
    return normal(argv)
  end
  calls.pick_results = { { value = "prj-a" } }
  calls.input_results = { { value = "/p" } }
  local res = M.add_repo(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("project not found", 1, true) ~= nil, "the reason")
  eq(res.repo_id, nil, "nothing registered in the result")
end)

test("explorer_remove: the confirmation picker names the project and the files", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" }, { value = M.REMOVE } }
  local res = M.remove_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-a", "project removed")
  eq(res.name, "sandx", "name carried")

  eq(#calls.ui_picks, 2, "project picker then confirmation")
  local confirmation = calls.ui_picks[2]
  eq(#confirmation.items, 1, "one confirmable row")
  local title = confirmation.items[1].title
  check(title:find("sandx", 1, true) ~= nil, "names the project")
  check(title:find("files are NOT deleted", 1, true) ~= nil, "says files are untouched")

  check(exec_joined(calls):find("'remove' 'prj-a' '--format' 'json'", 1, true) ~= nil,
    "remove asked with the id")
  local last = calls.ui_inputs[#calls.ui_inputs]
  check(tostring(last.confirm):find("Removed sandx", 1, true) ~= nil, "confirmation line")
end)

test("explorer_remove: a cancelled project picker returns cleanly", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { cancelled = true } }
  local res = M.remove_project(o.ctx, {}, o.opts)
  eq(res, nil, "nil on cancel")
  eq(#calls.ui_picks, 1, "only the project picker")
  eq(mutation_joined(calls), "", "no remove call")
end)

test("explorer_remove: declining the confirmation removes nothing", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" }, { cancelled = true } }
  local res = M.remove_project(o.ctx, {}, o.opts)
  eq(res, nil, "nil on decline")
  eq(mutation_joined(calls), "", "no remove call")
  eq(#calls.ui_inputs, 0, "no error shown")
end)

test("explorer_remove: an unexpected confirmation answer removes nothing", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" }, { value = "something-else" } }
  local res = M.remove_project(o.ctx, {}, o.opts)
  eq(res, nil, "nil for an unknown answer")
  eq(mutation_joined(calls), "", "no remove call")
end)

test("explorer_remove: a CLI failure is surfaced", function()
  local M, calls, o = load_actions()
  local normal = calls.exec_for
  calls.exec_for = function(argv)
    if table.concat(argv, " "):find("'remove'", 1, true) then
      return { ok = false, stdout = "", stderr = "Error: invalid project id: x", code = 1 }
    end
    return normal(argv)
  end
  calls.pick_results = { { value = "prj-a" }, { value = M.REMOVE } }
  local res = M.remove_project(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("invalid project id", 1, true) ~= nil, "the reason")
end)

test("explorer_rename: the input starts with the current name", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" } }
  calls.input_results = { { value = "sandx-v3" } }
  local res = M.rename_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-a", "id stable")
  eq(res.name, "sandx-v3", "new name")

  eq(calls.ui_inputs[1].value, "sandx", "prefilled with the current name")
  check(exec_joined(calls):find("'rename' 'prj-a' 'sandx-v3' '--format' 'json'", 1, true) ~= nil,
    "rename carries the id and the new name")
  local last = calls.ui_inputs[#calls.ui_inputs]
  check(tostring(last.confirm):find("sandx-v3", 1, true) ~= nil, "confirmation names the result")
end)

test("explorer_rename: a cancelled project picker returns cleanly", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { cancelled = true } }
  local res = M.rename_project(o.ctx, {}, o.opts)
  eq(res, nil, "nil on cancel")
  eq(#calls.ui_inputs, 0, "no input asked")
  eq(mutation_joined(calls), "", "no rename call")
end)

test("explorer_rename: a cancelled name input returns cleanly", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" } }
  calls.input_results = { { cancelled = true } }
  local res = M.rename_project(o.ctx, {}, o.opts)
  eq(res, nil, "nil on cancel")
  eq(mutation_joined(calls), "", "no rename call")
end)

test("explorer_rename: a CLI failure is surfaced", function()
  local M, calls, o = load_actions()
  local normal = calls.exec_for
  calls.exec_for = function(argv)
    if table.concat(argv, " "):find("'rename'", 1, true) then
      return { ok = false, stdout = "", stderr = "Error: project not found: ghost", code = 1 }
    end
    return normal(argv)
  end
  calls.pick_results = { { value = "prj-a" } }
  calls.input_results = { { value = "x" } }
  local res = M.rename_project(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("project not found", 1, true) ~= nil, "the reason")
end)

test("explorer_favorite: the result's new state is surfaced", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" } }
  local res = M.favorite_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.favorite, true, "new state from the record")
  eq(res.project_id, "prj-a", "project")
  eq(res.name, "sandx", "name")
  check(exec_joined(calls):find("'favorite' 'prj-a' '--format' 'json'", 1, true) ~= nil,
    "favorite asked with the id")
  local last = calls.ui_inputs[#calls.ui_inputs]
  check(tostring(last.confirm):find("favorited sandx", 1, true) ~= nil, "confirmation shows the state")
end)

test("explorer_favorite: an unfavorite result is surfaced too", function()
  local M, calls, o = load_actions({
    favorite = { id = "prj-a", name = "sandx", favorite = false },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.favorite_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.favorite, false, "off state")
  local last = calls.ui_inputs[#calls.ui_inputs]
  check(tostring(last.confirm):find("unfavorited sandx", 1, true) ~= nil, "confirmation says unfavorited")
end)

test("explorer_favorite: a cancelled picker returns cleanly", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { cancelled = true } }
  local res = M.favorite_project(o.ctx, {}, o.opts)
  eq(res, nil, "nil on cancel")
  eq(mutation_joined(calls), "", "no favorite call")
end)

test("explorer_favorite: a CLI failure is surfaced", function()
  local M, calls, o = load_actions()
  local normal = calls.exec_for
  calls.exec_for = function(argv)
    if table.concat(argv, " "):find("'favorite'", 1, true) then
      return { ok = false, stdout = "", stderr = "Error: database is locked", code = 1 }
    end
    return normal(argv)
  end
  calls.pick_results = { { value = "prj-a" } }
  local res = M.favorite_project(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("database is locked", 1, true) ~= nil, "the reason")
end)

-- ---------------------------------------------------------------------------
-- V3 Task 1.4: explorer_status and explorer_layout.
-- ---------------------------------------------------------------------------

test("explorer_status: splits below the action's pane, without focus", function()
  local M, calls, o = load_actions({
    ctx = {
      session_id = "session:here",
      block_id = "block:here",
      window_id = "window:here",
      client_id = "client:1",
    },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.status_project(o.ctx, {}, o.opts)
  eq(type(res), "table", "a result table")
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-a", "project id")
  eq(res.block_id, "block:status", "the new pane's block id")
  eq(res.focus, false, "the pane does not take focus")

  eq(#calls.new_splits, 1, "one split, no window")
  local split = calls.new_splits[1]
  eq(split.session_id, "session:here", "the action's own session")
  eq(split.anchor_id, "block:here", "splits the action's own pane")
  eq(split.window_id, nil, "no window given with the anchor")
  eq(split.direction, "vertical", "the status pane goes above/below")
  eq(split.side, "after", "below the anchor")
  eq(split.focus, false, "focus is passed as false, not left to the default")
  -- new_split's ratio is the fraction the BEFORE (anchor) side keeps, so the
  -- status pane's 30 percent is passed as 0.7.
  eq(split.ratio, 0.7, "the anchor keeps 70 percent, leaving the status pane 30")

  -- The pane's node: a shell block running the status command.
  local node = split.layout
  local spec = node.block or node.spec or node
  eq(spec.flavor, "com.superlogical.terminal.shell", "a terminal block")
  eq(spec.options.cwd, "/Users/x/Projects/sandx", "in the project root")
  local argv = spec.options.command
  eq(table.concat(argv, " "), "rex-explorer status --project prj-a", "the status argv")
  eq(spec.label, "Projects: sandx", "the pane is labelled with the project")
  eq(#calls.new_windows, 0, "no window opened")
  eq(#calls.ui_picks, 1, "the project picker was asked")
end)

test("explorer_status: a project_id argument skips the picker", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { error = "the picker must not be asked" } }
  local res = M.status_project(o.ctx, { project_id = "prj-b" }, o.opts)
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-b", "the named project")
  eq(#calls.ui_picks, 0, "no picker")
  local argv = calls.new_splits[1].layout
  local spec = argv.block or argv.spec or argv
  eq(table.concat(spec.options.command, " "), "rex-explorer status --project prj-b",
    "the named project is rendered")
  eq(spec.label, "Projects: other", "its name labels the pane")
end)

test("explorer_status: an unknown project_id argument is reported", function()
  local M, calls, o = load_actions()
  local res = M.status_project(o.ctx, { project_id = "ghost" }, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("no project has the id or name ghost", 1, true) ~= nil, "the reason")
  eq(#calls.new_splits, 0, "no split")
end)

test("explorer_status: a cancelled picker returns cleanly", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { cancelled = true } }
  local res = M.status_project(o.ctx, {}, o.opts)
  eq(res, nil, "nil on cancel")
  eq(#calls.new_splits, 0, "no split")
  eq(#calls.ui_inputs, 0, "no error shown")
end)

test("explorer_status: outside a pane the action says why", function()
  local M, calls, o = load_actions({ ctx = { session_id = nil } })
  local res = M.status_project(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("no pane to split", 1, true) ~= nil, "the reason")
  eq(#calls.new_splits, 0, "no split")
  eq(#calls.ui_picks, 0, "no picker either")
end)

test("explorer_status: a split failure is surfaced", function()
  local M, calls, o = load_actions()
  calls.new_split_error = "session is gone"
  calls.pick_results = { { value = "prj-a" } }
  local res = M.status_project(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("session is gone", 1, true) ~= nil, "the reason")
  eq(#calls.ui_inputs, 1, "shown on the confirm line")
end)

test("explorer_status: a script without a block falls back to the active window", function()
  local M, calls, o = load_actions({
    ctx = { session_id = "session:here" },
    rex_results = {
      ["session.list"] = function() return { sessions = {} } end,
      ["session.view"] = function()
        return {
          active_window_id = "window:active",
          windows = { { window_id = "window:active", label = "shell" } },
        }
      end,
    },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.status_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  local split = calls.new_splits[1]
  eq(split.anchor_id, nil, "no block to anchor")
  eq(split.window_id, "window:active", "the session's active window instead")
  eq(split.focus, false, "still no focus")
end)

test("explorer_status: a fallback with no readable window is reported", function()
  local M, calls, o = load_actions({
    ctx = { session_id = "session:here" },
    rex_results = {
      ["session.list"] = function() return { sessions = {} } end,
      ["session.view"] = function() return nil, "session is gone" end,
    },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.status_project(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("can't find a pane to split", 1, true) ~= nil, "the reason")
  eq(#calls.new_splits, 0, "no split")
end)

test("explorer_layout: composes the default shell + panel at the panel share", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.layout_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-a", "project id")
  eq(res.session_id, "session:sandx", "the live session")
  eq(res.created_session, false, "found, not created")
  eq(res.ratio, 0.72, "the shell keeps 1 - panel_ratio")
  eq(res.focus, false, "the window does not take focus")
  eq(res.window_id, "window:1", "the layout's window")

  -- Two panes, composed side by side, the panel taking its 0.28 share.
  eq(#calls.layout_blocks, 2, "a shell pane and the panel")
  eq(#calls.layout_splits, 1, "one horizontal split")
  local join = calls.layout_splits[1]
  eq(join.direction, "horizontal", "side by side")
  eq(join.ratio, 0.72, "0.72 to the shell, the panel's 0.28 on the right")
  local shell = calls.layout_blocks[1]
  eq(shell.flavor, "com.superlogical.terminal.shell", "terminal flavor")
  eq(shell.options.cwd, "/Users/x/Projects/sandx", "shell in the project root")
  eq(shell.options.command, nil, "the shell runs the user's shell")
  eq(shell.label, nil, "the shell pane is not labelled")
  local right = calls.layout_blocks[2]
  eq(right.options.cwd, "/Users/x/Projects/sandx", "the panel runs in the project root too")
  -- The panel discovers its own session from REX_BLOCK, so no --session is
  -- passed: a layout is built before the session exists.
  eq(table.concat(right.options.command, " "),
    "rex-explorer panel --refresh 5", "the panel with the documented refresh")
  eq(right.label, "rex-explorer panel", "the panel pane carries the discovery label")

  -- The window: in the project's session, labelled, without focus.
  eq(#calls.new_windows, 1, "one window")
  local params = calls.new_windows[1]
  eq(params.session_id, "session:sandx", "the project's session")
  eq(params.window_label, "Projects: sandx", "the window is labelled")
  eq(params.focus, false, "no focus")
  local composed = params.layout
  local split = composed.split or composed
  eq(split.direction, "horizontal", "the composed layout")
  eq(tostring(split.ratio), "0.72", "ratio carried")
  eq(#calls.client_queues, 1, "the new window is shown")
  eq(calls.client_queues[1].args.window_id, "window:1", "session.select names the window")
  local last = calls.ui_inputs[#calls.ui_inputs]
  check(tostring(last.confirm):find("Applied the layout", 1, true) ~= nil, "a confirmation line")
end)

test("explorer_layout: the session is found or made once, never twice", function()
  local M, calls, o = load_actions({ sessions = {} })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.layout_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.session_id, "session:made", "the created session")
  eq(res.created_session, true, "created")
  local creates, lists = 0, 0
  for _, c in ipairs(calls.rex_calls) do
    if c.method == "session.create" then creates = creates + 1 end
    if c.method == "session.list" then lists = lists + 1 end
  end
  eq(lists, 1, "one live-session lookup")
  eq(creates, 1, "one create")
  -- The layout is the session's *first* window, made by session.create
  -- itself; opening a second window would leave a bare-shell tab beside it.
  eq(#calls.new_windows, 0, "no extra window: the create built the layout's")
  local create_call
  for _, c in ipairs(calls.rex_calls) do
    if c.method == "session.create" then create_call = c end
  end
  check(create_call ~= nil and create_call.args.initial_windows ~= nil,
    "the create carried the layout as the session's first window")
end)

test("explorer_layout: existing windows are left alone", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
    windows = { { window_id = "window:old", label = "shell" } },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.layout_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  local touched = {}
  for _, c in ipairs(calls.rex_calls) do
    if c.method == "session.view" or c.method:find("close", 1, true)
      or c.method:find("move", 1, true) or c.method:find("split", 1, true) then
      touched[#touched + 1] = c.method
    end
  end
  eq(#touched, 0, "no window inspected, moved, or closed")
  eq(#calls.new_windows, 1, "only the new window")
end)

test("explorer_layout: setup's layout option wins over the default", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
    opts = {
      layout = {
        kind = "vertical",
        ratio = 0.7,
        before = { kind = "status", refresh = 9 },
        after = { kind = "shell" },
      },
    },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.layout_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.ratio, 0.7, "the configured ratio")
  eq(#calls.layout_splits, 1, "one split")
  eq(calls.layout_splits[1].direction, "vertical", "one above the other")
  eq(calls.layout_splits[1].ratio, 0.7, "0.7 to the top")
  local first = calls.layout_blocks[1]
  eq(first.label, "Projects: sandx", "the status pane is first here")
  eq(table.concat(first.options.command, " "),
    "rex-explorer status --project prj-a --refresh 9", "its own refresh interval")
  local second = calls.layout_blocks[2]
  eq(second.options.command, nil, "then the user's shell")
end)

test("explorer_layout: the spec's left/right spelling is accepted", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
    opts = {
      layout = {
        kind = "horizontal",
        ratio = 0.55,
        left = { kind = "shell" },
        right = { kind = "status" },
      },
    },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.layout_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.ratio, 0.55, "ratio")
  eq(calls.layout_splits[1].direction, "horizontal", "side by side")
  eq(calls.layout_blocks[1].options.command, nil, "left is the shell")
  check(table.concat(calls.layout_blocks[2].options.command, " "):find("--refresh 5", 1, true) ~= nil,
    "a status pane without its own refresh gets the default")
end)

test("explorer_layout: an unreadable layout option falls back to the default", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
    opts = { layout = { kind = "horizontal", before = { kind = "editor" }, after = { kind = "shell" } } },
  })
  calls.pick_results = { { value = "prj-a" } }
  local res = M.layout_project(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.ratio, 0.72, "the default ratio: 1 - the panel's 0.28")
  eq(#calls.layout_blocks, 2, "the default's two panes")
  eq(calls.layout_blocks[2].label, "rex-explorer panel", "with the panel")
end)

test("explorer_layout: a cancelled picker returns cleanly", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { cancelled = true } }
  local res = M.layout_project(o.ctx, {}, o.opts)
  eq(res, nil, "nil on cancel")
  eq(#calls.layout_blocks, 0, "no layout built")
  eq(#calls.new_windows, 0, "no window")
  eq(#calls.ui_inputs, 0, "no error shown")
end)

test("explorer_layout: a session failure is surfaced before a window is made", function()
  local M, calls, o = load_actions()
  calls.rex_results = {
    ["session.list"] = function() return nil, "can't list the sessions" end,
  }
  calls.pick_results = { { value = "prj-a" } }
  local res = M.layout_project(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("can't open the project's session", 1, true) ~= nil, "the reason")
  eq(#calls.new_windows, 0, "no window on a failed session")
end)

test("explorer_layout: a composed layout that throws is surfaced", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
  })
  calls.layout_join_throws = true
  calls.pick_results = { { value = "prj-a" } }
  local res = M.layout_project(o.ctx, {}, o.opts)
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("horizontal exploded", 1, true) ~= nil, "the reason")
  eq(#calls.new_windows, 0, "no window")
end)



test("init requires and exports the cli, items and sessions modules", function()
  local M, calls = load_with_rex()
  check(type(M.cli) == "table" and type(M.cli.run) == "function", "cli module exported")
  check(type(M.items) == "table" and type(M.items.make_project_item) == "function", "items module exported")
  check(type(M.sessions) == "table" and type(M.sessions.open) == "function", "sessions module exported")
  check(type(M.layout) == "table" and type(M.layout.compose) == "function", "layout module exported")
  check(type(M.open_projects) == "function", "explorer_open's body exported")
  check(type(M.open_repo) == "function", "explorer_open_repo's body exported")
  check(type(M.new_project) == "function", "explorer_new's body exported")
  check(type(M.add_repo) == "function", "explorer_add_repo's body exported")
  check(type(M.remove_project) == "function", "explorer_remove's body exported")
  check(type(M.rename_project) == "function", "explorer_rename's body exported")
  check(type(M.favorite_project) == "function", "explorer_favorite's body exported")
  check(type(M.status_project) == "function", "explorer_status's body exported")
  check(type(M.layout_project) == "function", "explorer_layout's body exported")
  eq(M.open, nil, "no legacy open")
end)

test("setup with rex = nil stays a degraded no-op with flags set", function()
  _G.rex = nil
  local M = reload()
  eq(M.degraded, true, "degraded flag at load")
  local ret = M.setup({})
  check(ret == M, "setup returns module")
  eq(M.degraded, true, "still degraded after setup")
  check(type(M.cli.run) == "function", "modules still loadable (no raise)")
  -- The actions are reachable as functions and refuse cleanly rather than
  -- raising: degraded mode is a result, not a crash (Review Focus 4).
  local res = M.open_projects({}, {}, {})
  eq(res.ok, false, "explorer_open refuses outside Rex")
  check(type(res.error) == "string" and #res.error > 0, "with a reason")
  local repo_res = M.open_repo({}, {}, {})
  eq(repo_res.ok, false, "explorer_open_repo refuses outside Rex")
  -- The CRUD bodies refuse the same way (plan Task 1.3, spec §7.2).
  for _, name in ipairs({ "new_project", "add_repo", "remove_project", "rename_project", "favorite_project" }) do
    local refused = M[name]({}, {}, {})
    eq(type(refused), "table", name .. " returns a table outside Rex")
    eq(refused.ok, false, name .. " refuses outside Rex")
    check(type(refused.error) == "string" and #refused.error > 0, name .. " carries a reason")
  end
  -- Status and layout too (plan Task 1.4).
  for _, name in ipairs({ "status_project", "layout_project" }) do
    local refused = M[name]({}, {}, {})
    eq(type(refused), "table", name .. " returns a table outside Rex")
    eq(refused.ok, false, name .. " refuses outside Rex")
    check(type(refused.error) == "string" and #refused.error > 0, name .. " carries a reason")
  end
end)

test("a Rex without ui.pick stays degraded and registers nothing", function()
  local rex, calls = make_rex()
  rex.ui = nil
  _G.rex = rex
  local M = reload()
  M.setup({})
  eq(M.degraded, true, "degraded without a picker")
  eq(#calls.actions, 0, "nothing registered")
  local res = M.open_projects({}, {}, {})
  eq(res.ok, false, "the action says why instead of raising")
  eq(#calls.ui_picks, 0, "no picker attempted")
end)

test("a Rex without ui.input stays degraded and registers nothing", function()
  local rex, calls = make_rex()
  rex.ui.input = nil
  _G.rex = rex
  local M = reload()
  M.setup({})
  eq(M.degraded, true, "degraded without an input field")
  eq(#calls.actions, 0, "nothing registered")
  local res = M.new_project({}, {}, {})
  eq(res.ok, false, "the input-chain action says why instead of raising")
  eq(#calls.ui_picks, 0, "no picker attempted")
end)

test("cli.run degraded outside Rex returns spawn error without raising", function()
  _G.rex = nil
  local cli = require("rex-explorer.cli")
  local decoded, err = cli.run({ "list" })
  eq(decoded, nil, "no result outside Rex")
  eq(err.kind, "spawn", "spawn error kind")
  local res = cli.fail(err)
  eq(res.ok, false, "fail returns ok=false")
  check(type(res.error) == "string" and #res.error > 0, "error string present")
end)

test("cli error table shape is the contract callers render", function()
  local cli, calls = load_cli()
  calls.exec_result = "bogus"
  local _, err = cli.run({})
  check(type(err) == "table", "error is a table")
  eq(type(err.kind), "string", "kind is a string")
  check(err.kind == "spawn" or err.kind == "exit" or err.kind == "decode", "kind is one of the three")
  eq(type(err.detail), "string", "detail is a string")
  check(#err.detail > 0, "detail non-empty")
  check(type(cli.render(err)) == "string", "render gives one line")
end)

-- --------------------------------------------------- explorer_discover / refresh

test("explorer_discover: registers the picked candidate and offers open", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
    exec_for = function(argv)
      local joined = table.concat(argv, " ")
      if joined:find("'discover'", 1, true) then
        return "DISCOVER"
      end
      return nil
    end,
  })
  calls.json_results = calls.json_results or {}
  calls.json_results["DISCOVER"] = {
    { path = "/Users/x/Projects/fresh", name = "fresh", is_git = true, already_registered = false },
    { path = "/Users/x/Projects/sandx", name = "sandx", is_git = true, already_registered = true },
  }
  calls.pick_results = { { value = "/Users/x/Projects/fresh" }, { value = "open-now" } }
  local res = M.discover_projects(o.ctx, {}, o.opts)
  eq(type(res), "table", "a result table")
  eq(res.ok, true, "discover succeeded")
  eq(res.registered, true, "registered flag set")
  check(res.session_id ~= nil, "opened state returned (session id present)")
  local discover_argv = nil
  for _, argv in ipairs(calls.exec_calls) do
    if table.concat(argv, " "):find("'discover'", 1, true) then discover_argv = argv end
  end
  check(discover_argv ~= nil, "discover command ran")
  local add_argv = nil
  for _, argv in ipairs(calls.exec_calls) do
    if table.concat(argv, " "):find("'add'", 1, true) then add_argv = argv end
  end
  check(add_argv ~= nil, "candidate was registered via add")
  local pick = calls.ui_picks[1]
  eq(pick.title, "Discover", "picker title")
  local fresh_only = true
  for _, item in ipairs(pick.items) do
    if item.id == "/Users/x/Projects/sandx" then fresh_only = false end
  end
  check(fresh_only, "already-registered candidates are filtered out")
end)

test("explorer_discover: no new candidates reports without a picker", function()
  local M, calls, o = load_actions({
    exec_for = function(argv)
      if table.concat(argv, " "):find("'discover'", 1, true) then
        return "DISCOVER"
      end
      return nil
    end,
  })
  calls.json_results = calls.json_results or {}
  calls.json_results["DISCOVER"] = {
    { path = "/Users/x/Projects/sandx", name = "sandx", is_git = true, already_registered = true },
  }
  local res = M.discover_projects(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok without candidates")
  eq(res.registered, false, "nothing registered")
  eq(#calls.ui_picks, 0, "no picker shown")
end)

test("explorer_discover: cancel returns clean nil with no registration", function()
  local M, calls, o = load_actions({
    exec_for = function(argv)
      if table.concat(argv, " "):find("'discover'", 1, true) then
        return "DISCOVER"
      end
      return nil
    end,
  })
  calls.json_results = calls.json_results or {}
  calls.json_results["DISCOVER"] = {
    { path = "/Users/x/Projects/fresh", name = "fresh", is_git = false, already_registered = false },
  }
  calls.pick_results = { { cancelled = true } }
  local res = M.discover_projects(o.ctx, {}, o.opts)
  eq(res, nil, "cancelled is a clean nil")
  local added = false
  for _, argv in ipairs(calls.exec_calls) do
    if table.concat(argv, " "):find("'add'", 1, true) then added = true end
  end
  check(not added, "no registration on cancel")
end)

test("explorer_refresh: surfaces the unavailable count", function()
  local M, calls, o = load_actions({
    exec_for = function(argv)
      if table.concat(argv, " "):find("'refresh'", 1, true) then
        return "REFRESH"
      end
      return nil
    end,
  })
  calls.json_results = calls.json_results or {}
  calls.json_results["REFRESH"] = { ok = true, action = "refresh", id = nil, unavailable = 2 }
  local res = M.refresh_projects(o.ctx, {}, o.opts)
  eq(type(res), "table", "a result table")
  eq(res.ok, true, "refresh ok")
  eq(res.unavailable, 2, "unavailable count parsed from the JSON")
  check(#calls.ui_inputs > 0, "a confirm line was shown")
end)

test("explorer_refresh: a CLI failure surfaces without raising", function()
  local M, calls, o = load_actions({
    exec_for = function(argv)
      if table.concat(argv, " "):find("'refresh'", 1, true) then
        return { ok = false, stdout = "", stderr = "boom", code = 1 }
      end
      return nil
    end,
  })
  local res = M.refresh_projects(o.ctx, {}, o.opts)
  eq(type(res), "table", "an error table, not a raise")
  eq(res.ok, false, "failure is ok=false")
  check(type(res.error) == "string" and #res.error > 0, "error message present")
end)

test("discover and refresh degrade outside Rex", function()
  local M = reload()
  local res = M.discover_projects({}, {}, {})
  eq(res.ok, false, "discover degraded")
  res = M.refresh_projects({}, {}, {})
  eq(res.ok, false, "refresh degraded")
end)

-- ---------------------------------------------------------------------------
-- Right sidebar: panel.lua — find-or-create toggle lifecycle (spec §8).
-- ---------------------------------------------------------------------------

local function load_panel()
  local rex, calls = make_rex()
  _G.rex = rex
  local panel = require("rex-explorer.panel")
  return panel, calls
end

test("panel: the command runs the panel subcommand with a refresh interval", function()
  local panel = load_panel()
  local argv = panel.command({ command = "/x/rex-explorer" })
  eq(argv[1], "sh", "login-shell wrapper")
  eq(argv[3], [[exec "${SHELL:-sh}" -lc "$1"]], "wrapper script")
  eq(argv[5], "'/x/rex-explorer' 'panel' '--refresh' '5'", "default refresh is 5")
  local argv3 = panel.command({ command = "/x/rex-explorer", panel_refresh = 3 })
  eq(argv3[5], "'/x/rex-explorer' 'panel' '--refresh' '3'", "panel_refresh is honored")
end)

test("layout: the default panel pane carries no --session and its label", function()
  -- A session's layout is built before the session exists, so the panel pane
  -- cannot be told its session; it discovers the one its own pane belongs to
  -- from REX_BLOCK. The label is the discovery key panel.toggle matches.
  local layout = require("rex-explorer.layout")
  local argv = layout.panel_command(5, { command = "/x/rex-explorer" })
  eq(table.concat(argv, " "), "/x/rex-explorer panel --refresh 5",
    "no --session: the pane resolves its own")
  local one = layout.panel_command(nil, { command = "/x/rex-explorer" })
  eq(table.concat(one, " "), "/x/rex-explorer panel", "no refresh means one render")
  eq(layout.PANEL_LABEL, "rex-explorer panel", "the label the panel toggle finds")
end)

test("layout: panel = false makes a new session a single shell", function()
  -- The sidebar-off switch. `panel = false` is a default, not a lock: the
  -- explorer_panel action still creates one on demand.
  local layout = require("rex-explorer.layout")
  local off = layout.default({ panel = false })
  eq(off.kind, "single", "no split")
  eq(off.before.kind, "shell", "one shell pane")
  eq(off.after, nil, "no right-hand pane")
  local normalized = layout.normalize(off)
  check(normalized ~= nil, "a single-pane default is a valid description")
  eq(normalized.kind, "single", "it survives normalize")

  -- The same description can be written in a config file.
  local explicit = layout.normalize({ kind = "single", pane = { kind = "shell" } })
  check(explicit ~= nil, "kind = single with a pane")
  eq(explicit.before.kind, "shell", "the single pane")

  -- Without the switch the default still carries the panel.
  eq(layout.default({}).after.kind, "panel", "on by default")
  eq(layout.default(nil).after.kind, "panel", "on with no opts at all")
end)

test("layout: panel_tabs adds --ensure-tabs to the pane's command", function()
  -- One panel per tab: with the option on, the pane fills in every other tab
  -- of its session. Off (the default) it stays one panel for one tab.
  local layout = require("rex-explorer.layout")
  local on = layout.panel_command(5, { command = "/x/rex-explorer", panel_tabs = true })
  eq(table.concat(on, " "), "/x/rex-explorer panel --refresh 5 --ensure-tabs",
    "the backfill is requested")
  local off = layout.panel_command(5, { command = "/x/rex-explorer" })
  eq(table.concat(off, " "), "/x/rex-explorer panel --refresh 5", "off by default")
  local panel = require("rex-explorer.panel")
  local argv = panel.command({ command = "/x/rex-explorer", panel_tabs = true }, "session:1")
  check(argv[5]:find("'--ensure%-tabs'") ~= nil, "the toggle's own panel asks too")
end)

test("panel: panel_side = left reaches the panel command", function()
  local panel = load_panel()
  local left = panel.command({ command = "/x/rex-explorer", panel_side = "left" }, "session:1")
  eq(left[5], "'/x/rex-explorer' 'panel' '--refresh' '5' '--session' 'session:1' '--side' 'left'",
    "the live panel knows its side for viewer splits")
  local right = panel.command({ command = "/x/rex-explorer", panel_side = "right" })
  eq(right[5], "'/x/rex-explorer' 'panel' '--refresh' '5'", "right stays the default")
end)

test("layout: panel_side = left mirrors the default layout", function()
  local layout = require("rex-explorer.layout")
  local left = layout.default({ panel_side = "left" })
  eq(left.before.kind, "panel", "the panel goes first")
  eq(left.after.kind, "shell", "the shell follows")
  eq(left.ratio, 0.28, "the panel takes the before share")
  local right = layout.default({ panel_side = "right" })
  eq(right.before.kind, "shell", "right keeps shell first")
  eq(right.after.kind, "panel", "panel after")
  eq(right.ratio, 0.72, "shell keeps the before share")
  local argv = layout.panel_command(5, { command = "/x/rex-explorer", panel_side = "left" })
  eq(table.concat(argv, " "), "/x/rex-explorer panel --refresh 5 --side left",
    "the layout panel receives its side")
end)

test("panel: toggle creates, moves, and fits the panel on the left when configured", function()
  local panel, calls = load_panel()
  local opts = { command = "/x/rex-explorer", panel_side = "left" }
  local res, err = panel.toggle(opts, "session:1")
  check(res ~= nil, "toggle created: " .. tostring(err))
  eq(calls.new_splits[1].side, "before", "panel goes before the anchor")
  eq(calls.new_splits[1].ratio, 0.28, "the panel takes the before share")
  local split = calls.new_splits[1]
  check(table.concat(split.layout.block.options.command, " "):find("'--side' 'left'", 1, true) ~= nil,
    "the child panel is told its side")
  local fit = nil
  for _, argv in ipairs(calls.exec_calls) do
    local joined = table.concat(argv, " ")
    if joined:find("--fit%-block") then fit = joined end
  end
  check(fit ~= nil and fit:find("'--fit-side' 'left'", 1, true) ~= nil,
    "the width fit knows the panel is on the left")

  local panel2, calls2 = load_panel()
  calls2.list_blocks_result = {
    blocks = {
      { block_id = "block:panel", label = "rex-explorer panel", window_id = "window:other" },
    },
  }
  local moved, merr = panel2.toggle(opts, "session:1")
  check(moved ~= nil, "toggle moved: " .. tostring(merr))
  eq(calls2.moves[1].side, "before", "moved panel goes before the anchor")
  eq(calls2.moves[1].ratio, 0.28, "the panel keeps its before share")
end)

test("panel: toggle creates the panel on the right without taking focus", function()
  local panel, calls = load_panel()
  local res, err = panel.toggle({ command = "/x/rex-explorer" }, "session:1")
  check(res ~= nil, "toggle created: " .. tostring(err))
  eq(res.state, "created", "state")
  eq(#calls.new_splits, 1, "one new_split")
  local split = calls.new_splits[1]
  eq(split.anchor_id, "block:term", "splits beside the active window's focused pane")
  eq(split.direction, "horizontal", "side by side")
  eq(split.side, "after", "on the right")
  eq(split.ratio, 0.72, "the terminal keeps its share: 1 - the panel's 0.28")
  eq(split.focus, false, "focus stays on the terminal")
  eq(split.session_id, "session:1", "acts in the action's session")
  local node = split.layout
  check(node ~= nil and node.block ~= nil, "a layout node with a block")
  local block = node.block
  eq(block.flavor, "com.superlogical.terminal.shell", "a Rex shell block")
  eq(block.label, "rex-explorer panel", "the discovery label")
  check(type(block.options.command) == "table", "command is an argv table")
  check(block.options.command[5]:find("'panel'", 1, true) ~= nil, "runs the panel subcommand")
  local fit = nil
  for _, argv in ipairs(calls.exec_calls) do
    local joined = table.concat(argv, " ")
    if joined:find("--fit%-block") then fit = joined end
  end
  check(fit ~= nil, "the width fit runs through the CLI (actions can't resize): " .. tostring(fit))
  check(fit:find("'--fit-block' 'block:status'", 1, true) ~= nil, "fits the panel block")
  check(fit:find("'--fit-anchor' 'block:term'", 1, true) ~= nil, "against the anchor")
  check(fit:find("'--fit-share' '0.28'", 1, true) ~= nil, "at the default share")
end)

test("panel: toggle hides a panel placed in the active window", function()
  local panel, calls = load_panel()
  calls.list_blocks_result = {
    blocks = {
      { block_id = "block:shell", label = "shell", window_id = "window:active" },
      { block_id = "block:panel", label = "rex-explorer panel", window_id = "window:active" },
    },
  }
  calls.json_results = {
    hidden_ok = { ok = true, action = "panel-hidden" },
    cleared_ok = { ok = true, action = "panel-hidden-cleared" },
  }
  calls.exec_for = function(argv)
    local joined = table.concat(argv, " ")
    if joined:find("'--remember-hidden'", 1, true) then return "hidden_ok" end
    if joined:find("'--forget-hidden'", 1, true) then return "cleared_ok" end
  end
  local res, err = panel.toggle({}, "session:1")
  check(res ~= nil, "toggle hid: " .. tostring(err))
  eq(res.state, "hidden", "state")
  eq(#calls.detaches, 1, "detach_block hides the panel")
  eq(calls.detaches[1].block_id, "block:panel", "detaches the panel block")
  eq(#calls.new_splits, 0, "no second panel is created")
  eq(#calls.moves, 0, "nothing to move")
  local marked = false
  for _, argv in ipairs(calls.exec_calls) do
    local joined = table.concat(argv, " ")
    if joined:find("'--remember-hidden' 'block:panel' '--session' 'session:1' '--window' 'window:active'", 1, true) then
      marked = true
    end
  end
  check(marked, "the hidden marker is recorded for this window before detach")
end)

test("panel: a failed hidden marker stops the hide instead of inviting a backfill", function()
  local panel, calls = load_panel()
  calls.list_blocks_result = {
    blocks = {
      { block_id = "block:panel", label = "rex-explorer panel", window_id = "window:active" },
    },
  }
  calls.exec_for = function()
    return { ok = false, stdout = "", stderr = "no marker", code = 1 }
  end
  local res, err = panel.toggle({}, "session:1")
  eq(res, nil, "hide fails when the marker cannot be written")
  check(tostring(err):find("can't record the hidden panel", 1, true) ~= nil,
    "the reason names the marker")
  eq(#calls.detaches, 0, "the panel stays placed")
end)

test("panel: toggle hides the active window's panel even with an older detached panel", function()
  local panel, calls = load_panel()
  calls.list_blocks_result = {
    blocks = {
      { block_id = "block:old", label = "rex-explorer panel" }, -- detached, listed first
      { block_id = "block:panel", label = "rex-explorer panel", window_id = "window:active" },
    },
  }
  calls.json_results = { hidden_ok = { ok = true } }
  calls.exec_for = function(argv)
    local joined = table.concat(argv, " ")
    if joined:find("'--remember-hidden'", 1, true) then return "hidden_ok" end
  end
  local res, err = panel.toggle({}, "session:1")
  check(res ~= nil, "toggle hid: " .. tostring(err))
  eq(res.state, "hidden", "state")
  eq(calls.detaches[1].block_id, "block:panel", "hides the placed panel in this window")
  eq(#calls.moves, 0, "does not move the stale detached panel into this window")
end)

test("panel: toggle restores the panel remembered hidden in this window", function()
  local panel, calls = load_panel()
  calls.list_blocks_result = {
    blocks = {
      { block_id = "block:other", label = "rex-explorer panel" }, -- detached, listed first
      { block_id = "block:mine", label = "rex-explorer panel" },
    },
  }
  calls.json_results = {
    hidden_get = { ok = true, action = "panel-hidden-get", block_id = "block:mine" },
    cleared_ok = { ok = true },
  }
  calls.exec_for = function(argv)
    local joined = table.concat(argv, " ")
    if joined:find("'--hidden-panel'", 1, true) then return "hidden_get" end
    if joined:find("'--forget-hidden'", 1, true) then return "cleared_ok" end
  end
  local res, err = panel.toggle({}, "session:1")
  check(res ~= nil, "toggle showed: " .. tostring(err))
  eq(res.state, "shown", "state")
  eq(#calls.moves, 1, "moves the remembered block back")
  eq(calls.moves[1].block_id, "block:mine", "not the other detached panel")
  eq(#calls.new_splits, 0, "no duplicate")
end)

test("panel: toggle relocates a panel placed in another window", function()
  local panel, calls = load_panel()
  calls.list_blocks_result = {
    blocks = {
      { block_id = "block:panel", label = "rex-explorer panel", window_id = "window:other" },
    },
  }
  local res, err = panel.toggle({}, "session:1")
  check(res ~= nil, "toggle relocated: " .. tostring(err))
  eq(res.state, "shown", "state")
  eq(#calls.new_splits, 0, "relocating never creates a second panel")
  eq(#calls.moves, 1, "move_block places it beside the anchor")
  eq(calls.moves[1].block_id, "block:panel", "moves the existing panel")
  eq(calls.moves[1].anchor_block_id, "block:term", "beside the active window's focused pane")
  eq(calls.moves[1].side, "after", "on the right")
  local fit = false
  for _, argv in ipairs(calls.exec_calls) do
    if table.concat(argv, " "):find("--fit%-block") then fit = true end
  end
  check(fit, "the move is followed by a width fit through the CLI")
end)

test("panel: toggle shows a detached panel again", function()
  local panel, calls = load_panel()
  calls.list_blocks_result = {
    blocks = {
      { block_id = "block:panel", label = "rex-explorer panel" }, -- no window_id: detached
    },
  }
  calls.json_results = { cleared_ok = { ok = true } }
  calls.exec_for = function(argv)
    local joined = table.concat(argv, " ")
    if joined:find("'--forget-hidden'", 1, true) then return "cleared_ok" end
  end
  local res, err = panel.toggle({}, "session:1")
  check(res ~= nil, "toggle showed: " .. tostring(err))
  eq(res.state, "shown", "state")
  eq(#calls.moves, 1, "a detached panel is moved back, not recreated")
  eq(#calls.new_splits, 0, "no duplicate")
  local cleared = false
  for _, argv in ipairs(calls.exec_calls) do
    local joined = table.concat(argv, " ")
    if joined:find("'--forget-hidden' 'block:panel' '--session' 'session:1'", 1, true) then
      cleared = true
    end
  end
  check(cleared, "showing the panel clears its hidden marker")
end)

test("panel: a block listing that can't be read is an error, never a create", function()
  local panel, calls = load_panel()
  calls.list_blocks_error = "the server is unreachable"
  local res, err = panel.toggle({}, "session:1")
  eq(res, nil, "toggle fails")
  eq(err, "the server is unreachable", "the reason comes back")
  eq(#calls.new_splits, 0, "a failed lookup must not create a duplicate panel")
end)

test("explorer_open: an {ids = {...}} answer picks the first id", function()
  -- Rex documents a prompt answer as text, ids, or cancelled. A prompt that
  -- answers with ids must not read as "no row found".
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:sandx", label = "sandx" } },
  })
  calls.pick_results = { { value = { ids = { "prj-a" } } } }
  calls.json_results["OPEN"] = { id = "prj-a", name = "sandx", root_path = "/Users/x/Projects/sandx" }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(type(res), "table", "a result table, not a failure")
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-a", "the first id resolved to its row")
end)

test("explorer_open: a table answer with neither text nor ids is a cancel", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = {} } }
  local res = M.open_projects(o.ctx, {}, o.opts)
  eq(res, nil, "an empty prompt result is a clean nil, not a crash")
end)

test("panel: files_size and files_dim_ignored reach the panel command", function()
  local panel = load_panel()
  local files = panel.command({ command = "/x/rex-explorer", files_size = "files" }, "session:1")
  check(files[5]:find("'--files%-size' 'files'", 1) ~= nil, "files mode is passed")
  local off = panel.command({ command = "/x/rex-explorer", files_size = "off", files_dim_ignored = false })
  check(off[5]:find("'--files%-size' 'off'", 1) ~= nil, "off mode is passed")
  check(off[5]:find("'--files%-dim%-ignored' 'false'", 1) ~= nil, "dim off is passed")
  local defaults = panel.command({ command = "/x/rex-explorer", files_size = "all", files_dim_ignored = true })
  eq(defaults[5], "'/x/rex-explorer' 'panel' '--refresh' '5'", "defaults add no flags")
  local layout = require("rex-explorer.layout")
  local words = layout.panel_command(5, {
    command = "/x/rex-explorer",
    files_size = "off",
    files_dim_ignored = false,
  })
  eq(table.concat(words, " "),
    "/x/rex-explorer panel --refresh 5 --files-size off --files-dim-ignored false",
    "the default layout passes both options")
end)

test("setup passes files options to the panel it creates", function()
  local M, calls, o = load_actions({
    opts = { command = "/x/rex-explorer", files_size = "off", files_dim_ignored = false },
  })
  local action
  for _, spec in ipairs(calls.actions) do
    if spec.name == "explorer_panel" then action = spec end
  end
  check(action ~= nil, "explorer_panel is registered")
  local res = action.run(o.ctx, {})
  check(res ~= nil, "the panel action ran")
  local created = calls.new_splits[1]
  check(created ~= nil, "a panel was created")
  local command = table.concat(created.layout.block.options.command, " ")
  check(command:find("'--files%-size' 'off'", 1) ~= nil, "files_size passed: " .. command)
  check(command:find("'--files%-dim%-ignored' 'false'", 1) ~= nil,
    "files_dim_ignored passed: " .. command)
end)

test("panel: the command carries the session id for the selection file", function()
  local panel = load_panel()
  local argv = panel.command({ command = "/x/rex-explorer" }, "session:1")
  eq(argv[5], "'/x/rex-explorer' 'panel' '--refresh' '5' '--session' 'session:1'",
    "the session keys the stored selection")
  local bare = panel.command({ command = "/x/rex-explorer" })
  eq(bare[5], "'/x/rex-explorer' 'panel' '--refresh' '5'", "no session, no flag")
end)

test("panel: select stores the project through the CLI", function()
  local panel, calls = load_panel()
  calls.exec_result = '{"ok":true,"action":"panel-select","selected":"prj-a"}'
  calls.json_result = { ok = true, action = "panel-select", selected = "prj-a" }
  local res, err = panel.select({ command = "/x/rex-explorer" }, "session:1", "prj-a")
  check(res ~= nil, "select stored: " .. tostring(err))
  eq(res.selected, "prj-a", "the stored project comes back")
  local joined = table.concat(calls.exec_calls[1], " ")
  check(joined:find("'--select' 'prj%-a'") ~= nil, "the project goes through --select")
  check(joined:find("'--session' 'session:1'") ~= nil, "against the action's session")
end)

test("panel: select without a session is an error, never a CLI call", function()
  local panel, calls = load_panel()
  local res, err = panel.select({}, nil, "prj-a")
  eq(res, nil, "no session means no selection")
  check(err ~= nil and #err > 0, "with a reason")
  eq(#calls.exec_calls, 0, "the CLI is not invoked")
end)

test("explorer_panel_menu: shows toggle and left/right choices, toggle delegates", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "toggle" } }
  local res = M.panel_menu(o.ctx, {}, o.opts)
  eq(type(res), "table", "a result table")
  eq(res.ok, true, "toggle succeeded")
  eq(#calls.ui_picks, 1, "one picker")
  local spec = calls.ui_picks[1]
  eq(spec.title, "Sidebar", "menu title")
  eq(#spec.items, 3, "toggle, left, right")
  eq(spec.items[1].id, "toggle", "first item toggles")
  eq(spec.items[2].id, "left", "second item moves left")
  eq(spec.items[3].id, "right", "third item moves right")
  eq(spec.items[3].subtitle, "current", "marks the current side")
  eq(#calls.new_splits, 1, "toggle created the panel")
  eq(calls.new_splits[1].side, "after", "default side is still right")
end)

test("explorer_panel_menu: moving left stores the side, creates, and updates opts", function()
  local M, calls, o = load_actions({
    exec_for = function(argv)
      local joined = table.concat(argv, " ")
      if joined:find("'--set-side'", 1, true) then
        return '{ ok = true, action = "panel-side", side = "left", session_id = "session:here" }'
      end
    end,
  })
  calls.pick_results = { { value = "left" } }
  local res = M.panel_menu(o.ctx, {}, o.opts)
  check(res ~= nil and res.ok == true, "menu moved the sidebar: " .. tostring(res and res.error))
  eq(res.side, "left", "result side")
  eq(res.state, "created", "created because no panel existed")
  eq(o.opts.panel_side, "left", "shared opts updated for later toggles/layouts")
  local joined = exec_joined(calls)
  check(joined:find("'--set-side' 'left' '--session' 'session:here'", 1, true) ~= nil,
    "side stored through the CLI")
  eq(calls.new_splits[1].side, "before", "new panel goes left")
  eq(calls.new_splits[1].ratio, 0.28, "left panel takes the before share")
end)

test("explorer_panel_menu: moving right relocates an existing panel", function()
  local M, calls, o = load_actions({
    opts = { panel_side = "left" },
    exec_for = function(argv)
      local joined = table.concat(argv, " ")
      if joined:find("'--set-side'", 1, true) then
        return '{ ok = true, action = "panel-side", side = "right", session_id = "session:here" }'
      end
    end,
  })
  calls.list_blocks_result = {
    blocks = {
      { block_id = "block:panel", label = "rex-explorer panel", window_id = "window:active" },
    },
  }
  calls.pick_results = { { value = { ids = { "right" } } } }
  local res = M.panel_menu(o.ctx, {}, o.opts)
  check(res ~= nil and res.ok == true, "menu moved the sidebar: " .. tostring(res and res.error))
  eq(res.side, "right", "result side")
  eq(#calls.new_splits, 0, "existing panel reused")
  eq(calls.moves[1].block_id, "block:panel", "moved the existing panel")
  eq(calls.moves[1].side, "after", "right side")
  eq(calls.moves[1].ratio, 0.72, "right panel leaves 0.72 to the terminal")
  eq(o.opts.panel_side, "right", "shared opts updated")
end)

test("explorer_panel_menu: cancel is a clean nil and degrade reports failure", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { cancelled = true } }
  eq(M.panel_menu(o.ctx, {}, o.opts), nil, "cancel returns nil")
  _G.rex = nil
  package.loaded["rex-explorer"] = nil
  package.loaded["rex-explorer.panel"] = nil
  local D = reload()
  local res = D.panel_menu({}, {}, {})
  eq(res.ok, false, "degraded menu reports failure")
  check(res.error ~= nil and res.error ~= "", "with a reason")
end)

test("explorer_panel_select: stores the picked project for the session", function()
  local M, calls, o = load_actions({
    exec_for = function(argv)
      if table.concat(argv, " "):find("'--select'", 1, true) then
        return 'SELECTED'
      end
    end,
  })
  calls.json_results["SELECTED"] = { ok = true, selected = "prj-a" }
  calls.pick_results = { { value = "prj-a" } }
  local res = M.select_panel_project(o.ctx, {}, o.opts)
  eq(type(res), "table", "a result table")
  eq(res.ok, true, "ok")
  eq(res.selected, "prj-a", "the stored project id")
  eq(res.name, "sandx", "with the project name")
  check(#calls.ui_picks == 1, "one picker")
  check(exec_joined(calls):find("'--select' 'prj%-a'") ~= nil, "the CLI stored it")
end)

test("explorer_panel_select: cancel stores nothing", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { cancelled = true } }
  local res = M.select_panel_project(o.ctx, {}, o.opts)
  eq(res, nil, "cancelled is a clean nil")
  check(not exec_joined(calls):find("'--select'", 1, true), "no selection written")
end)

test("explorer_panel_select: an empty registry is reported, not an empty picker", function()
  local M, calls, o = load_actions()
  calls.json_results = { LIST = {} }
  local res = M.select_panel_project(o.ctx, {}, o.opts)
  eq(res.ok, false, "reports the empty registry")
  check(res.error:find("no projects are registered") ~= nil, "with a clear reason")
  eq(#calls.ui_picks, 0, "no picker over nothing")
end)

test("explorer_panel_select degrades outside Rex", function()
  _G.rex = nil
  package.loaded["rex-explorer"] = nil
  package.loaded["rex-explorer.panel"] = nil
  local M = reload()
  local res = M.select_panel_project({}, {}, {})
  eq(res.ok, false, "degraded select reports failure")
  check(res.error ~= nil and res.error ~= "", "with a reason")
end)

test("panel: toggle_panel degrades outside Rex", function()
  _G.rex = nil
  package.loaded["rex-explorer"] = nil
  package.loaded["rex-explorer.panel"] = nil
  local M = reload()
  local res = M.toggle_panel({}, {}, {})
  eq(res.ok, false, "degraded toggle reports failure")
  check(res.error ~= nil and res.error ~= "", "with a reason")
end)

-- V3 §8.1: a plugin's action lands in the command palette. setup reads the
-- declared actions in one bounded CLI pass and registers one Rex action for
-- each, namespaced under explorer_plugin_*.
test("setup: plugin actions are registered in the palette", function()
  -- The fake decoder falls back to `loadstring("return " .. text)`, so a
  -- Lua table literal is a valid stand-in for the CLI's JSON array.
  local listed = [[{ { id = "git.action.status", title = "Git: Status",
      priority = 30, plugin_id = "git" },
    { id = "tasks.action.run", title = "Tasks: Run",
      priority = 40, plugin_id = "tasks" } }]]
  local M, calls = load_actions({
    exec_for = function(argv)
      local joined = table.concat(argv, " ")
      if joined:find("'plugin' 'actions'", 1, true) then
        return listed
      end
    end,
  })
  eq(#calls.actions, 25, "twenty-three built-ins plus two plugin actions")

  local by_name = {}
  for _, a in ipairs(calls.actions) do by_name[a.name] = a end
  check(by_name["explorer_plugin_git_action_status"] ~= nil,
    "the plugin action is namespaced, not bare")
  eq(by_name["explorer_plugin_git_action_status"].title, "Git: Status", "the plugin's title")
  check(tostring(by_name["explorer_plugin_git_action_status"].description)
    :find("git.action.status", 1, true) ~= nil, "the description names the plugin action")
  eq(by_name["explorer_plugin_tasks_action_run"].title, "Tasks: Run", "the second plugin action")
  eq(by_name["explorer_plugin_git_action_status"].args.action_id, "string",
    "the action id is a declared argument")
  eq(by_name["explorer_plugin_git_action_status"].args.project_id, "string?",
    "the project is optional")
end)

test("setup: a failing action listing never blocks the built-in catalog", function()
  local M, calls = load_actions({
    exec_for = function(argv)
      local joined = table.concat(argv, " ")
      if joined:find("'plugin' 'actions'", 1, true) then
        return { ok = false, stdout = "", stderr = "no database", code = 1 }
      end
    end,
  })
  eq(#calls.actions, 23, "the built-in catalog still registers")
  check(M.plugin_actions_error ~= nil, "the reason is kept for inspection")
end)

test("setup: no plugin actions is the normal case", function()
  local M, calls = load_actions()  -- the default router answers []
  eq(#calls.actions, 23, "only the built-in catalog")
  eq(M.plugin_actions_error, nil, "an empty list is not an error")
end)

test("setup: load context uses rex.exec when rex.exec.session has no session", function()
  local listed = [[{ { id = "git.action.status", title = "Git: Status",
      plugin_id = "git" } }]]
  local M, calls = load_with_rex()
  local session_calls = 0
  _G.rex.exec.session = function()
    session_calls = session_calls + 1
    error("rex.exec.session: there is no session to run the command in.", 0)
  end
  calls.exec_for = function(argv)
    if table.concat(argv, " "):find("'plugin' 'actions'", 1, true) then return listed end
  end
  M.setup({})
  eq(#calls.actions, 24, "built-ins plus the plugin action")
  eq(session_calls, 0, "rex.exec.session not called at load")
  eq(#calls.exec_calls, 1, "plain rex.exec used at load")
  eq(M.plugin_actions_error, nil, "no error recorded")
  eq(M.plugin_actions_pending, false, "nothing pending")
end)

test("an action prefers rex.exec.session when present", function()
  local M, calls, o = load_actions({
    exec_for = function(argv)
      if table.concat(argv, " "):find("'refresh'", 1, true) then
        return "{ unavailable = 0 }"
      end
    end,
  })
  local session_calls = 0
  _G.rex.exec.session = function()
    session_calls = session_calls + 1
    return { ok = true, output = "{ unavailable = 0 }" }
  end
  local res = M.refresh_projects(o.ctx, {}, o.opts)
  eq(res.ok, true, "action succeeded through session exec")
  eq(session_calls, 1, "session exec preferred inside the action")
  eq(#calls.exec_calls, 0, "plain rex.exec not used")
end)

test("an action falls back to rex.exec when rex.exec.session has no session", function()
  local M, calls, o = load_actions({
    exec_for = function(argv)
      if table.concat(argv, " "):find("'refresh'", 1, true) then
        return "{ unavailable = 0 }"
      end
    end,
  })
  local session_calls = 0
  _G.rex.exec.session = function()
    session_calls = session_calls + 1
    error("rex.exec.session: there is no session to run the command in.", 0)
  end
  local res = M.refresh_projects(o.ctx, {}, o.opts)
  eq(res.ok, true, "action succeeded through fallback")
  eq(session_calls, 1, "session exec tried first")
  eq(#calls.exec_calls, 1, "plain rex.exec retried once")
end)

test("setup: plugin actions retry lazily on the first action when load has no exec", function()
  local listed = [[{ { id = "git.action.status", title = "Git: Status",
      plugin_id = "git" } }]]
  local M, calls = load_with_rex()
  local real_exec = _G.rex.exec
  local session_calls = 0
  -- Neither exec is usable at load (config check): plain rex.exec throws,
  -- and rex.exec.session exists but must never be asked at load.
  _G.rex.exec = setmetatable({
    session = function()
      session_calls = session_calls + 1
      error("rex.exec.session: this script cannot make API calls, so it cannot create a terminal.", 0)
    end,
  }, {
    __call = function() error("plain exec unavailable", 0) end,
  })
  M.setup({})
  _G.rex.exec = real_exec
  eq(session_calls, 0, "rex.exec.session not called at load")
  eq(#calls.actions, 23, "built-ins registered")
  eq(M.plugin_actions_pending, true, "plugin listing pending")
  check(M.plugin_actions_error ~= nil, "load failure reason kept")
  calls.exec_for = function(argv)
    local joined = table.concat(argv, " ")
    if joined:find("'plugin' 'actions'", 1, true) then return listed end
    if joined:find("'refresh'", 1, true) then return "{ unavailable = 0 }" end
  end
  local by_name = {}
  for _, a in ipairs(calls.actions) do by_name[a.name] = a end
  local res = by_name["explorer_refresh"].run({}, {})
  eq(res.ok, true, "the action ran")
  eq(M.plugin_actions_pending, false, "pending cleared")
  eq(M.plugin_actions_error, nil, "error cleared after successful retry")
  eq(#calls.actions, 24, "plugin action registered from the action context")
end)

test("setup: a failed lazy plugin registration is kept, not raised", function()
  local listed = [[{ { id = "git.action.status", title = "Git: Status",
      plugin_id = "git" } }]]
  local M, calls = load_with_rex()
  local real_exec = _G.rex.exec
  _G.rex.exec = nil
  M.setup({})
  _G.rex.exec = real_exec
  local real_action = _G.rex.action
  _G.rex.action = function()
    error("actions are closed after load", 0)
  end
  calls.exec_for = function(argv)
    local joined = table.concat(argv, " ")
    if joined:find("'plugin' 'actions'", 1, true) then return listed end
    if joined:find("'refresh'", 1, true) then return "{ unavailable = 0 }" end
  end
  local by_name = {}
  for _, a in ipairs(calls.actions) do by_name[a.name] = a end
  local res = by_name["explorer_refresh"].run({}, {})
  _G.rex.action = real_action
  eq(res.ok, true, "the action still ran")
  check(M.plugin_actions_error ~= nil
    and tostring(M.plugin_actions_error):find("actions are closed", 1, true) ~= nil,
    "registration error kept in plugin_actions_error")
end)

-- The shell-quoted command line of the `plugin run` call (cli.argv puts it
-- last). Empty when no such call happened.
local function plugin_run_argv(calls)
  for _, argv in ipairs(calls.exec_calls) do
    local joined = argv[5] or ""
    if joined:find("'plugin' 'run'", 1, true) then return joined end
  end
  return ""
end

test("run_plugin_action: the CLI runs exactly the plugin command", function()
  local M, calls, o = load_actions()
  -- The fake JSON decoder falls back to a Lua literal, so this stands in for
  -- `{"result":{"result":{"message":"branch main: clean"}}}` -- the runtime's
  -- envelope around the plugin's own answer.
  calls.exec_result = '{ result = { result = { message = "branch main: clean" } } }'
  local res = M.run_plugin_action(o.ctx,
    { action_id = "git.action.status", project_id = "sandx" }, o.opts)
  eq(res.ok, true, "ok")
  eq(res.action, "git.action.status", "the action id comes back")
  eq(res.result.result.result.message, "branch main: clean", "the plugin's result is passed through")
  -- Two calls: the picker's project listing, then the action itself.
  eq(#calls.exec_calls, 2, "the listing and the action")
  eq(plugin_run_argv(calls),
    "'rex-explorer' 'plugin' 'run' 'git.action.status' '--project' 'prj-a'",
    "the resolved project reaches the CLI")
end)

test("run_plugin_action: no project asks with the picker", function()
  -- The palette's own row is clicked without arguments. Without a picker a
  -- plugin action could only ever answer "missing project root", which is
  -- what made the click look dead.
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" } }
  calls.exec_result = '{ result = { result = { message = "branch main: clean" } } }'
  local res = M.run_plugin_action(o.ctx, { action_id = "git.action.status" }, o.opts)
  eq(res.ok, true, "ok")
  eq(#calls.ui_picks, 1, "the picker was offered")
  eq(calls.ui_picks[1].title, "Projects", "the same picker every action uses")
  eq(res.project_id, "prj-a", "the picked project is reported")
  eq(plugin_run_argv(calls),
    "'rex-explorer' 'plugin' 'run' 'git.action.status' '--project' 'prj-a'",
    "the picked project reaches the CLI")
end)

test("run_plugin_action: cancelling the picker runs nothing", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { cancelled = true } }
  local res = M.run_plugin_action(o.ctx, { action_id = "git.action.status" }, o.opts)
  eq(res, nil, "a cancel is a clean nil")
  eq(mutation_joined(calls), "", "no plugin call")
  eq(plugin_run_argv(calls), "", "the plugin was never asked")
end)

test("run_plugin_action: the plugin's message comes back in the result", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" } }
  calls.exec_result = '{ result = { result = { message = "branch main: clean" } } }'
  local res = M.run_plugin_action(o.ctx, { action_id = "git.action.status" }, o.opts)
  eq(res.message, "branch main: clean", "the plugin's own line")
end)

test("run_plugin_action: success opens no modal", function()
  -- cli.confirm is a modal (rex.ui.input). A modal after every click reads
  -- as a dead click, and Rex drops client.action while one is open.
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" } }
  calls.exec_result = '{ result = { result = { message = "branch main: clean" } } }'
  M.run_plugin_action(o.ctx, { action_id = "git.action.status" }, o.opts)
  eq(#calls.ui_inputs, 0, "no confirm line on success")
end)

test("run_plugin_action: a bare string result is reported too", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" } }
  calls.exec_result = '{ result = "fetch complete" }'
  local res = M.run_plugin_action(o.ctx, { action_id = "git.action.fetch" }, o.opts)
  eq(res.ok, true, "ok")
  eq(res.message, "fetch complete", "a plain answer is passed through verbatim")
end)

test("run_plugin_action: a result with no message reports nil", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "prj-a" } }
  calls.exec_result = '{ result = { rows = { 1, 2 } } }'
  local res = M.run_plugin_action(o.ctx, { action_id = "x.y" }, o.opts)
  eq(res.message, nil, "nothing to report")
  eq(#calls.ui_inputs, 0, "and no modal")
end)

test("run_plugin_action: a project resolves to its id", function()
  local M, calls, o = load_actions()
  calls.exec_result = '{ result = {} }'
  local res = M.run_plugin_action(o.ctx,
    { action_id = "git.action.fetch", project_id = "sandx" }, o.opts)
  eq(res.ok, true, "ok")
  -- The argv's last element is the shell-quoted command line (cli.argv).
  eq(plugin_run_argv(calls),
    "'rex-explorer' 'plugin' 'run' 'git.action.fetch' '--project' 'prj-a'",
    "the project id, not the typed name, reaches the CLI")
end)

test("run_plugin_action: an unknown project is refused before the CLI runs", function()
  local M, calls, o = load_actions()
  local res = M.run_plugin_action(o.ctx,
    { action_id = "git.action.fetch", project_id = "nope" }, o.opts)
  eq(res.ok, false, "refused")
  check(tostring(res.error):find("no project has the id or name nope", 1, true) ~= nil,
    "with a clear reason")
  eq(mutation_joined(calls), "", "no plugin call")
end)

test("run_plugin_action: a missing action id is refused, not run", function()
  local M, calls, o = load_actions()
  local res = M.run_plugin_action(o.ctx, {}, o.opts)
  eq(res.ok, false, "refused")
  eq(mutation_joined(calls), "", "no plugin call")
end)

test("run_plugin_action: a CLI failure is surfaced", function()
  local M, _calls, o = load_actions({
    exec_for = function(argv)
      local joined = table.concat(argv, " ")
      if joined:find("'plugin' 'run'", 1, true) then
        return { ok = false, stdout = "", stderr = "no plugin declares the action x.y", code = 1 }
      end
    end,
  })
  local res = M.run_plugin_action(o.ctx,
    { action_id = "x.y", project_id = "sandx" }, o.opts)
  eq(res.ok, false, "failure reported")
  check(tostring(res.error):find("no plugin declares the action x.y", 1, true) ~= nil,
    "the plugin's reason reaches the user")
end)

-- ---------------------------------------------------------------------------
-- Session switching on the right: the session list in the panel, and the two
-- palette actions that change it.
-- ---------------------------------------------------------------------------

test("switch_session: the current session is first and marked", function()
  local M, calls, o = load_actions({
    sessions = {
      { session_id = "session:a", label = "alpha" },
      { session_id = "session:here", label = "current-one" },
      { session_id = "session:b", label = "beta" },
    },
  })
  calls.pick_results = { { value = "session:b" } }
  local res = M.switch_session(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.session_id, "session:b", "the picked session")
  eq(res.label, "beta", "and its label")

  local spec = calls.ui_picks[1]
  eq(spec.title, "Rex sessions", "picker title")
  eq(#spec.items, 3, "one item per live session")
  eq(spec.items[1].id, "session:here", "the current session sorts first")
  eq(spec.items[1].subtitle, "current", "and says so")
  eq(spec.items[2].id, "session:a", "the rest keep Rex's order")
  eq(spec.items[3].id, "session:b", "including the last")

  eq(#calls.client_queues, 1, "one client.queue")
  eq(calls.client_queues[1].action, "session.select", "session.select")
  eq(calls.client_queues[1].args.session_id, "session:b", "the picked session id")
end)

test("switch_session: a named session skips the picker", function()
  -- What a key binding uses: explorer_session_switch with session_id.
  local M, calls, o = load_actions({
    sessions = {
      { session_id = "session:a", label = "alpha" },
      { session_id = "session:b", label = "beta" },
    },
  })
  local res = M.switch_session(o.ctx, { session_id = "session:b" }, o.opts)
  eq(res.ok, true, "ok")
  eq(res.session_id, "session:b", "switched")
  eq(res.label, "beta", "the label")
  eq(#calls.ui_picks, 0, "no picker opened")
  eq(calls.client_queues[1].args.session_id, "session:b", "session.select")
end)

test("switch_session: a stale binding is an error, not a silent no-op", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:a", label = "alpha" } },
  })
  local res = M.switch_session(o.ctx, { session_id = "session:gone" }, o.opts)
  eq(res.ok, false, "reported")
  check(tostring(res.error):find("no live Rex session", 1, true) ~= nil, "the reason is clear")
  eq(#calls.client_queues, 0, "nothing switched")
end)

test("switch_session: cancel switches nothing", function()
  local M, calls, o = load_actions({
    sessions = { { session_id = "session:a", label = "alpha" } },
  })
  calls.pick_results = { { cancelled = true } }
  local res = M.switch_session(o.ctx, {}, o.opts)
  eq(res, nil, "cancel returns nil")
  eq(#calls.client_queues, 0, "no session.select")
end)

test("switch_session: no live sessions is an error, not an empty picker", function()
  local M, calls, o = load_actions({ sessions = {} })
  local res = M.switch_session(o.ctx, {}, o.opts)
  eq(res.ok, false, "reported")
  check(tostring(res.error):find("no Rex sessions", 1, true) ~= nil, "the reason is clear")
  eq(#calls.ui_picks, 0, "the picker never opened")
end)

test("switch_session: a failing session.list is surfaced", function()
  local M, calls, o = load_actions({ sessions = {} })
  calls.rex_results = {} -- no fake: rex.call returns nil, "no fake for session.list"
  local res = M.switch_session(o.ctx, {}, o.opts)
  eq(res.ok, false, "reported")
  check(tostring(res.error):find("can't list Rex sessions", 1, true) ~= nil, "the reason is clear")
end)

test("switch_session: a script with no client cannot switch", function()
  local M, calls, o = load_actions({
    ctx = { session_id = "session:here" },  -- no client_id
    sessions = { { session_id = "session:a", label = "alpha" } },
  })
  calls.pick_results = { { value = "session:a" } }
  local res = M.switch_session(o.ctx, {}, o.opts)
  eq(res.ok, false, "the gap is reported, not silent")
  check(tostring(res.error):find("no Rex app", 1, true) ~= nil, "the reason names the cause")
end)

test("new_session: creates through session.create and shows it", function()
  local M, calls, o = load_actions({ sessions = {} })
  calls.input_results = { { value = "Scratch Pad" } }
  local res = M.new_session(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.session_id, "session:made", "the new session")
  eq(res.label, "scratch-pad", "the label is slugified like every session label")
  eq(res.foregrounded, true, "shown")

  eq(calls.ui_inputs[1].title, "New session label", "input title")
  local created
  for _, c in ipairs(calls.rex_calls) do
    if c.method == "session.create" then created = c end
  end
  check(created ~= nil, "session.create called")
  eq(created.args.label, "scratch-pad", "an already-slugged label")
  -- The session opens like a project-opened one: shell on the left, the panel
  -- on the right, so it never starts as a bare tab next to sessions that do
  -- have a sidebar.
  check(created.args.initial_windows ~= nil, "a layout is supplied")
  check(created.args.initial_windows[1].layout ~= nil, "the composed layout")
  eq(#calls.client_queues, 1, "one client.queue")
  eq(calls.client_queues[1].args.session_id, "session:made", "the new session is selected")
end)

test("new_session: a typed table answer and a blank label", function()
  local M, calls, o = load_actions({ sessions = {} })
  -- Rex documents a prompt answer as { text = ... }.
  calls.input_results = { { value = { text = "work" } } }
  local res = M.new_session(o.ctx, {}, o.opts)
  eq(res.ok, true, "the table answer is read")
  eq(res.label, "work", "the text is the label")

  local M2, calls2, o2 = load_actions({ sessions = {} })
  calls2.input_results = { { value = "   " } }
  local blank = M2.new_session(o2.ctx, {}, o2.opts)
  eq(blank.ok, false, "a blank label is refused")
  eq(#calls2.rex_calls, 0, "nothing was created")
end)

test("new_session: cancel creates nothing", function()
  local M, calls, o = load_actions({ sessions = {} })
  calls.input_results = { { cancelled = true } }
  local res = M.new_session(o.ctx, {}, o.opts)
  eq(res, nil, "cancel returns nil")
  eq(#calls.rex_calls, 0, "no session.create")
  eq(#calls.client_queues, 0, "no session.select")
end)

-- ---------------------------------------------------------------------------
-- explorer_file_open: quick-open a project file in the viewer.
-- ---------------------------------------------------------------------------

test("explorer_file_open: stored selection lists files and opens the pick", function()
  local M, calls, o = load_actions()
  calls.pick_results = { { value = "src/lib.rs" } }
  local res = M.open_file(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-a", "selected project")
  eq(res.name, "sandx", "project name")
  eq(res.path, "src/lib.rs", "picked path")
  eq(res.viewer_block_id, "block:viewer", "viewer block")
  eq(res.reused, false, "fresh viewer")

  eq(#calls.ui_picks, 1, "only the file picker opened")
  local picker = calls.ui_picks[1]
  eq(picker.title, "sandx: files", "file picker title")
  eq(picker.placeholder, "Filter files", "filter placeholder")
  eq(#picker.items, 2, "one row per file")
  eq(picker.items[1].id, "src/lib.rs", "relative path is the id")
  eq(picker.items[1].title, "src/lib.rs", "relative path is the title")
  eq(picker.items[1].icon, "document", "document icon")

  local joined = exec_joined(calls)
  check(joined:find("'files' '--session' 'session:here' '--format' 'json'", 1, true) ~= nil,
    "stored selection listing asked for the session")
  check(joined:find(
    "'open-file' '--project' 'prj-a' '--path' 'src/lib.rs' '--session' 'session:here' '--side' 'right' '--format' 'json' '--anchor' 'block:here'",
    1, true) ~= nil, "open-file called with the picked values")
  eq(#calls.ui_inputs, 0, "no confirm on success")
end)

test("explorer_file_open: no stored selection opens the project picker first", function()
  local M, calls, o = load_actions()
  calls.json_results["FILES_NULL"] = {
    project_id = nil, project_name = nil, root_path = nil,
    query = nil, files = {}, total = 0, truncated = false,
  }
  local base = calls.exec_for
  calls.exec_for = function(argv)
    local joined = table.concat(argv, " ")
    if joined:find("'files' '--session'", 1, true) then return "FILES_NULL" end
    return base(argv)
  end
  calls.pick_results = { { value = "prj-a" }, { value = "README.md" } }
  local res = M.open_file(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(res.path, "README.md", "picked path")
  eq(#calls.ui_picks, 2, "project picker then file picker")
  eq(calls.ui_picks[1].title, "Projects", "project picker")
  eq(calls.ui_picks[2].title, "sandx: files", "file picker")

  local joined = exec_joined(calls)
  check(joined:find("'files' '--session' 'session:here'", 1, true) ~= nil,
    "stored selection was checked")
  check(joined:find("'files' '--project' 'prj-a' '--format' 'json'", 1, true) ~= nil,
    "picked project's files were listed")
end)

test("explorer_file_open: args.project_id skips the selection lookup and picker", function()
  local M, calls, o = load_actions({
    files = {
      project_id = "prj-b", project_name = "other",
      root_path = "/Users/x/Projects/other", query = nil,
      files = { "README.md" }, total = 1, truncated = false,
    },
    open_file = {
      ok = true, project_id = "prj-b",
      root_path = "/Users/x/Projects/other", path = "README.md",
      viewer_block_id = "block:viewer", reused = false,
    },
  })
  calls.pick_results = { { value = "README.md" } }
  local res = M.open_file(o.ctx, { project_id = "prj-b" }, o.opts)
  eq(res.ok, true, "ok")
  eq(res.project_id, "prj-b", "named project")
  eq(#calls.ui_picks, 1, "only the file picker opened")
  local joined = exec_joined(calls)
  check(joined:find("'files' '--project' 'prj-b' '--format' 'json'", 1, true) ~= nil,
    "named project's files were listed")
  check(joined:find("'files' '--session'", 1, true) == nil,
    "no stored-selection lookup")
end)

test("explorer_file_open: cancelling either picker opens nothing", function()
  local M, calls, o = load_actions()
  calls.json_results["FILES_NULL"] = {
    project_id = nil, project_name = nil, root_path = nil,
    query = nil, files = {}, total = 0, truncated = false,
  }
  local base = calls.exec_for
  calls.exec_for = function(argv)
    local joined = table.concat(argv, " ")
    if joined:find("'files' '--session'", 1, true) then return "FILES_NULL" end
    return base(argv)
  end
  calls.pick_results = { { cancelled = true } }
  local res = M.open_file(o.ctx, {}, o.opts)
  eq(res, nil, "project picker cancel returns nil")
  eq(#calls.ui_picks, 1, "only the project picker")
  check(exec_joined(calls):find("'open-file'", 1, true) == nil, "no viewer open")

  local M2, calls2, o2 = load_actions()
  calls2.pick_results = { { cancelled = true } }
  local res2 = M2.open_file(o2.ctx, {}, o2.opts)
  eq(res2, nil, "file picker cancel returns nil")
  eq(#calls2.ui_inputs, 0, "no error shown")
  check(exec_joined(calls2):find("'open-file'", 1, true) == nil, "no viewer open")
end)

test("explorer_file_open: CLI failures are surfaced through the confirm line", function()
  local M, calls, o = load_actions()
  local base = calls.exec_for
  calls.exec_for = function(argv)
    local joined = table.concat(argv, " ")
    if joined:find("'files'", 1, true) then
      return { ok = false, stdout = "", stderr = "Error: database is locked", code = 1 }
    end
    return base(argv)
  end
  local res = M.open_file(o.ctx, {}, o.opts)
  eq(res.ok, false, "files failure reported")
  check(tostring(res.error):find("database is locked", 1, true) ~= nil, "the CLI reason")
  eq(#calls.ui_inputs, 1, "shown on the confirm line")

  local M2, calls2, o2 = load_actions()
  calls2.pick_results = { { value = "README.md" } }
  local base2 = calls2.exec_for
  calls2.exec_for = function(argv)
    local joined = table.concat(argv, " ")
    if joined:find("'open-file'", 1, true) then
      return { ok = false, stdout = "", stderr = "Error: no viewer", code = 1 }
    end
    return base2(argv)
  end
  local res2 = M2.open_file(o2.ctx, {}, o2.opts)
  eq(res2.ok, false, "open-file failure reported")
  check(tostring(res2.error):find("no viewer", 1, true) ~= nil, "the CLI reason")
  eq(#calls2.ui_inputs, 1, "shown on the confirm line")
end)

test("explorer_file_open: a truncated list asks for a narrowing filter first", function()
  local M, calls, o = load_actions()
  calls.json_results["FILES_TRUNC"] = {
    project_id = "prj-a", project_name = "sandx",
    root_path = "/Users/x/Projects/sandx", query = nil,
    files = { "a.txt", "b.txt" }, total = 2005, truncated = true,
  }
  calls.json_results["FILES_NARROW"] = {
    project_id = "prj-a", project_name = "sandx",
    root_path = "/Users/x/Projects/sandx", query = "lib",
    files = { "src/lib.rs" }, total = 1, truncated = false,
  }
  local base = calls.exec_for
  calls.exec_for = function(argv)
    local joined = table.concat(argv, " ")
    if joined:find("'files'", 1, true) then
      if joined:find("'--query'", 1, true) then return "FILES_NARROW" end
      return "FILES_TRUNC"
    end
    return base(argv)
  end
  calls.input_results = { { value = " lib " } }
  calls.pick_results = { { value = "src/lib.rs" } }
  local res = M.open_file(o.ctx, {}, o.opts)
  eq(res.ok, true, "ok")
  eq(#calls.ui_inputs, 1, "one filter prompt")
  eq(calls.ui_inputs[1].title, "sandx: narrow files", "filter title")
  check(exec_joined(calls):find(
    "'files' '--project' 'prj-a' '--query' 'lib' '--format' 'json'", 1, true) ~= nil,
    "narrowed listing used the trimmed query")
  eq(#calls.ui_picks, 1, "only the file picker opened")
  eq(calls.ui_picks[1].items[1].id, "src/lib.rs", "narrowed path")
end)

test("explorer_file_open: an empty listing reports why and opens no picker", function()
  local M, calls, o = load_actions({
    files = {
      project_id = "prj-a", project_name = "sandx",
      root_path = "/Users/x/Projects/sandx", query = nil,
      files = {}, total = 0, truncated = false,
    },
  })
  local res = M.open_file(o.ctx, {}, o.opts)
  eq(res.ok, false, "reported")
  check(tostring(res.error):find("no files found in sandx", 1, true) ~= nil, "the reason")
  eq(#calls.ui_picks, 0, "no file picker")
  eq(#calls.ui_inputs, 1, "shown on the confirm line")
end)



-- ---------------------------------------------------------------------------
-- explorer_git_open: open or reuse the floating Git workspace.
-- ---------------------------------------------------------------------------

test("explorer_git_open: uses the focused pane cwd and returns the layer", function()
  local M, calls, o = load_actions()
  calls.process = { foreground = { cwd = "/Users/x/Projects/sandx" } }
  local res = M.open_git(o.ctx, { view = "graph" }, o.opts)
  eq(res.ok, true, "ok")
  eq(res.layer_id, "layer:git", "layer id")
  eq(res.block_id, "block:git", "block id")
  eq(res.created, true, "created")
  eq(res.repo, "/Users/x/Projects/sandx", "repo from pane cwd")
  eq(res.session_id, "session:here", "session id")
  eq(res.view, "graph", "view passed through")
  local joined = exec_joined(calls)
  check(joined:find(
    "'git-workspace-open' '--session' 'session:here' '--repo' '/Users/x/Projects/sandx' '--view' 'graph' '--format' 'json'",
    1, true) ~= nil, "CLI argv: " .. joined)
  eq(#calls.block_calls, 1, "pane read once")
  eq(calls.block_calls[1].method, "process", "pane process facts")
end)

test("explorer_git_open: passes optional sha, file and side as CLI flags", function()
  local M, calls, o = load_actions()
  calls.process = { foreground = { cwd = "/Users/x/Projects/sandx" } }
  local sha = "0123456789abcdef0123456789abcdef01234567"
  local res = M.open_git(o.ctx, {
    view = "commit",
    sha = sha,
    file = "dir/it's file.txt",
    side = "staged",
  }, o.opts)
  eq(res.ok, true, "ok")
  eq(res.view, "commit", "view passed through")
  local joined = exec_joined(calls)
  check(joined:find(
    "'git-workspace-open' '--session' 'session:here' '--repo' '/Users/x/Projects/sandx' '--view' 'commit' "
      .. "'--sha' '" .. sha .. "' '--file' 'dir/it'\\''s file.txt' '--side' 'staged' '--format' 'json'",
    1, true) ~= nil, "CLI argv: " .. joined)

  -- Empty optional args are omitted, keeping the plain open argv.
  local _ = M.open_git(o.ctx, { view = "changes", sha = "", file = "", side = "" }, o.opts)
  local plain = table.concat(calls.exec_calls[#calls.exec_calls], " ")
  check(plain:find("'--view' 'changes' '--format' 'json'", 1, true) ~= nil,
    "empty view args omitted: " .. plain)
  check(plain:find("'--sha'", 1, true) == nil, "no sha flag: " .. plain)
  check(plain:find("'--file'", 1, true) == nil, "no file flag: " .. plain)
  check(plain:find("'--side'", 1, true) == nil, "no side flag: " .. plain)
end)

test("explorer_git_open: CLI failure is surfaced through the confirm line", function()
  local M, calls, o = load_actions({
    exec_for = function(argv)
      if table.concat(argv, " "):find("'git-workspace-open'", 1, true) then
        return { ok = false, stdout = "", stderr = "Error: not a git repository", code = 1 }
      end
    end,
  })
  calls.process = { foreground = { cwd = "/Users/x/Projects/plain" } }
  local res = M.open_git(o.ctx, {}, o.opts)
  eq(type(res), "table", "a result table, not a raise")
  eq(res.ok, false, "ok false")
  check(tostring(res.error):find("not a git repository", 1, true) ~= nil, "reason")
  eq(#calls.ui_inputs, 1, "error shown")
end)

test("explorer_git_open: missing session and missing pane cwd fail cleanly", function()
  local M, calls, o = load_actions()
  local no_session = M.open_git({}, {}, o.opts)
  eq(no_session.ok, false, "no session")
  check(tostring(no_session.error):find("session", 1, true) ~= nil, "session error")
  local no_cwd = M.open_git(o.ctx, {}, o.opts)
  eq(no_cwd.ok, false, "no pane cwd")
  check(tostring(no_cwd.error):find("directory", 1, true) ~= nil, "cwd error")
end)

test("explorer_git_open: registered action is pcall-guarded", function()
  local _, calls, o = load_actions()
  local action
  for _, candidate in ipairs(calls.actions) do
    if candidate.name == "explorer_git_open" then action = candidate end
  end
  check(action ~= nil, "action registered")
  eq(action.args.view, "string?", "view arg")
  eq(action.args.sha, "string?", "sha arg")
  eq(action.args.file, "string?", "file arg")
  eq(action.args.side, "string?", "side arg")
  calls.process = { foreground = { cwd = "/tmp" } }
  calls.exec_throws = true
  local res = action.run(o.ctx, { view = "changes" })
  eq(type(res), "table", "a result table, not a raise")
  eq(res.ok, false, "failed")
  check(#calls.ui_inputs >= 1, "confirm line used")
end)

-- ---------------------------------------------------------------------------
-- explorer_git_confirm / explorer_git_input: UI-only dialogs (design §11).
-- ---------------------------------------------------------------------------

local function find_action(calls, name)
  for _, action in ipairs(calls.actions) do
    if action.name == name then return action end
  end
end

test("explorer_git_confirm: yes, cancel, why and error paths all return tables", function()
  local _, calls, o = load_actions()
  local action = find_action(calls, "explorer_git_confirm")
  check(action ~= nil, "confirm action registered")
  calls.pick_results = { { value = "confirm" } }
  local res = action.run(o.ctx, { title = "Discard 1 file?", detail = "d", confirm = "Discard" })
  eq(type(res), "table", "yes is a table")
  eq(res.confirmed, true, "yes proceeds")
  eq(calls.ui_picks[1].title, "Discard 1 file?", "title passed")
  eq(calls.ui_picks[1].placeholder, "d", "detail passed")
  eq(calls.ui_picks[1].items[1].title, "Discard", "confirm label passed")
  eq(calls.ui_picks[1].items[2].title, "Cancel", "cancel second when safe")

  -- Destructive dialogs list Cancel first so Enter never confirms.
  calls.pick_results = { { value = "cancel" } }
  local danger = action.run(o.ctx, {
    title = "Discard changes in 1 file?", detail = "d", confirm = "Discard 1 file", danger = true,
  })
  eq(danger.confirmed, false, "cancel first is no")
  eq(calls.ui_picks[2].items[1].title, "Cancel", "danger: cancel first")
  eq(calls.ui_picks[2].items[2].title, "Discard 1 file", "danger: confirm second")

  calls.pick_results = { { cancelled = true } }
  local cancelled = action.run(o.ctx, { title = "t", confirm = "c" })
  eq(cancelled.confirmed, false, "cancel is no")
  eq(cancelled.why, "cancelled", "why preserved")

  calls.pick_results = { { value = "cancel" } }
  eq(action.run(o.ctx, { title = "t", confirm = "c" }).confirmed, false, "cancel item is no")

  local original = rex.ui.pick
  rex.ui.pick = nil
  local broken = action.run(o.ctx, { title = "t", confirm = "c" })
  rex.ui.pick = original
  eq(type(broken), "table", "missing pick still returns a table")
  eq(broken.confirmed, false, "missing pick is no")
  check(tostring(broken.why) ~= nil, "error carried in why")

  -- UI errors are not swallowed (pcall breaks the picker's yield): they
  -- escape the action boundary; the Rust CLI treats the failed call as no.
  local original_pick = rex.ui.pick
  rex.ui.pick = function() error("pick exploded", 0) end
  local escaped_ok, escaped_err = pcall(action.run, o.ctx, { title = "t", confirm = "c" })
  rex.ui.pick = original_pick
  eq(escaped_ok, false, "UI error escapes the action")
  check(tostring(escaped_err):find("pick exploded", 1, true) ~= nil, "error text preserved")

  local exec_before = #calls.exec_calls
  calls.pick_results = { { value = "confirm" } }
  action.run(o.ctx, { title = "t", confirm = "c" })
  eq(#calls.exec_calls, exec_before, "confirm never spawns git")
end)

test("explorer_git_input: text, empty, cancel and error paths all return tables", function()
  local _, calls, o = load_actions()
  local action = find_action(calls, "explorer_git_input")
  check(action ~= nil, "input action registered")
  calls.input_results = { { value = "feat: subject" } }
  local res = action.run(o.ctx, { title = "Commit message", placeholder = "p", value = "v" })
  eq(type(res), "table", "text is a table")
  eq(res.text, "feat: subject", "text returned")
  eq(calls.ui_inputs[1].title, "Commit message", "title passed")
  eq(calls.ui_inputs[1].placeholder, "p", "placeholder passed")
  eq(calls.ui_inputs[1].value, "v", "value passed")

  calls.input_results = { { value = "" } }
  local empty = action.run(o.ctx, { title = "t" })
  eq(empty.text, "", "empty text preserved")

  calls.input_results = { { cancelled = true } }
  local cancelled = action.run(o.ctx, { title = "t" })
  eq(cancelled.text, nil, "cancel has no text")
  eq(cancelled.why, "cancelled", "why preserved")

  local original = rex.ui.input
  rex.ui.input = nil
  local broken = action.run(o.ctx, { title = "t" })
  rex.ui.input = original
  eq(type(broken), "table", "missing input still returns a table")
  eq(broken.text, nil, "missing input has no text")
  check(tostring(broken.why) ~= nil, "error carried in why")

  local original_input = rex.ui.input
  rex.ui.input = function() error("input exploded", 0) end
  local escaped_ok, escaped_err = pcall(action.run, o.ctx, { title = "t" })
  rex.ui.input = original_input
  eq(escaped_ok, false, "UI error escapes the action")
  check(tostring(escaped_err):find("input exploded", 1, true) ~= nil, "error text preserved")

  local exec_before = #calls.exec_calls
  calls.input_results = { { value = "msg" } }
  action.run(o.ctx, { title = "t" })
  eq(#calls.exec_calls, exec_before, "input never spawns git")
end)

test("explorer_git_pick: options decode, pick, cancel and error paths return tables", function()
  local _, calls, o = load_actions()
  local action = find_action(calls, "explorer_git_pick")
  check(action ~= nil, "pick action registered")
  local options = '[{"id":"1","title":"parent 1"},{"id":"2","title":"parent 2"}]'
  calls.json_results = {
    [options] = {
      { id = "1", title = "parent 1" },
      { id = "2", title = "parent 2", subtitle = "sub" },
    },
  }
  calls.pick_results = { { value = "2" } }
  local res = action.run(o.ctx, { title = "Choose mainline", detail = "d", options = options })
  eq(type(res), "table", "pick is a table")
  eq(res.id, "2", "chosen id returned")
  eq(calls.ui_picks[1].title, "Choose mainline", "title passed")
  eq(calls.ui_picks[1].placeholder, "d", "detail passed")
  eq(#calls.ui_picks[1].items, 2, "two items")
  eq(calls.ui_picks[1].items[1].id, "1", "item id")
  eq(calls.ui_picks[1].items[2].title, "parent 2", "item title")
  eq(calls.ui_picks[1].items[2].subtitle, "sub", "item subtitle")

  calls.pick_results = { { cancelled = true } }
  local cancelled = action.run(o.ctx, { title = "t", options = options })
  eq(cancelled.id, nil, "cancel has no id")
  eq(cancelled.why, "cancelled", "why preserved")

  local bad = action.run(o.ctx, { title = "t", options = "not-json" })
  eq(type(bad), "table", "bad options is a table")
  eq(bad.id, nil, "bad options has no id")
  check(tostring(bad.why) ~= nil, "bad options carries why")

  local original_pick = rex.ui.pick
  rex.ui.pick = nil
  local broken = action.run(o.ctx, { title = "t", options = options })
  rex.ui.pick = original_pick
  eq(type(broken), "table", "missing pick still returns a table")
  eq(broken.id, nil, "missing pick is no choice")

  local original = rex.ui.pick
  rex.ui.pick = function() error("pick exploded", 0) end
  local escaped_ok, escaped_err = pcall(action.run, o.ctx, { title = "t", options = options })
  rex.ui.pick = original
  eq(escaped_ok, false, "UI error escapes the action")
  check(tostring(escaped_err):find("pick exploded", 1, true) ~= nil, "error text preserved")
  eq(#calls.exec_calls, 0, "pick never spawns git")
end)

test("explorer_pick: items decode, pick, cancel, error and missing UI paths return tables", function()
  local _, calls, o = load_actions()
  local action = find_action(calls, "explorer_pick")
  check(action ~= nil, "generic pick action registered")
  local items = '[{"id":"rename","title":"Rename…","subtitle":"current"},{"id":"remove","title":"Remove Registration…","destructive":true,"icon":"folder"}]'
  calls.json_results = {
    [items] = {
      { id = "rename", title = "Rename…", subtitle = "current" },
      { id = "remove", title = "Remove Registration…", destructive = true, icon = "folder" },
    },
  }
  calls.pick_results = { { value = "remove" } }
  local res = action.run(o.ctx, { title = "Actions · demo", placeholder = "p", items = items })
  eq(type(res), "table", "pick is a table")
  eq(res.id, "remove", "chosen id returned")
  eq(calls.ui_picks[1].title, "Actions · demo", "title passed")
  eq(calls.ui_picks[1].placeholder, "p", "placeholder passed")
  eq(#calls.ui_picks[1].items, 2, "two items")
  eq(calls.ui_picks[1].items[1].id, "rename", "item id")
  eq(calls.ui_picks[1].items[1].subtitle, "current", "item subtitle")
  eq(calls.ui_picks[1].items[2].title, "Remove Registration…", "item title")
  eq(calls.ui_picks[1].items[2].icon, "folder", "item icon")
  eq(calls.ui_picks[1].items[2].destructive, true, "item destructive")
  eq(#calls.exec_calls, 0, "pick never spawns the CLI")

  -- A Lua table works without JSON decoding too.
  calls.pick_results = { { value = "open" } }
  local direct = action.run(o.ctx, { title = "t", items = { { id = "open", title = "Open" } } })
  eq(direct.id, "open", "table items accepted")
  eq(#calls.exec_calls, 0, "table pick never spawns the CLI")

  calls.pick_results = { { cancelled = true } }
  local cancelled = action.run(o.ctx, { title = "t", items = items })
  eq(cancelled.id, nil, "cancel has no id")
  eq(cancelled.why, "cancelled", "why preserved")

  local bad = action.run(o.ctx, { title = "t", items = "not-json" })
  eq(type(bad), "table", "bad items is a table")
  eq(bad.id, nil, "bad items has no id")
  check(tostring(bad.why) ~= nil, "bad items carries why")

  local empty = action.run(o.ctx, { title = "t", items = "[]" })
  eq(type(empty), "table", "empty items is a table")
  eq(empty.id, nil, "empty items has no id")
  check(tostring(empty.why) ~= nil, "empty items carries why")

  local original_pick = rex.ui.pick
  rex.ui.pick = nil
  local broken = action.run(o.ctx, { title = "t", items = items })
  rex.ui.pick = original_pick
  eq(type(broken), "table", "missing pick still returns a table")
  eq(broken.id, nil, "missing pick is no choice")
  check(tostring(broken.why) ~= nil, "missing pick carries why")

  rex.ui.pick = function() error("pick exploded", 0) end
  local escaped_ok, escaped_err = pcall(action.run, o.ctx, { title = "t", items = items })
  rex.ui.pick = original_pick
  eq(escaped_ok, false, "UI error escapes the action")
  check(tostring(escaped_err):find("pick exploded", 1, true) ~= nil, "error text preserved")
end)

_G.rex = nil
package.loaded["rex-explorer"] = nil
package.loaded["rex-explorer.cli"] = nil
package.loaded["rex-explorer.items"] = nil
package.loaded["rex-explorer.sessions"] = nil
package.loaded["rex-explorer.panel"] = nil

if failures > 0 then
  io.stderr:write(string.format("%d test(s) failed\n", failures))
  os.exit(1)
end
io.stdout:write(string.format("LUA_TESTS_OK %d\n", count))
