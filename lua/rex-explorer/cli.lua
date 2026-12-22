-- Runs the rex-explorer CLI and reads its JSON output.
--
-- The CLI runs through a login shell, as the Rex server may have been started
-- without the user's PATH (the pattern rex-workspaces uses in picker.lua):
--   {"sh", "-c", [[exec "${SHELL:-sh}" -lc "$1"]], "rex-explorer", ...}
-- and its output is decoded with rex.json.decode (the JSON contract:
-- docs/cli-json.md). Every failure comes back as an error table,
-- { kind = "spawn"|"exit"|"decode", detail = ... }, that the caller renders;
-- nothing in this module ever raises (plan Task 1.1, Review Focus 1).

local M = {}

-- Overrides the CLI binary, mirroring the Rust side's REX_EXPLORER_REX_BIN
-- and REX_EXPLORER_GIT_BIN (crates/core/src/git.rs).
M.BIN_ENV = "REX_EXPLORER_BIN"
M.DEFAULT_BIN = "rex-explorer"

-- How long the CLI may take, the same bound rex-workspaces gives its calls.
M.TIMEOUT = 20

-- How the environment is read, replaced by the tests.
M.getenv = function(name) return os.getenv(name) end

-- The CLI's name: the environment's override, else opts.command, else the
-- default. Never empty.
local function bin_of(opts)
  local override = M.getenv(M.BIN_ENV)
  if override and override ~= "" then return override end
  local chosen = (opts and opts.command) or M.DEFAULT_BIN
  if chosen == nil or chosen == "" then return M.DEFAULT_BIN end
  return chosen
end

--- The CLI's name for opts, for callers that build their own argv (the status
--- pane's command) instead of running it here.
function M.bin(opts)
  return bin_of(opts)
end

-- Quotes a word for the login shell, so a path with spaces or quotes stays
-- one argument.
local function shell_quote(word)
  return "'" .. tostring(word):gsub("'", "'\\''") .. "'"
end

-- The command line that runs bin with args through a login shell.
--
-- The shell runs one string ("$1"), so the words are quoted into it: handing
-- the args as separate argv entries would leave them as the shell's own
-- positional parameters, and the CLI would run with none of them.
function M.argv(bin, args)
  local words = { shell_quote(bin) }
  for i = 1, #(args or {}) do words[#words + 1] = shell_quote(args[i]) end
  -- sh -c 'script' NAME arg1...: the slot after the script is $0, the args
  -- start at $1. The binary's name fills $0 as a placeholder (the pattern
  -- rex-workspaces picker.lua:18 uses); without it the command lands in $0
  -- and the login shell runs nothing.
  return {
    "sh", "-c", [[exec "${SHELL:-sh}" -lc "$1"]],
    "rex-explorer", table.concat(words, " "),
  }
end

-- Calls an exec API, catching anything it throws.
local function call_exec(fn, argv)
  local ok, r, err = pcall(fn, argv, { timeout = M.TIMEOUT })
  if not ok then return nil, tostring(r) end
  if r == nil then return nil, err or "the command did not run" end
  return r
end

-- rex.exec.session, when this Rex has it: a field on the exec function
-- itself, so asking for it is caught -- a plain function has none to read.
local function exec_session()
  if type(rex) ~= "table" or rex.exec == nil then return nil end
  local ok, f = pcall(function() return rex.exec.session end)
  if ok and type(f) == "function" then return f end
end

-- Whether a rex.exec.session failure is a no-context case (config load,
-- config check, a script with no session/API access) that should retry
-- through plain rex.exec. Both thrown and returned errors are checked; any
-- other failure (for example an unreachable remote session) must not fall
-- back to running locally.
local function session_failed_for_no_context(r, run_err)
  local text = run_err
  if text == nil and type(r) == "table" and not r.ok then
    text = r.output or r.stderr or r.stdout
  end
  if text == nil then return false end
  local lower = tostring(text):lower()
  return lower:find("no session to run the command in", 1, true) ~= nil
    or lower:find("cannot make api calls", 1, true) ~= nil
end

-- Runs argv through plain rex.exec (machine-local, always usable at config
-- load). Returns the same triple as run_once.
local function run_plain(argv)
  if type(rex) ~= "table" or rex.exec == nil then
    return nil, "rex.exec is missing; this Rex can't run commands", nil
  end
  local r, run_err = call_exec(rex.exec, argv)
  if r == nil then return nil, run_err, nil end
  local out = r.ok and r.stdout or r.stderr
  out = type(out) == "string" and out:gsub("%s+$", "") or ""
  if not r.ok then
    return nil, out, (r.code or 1)
  end
  return out
end

-- Runs argv on the machine the session is on. opts.context = "load" skips
-- rex.exec.session: at config load there is no session to run in on newer
-- Rex, and asking it prints a warning. Inside an action the session path is
-- preferred; only no-context failures fall back once to plain rex.exec.
local function run_once(argv, opts)
  local load = type(opts) == "table" and opts.context == "load"
  local session_fn = (not load) and exec_session() or nil
  if session_fn ~= nil then
    local r, run_err = call_exec(session_fn, argv)
    if r ~= nil and r.ok then
      local out = type(r.output) == "string" and r.output:gsub("\r", "") or ""
      out = out:gsub("%s+$", "")
      return out
    end
    if session_failed_for_no_context(r, run_err) then
      if type(rex) == "table" and rex.exec ~= nil then
        return run_plain(argv)
      end
      return nil, "no session is available and rex.exec is missing; this Rex can't run commands", nil
    end
    if r == nil then return nil, run_err, nil end
    local out = type(r.output) == "string" and r.output:gsub("\r", "") or ""
    out = out:gsub("%s+$", "")
    return nil, out, (r.code or 1)
  end
  return run_plain(argv)
end

-- Keeps an error detail to one line.
local function clip(text, limit)
  text = tostring(text or "")
  limit = limit or 200
  if #text > limit then return text:sub(1, limit) .. "..." end
  return text
end

--- Runs the CLI with args (a list of strings) and decodes its JSON output.
--- opts.command overrides the binary's name; the REX_EXPLORER_BIN
--- environment overrides both. Returns the decoded value, or nil and an
--- error table { kind, detail }. Never raises.
function M.run(args, opts)
  local bin = bin_of(opts)
  local out, err, code = run_once(M.argv(bin, args or {}), opts)
  if out == nil then
    if code ~= nil then
      local why = (err ~= nil and err ~= "") and err or "no output"
      return nil, { kind = "exit", detail = "exit " .. tostring(code) .. ": " .. clip(why) }
    end
    return nil, { kind = "spawn", detail = tostring(err or "the command did not run") }
  end
  if type(rex) ~= "table" or type(rex.json) ~= "table"
    or type(rex.json.decode) ~= "function" then
    return nil, { kind = "decode", detail = "rex.json.decode is missing; can't read the CLI's output" }
  end
  local ok_json, decoded = pcall(rex.json.decode, out)
  if not ok_json or decoded == nil then
    -- The wording rex-workspaces worktree.lua gives the same failure.
    return nil, { kind = "decode", detail = "unexpected output from " .. bin .. ": " .. clip(out) }
  end
  return decoded
end

--- An error table from M.run as one readable line.
function M.render(e)
  if type(e) ~= "table" then return tostring(e or "unknown error") end
  local detail = tostring(e.detail or "unknown error")
  if e.kind == "spawn" then return "can't run the rex-explorer CLI: " .. detail end
  if e.kind == "exit" then return "the rex-explorer CLI failed: " .. detail end
  if e.kind == "decode" then return detail end
  return detail
end

--- Shows a message on Rex's own input confirm line. Returns whether it could
--- be shown. Never raises -- the caller's decision is already made by the
--- time a confirmation is shown, so a missing or broken Rex UI is only a
--- lost line, never a failed action.
function M.confirm(message)
  if type(rex) ~= "table" or type(rex.ui) ~= "table"
    or type(rex.ui.input) ~= "function" then
    return false
  end
  local ok = pcall(rex.ui.input, {
    title = "rex-explorer",
    placeholder = "",
    value = "",
    confirm = tostring(message),
  })
  return ok
end

--- Shows an error to the user on Rex's own input confirm line and returns
--- what a failed action returns: { ok = false, error }. rex-workspaces ends
--- its actions with host.fail, an error() without a position; the V3 rule
--- here is cleaner (plan Review Focus 1): the message is surfaced, the
--- action returns -- it never raises, not even when the Rex UI is missing or
--- itself throws. Accepts a string or an M.run error table.
function M.fail(e)
  local message = (type(e) == "table" and M.render(e)) or tostring(e or "unknown error")
  M.confirm(message)
  return { ok = false, error = message }
end

return M
