-- The pickers' items: what the CLI's `list --format json` and
-- `repo list --format json` rows become in rex.ui.pick (spec V3 §4.2). The
-- rows already carry their facts; this only shapes them — joined, never
-- computed (Lua holds no business state).

local M = {}

-- The parts that are there, joined; nil when none is. They are arguments and
-- not a list, as a nil would end a list early. (rex-workspaces picker.lua.)
function M.join(separator, ...)
  local kept = {}
  for i = 1, select("#", ...) do
    local p = select(i, ...)
    if p and p ~= "" then kept[#kept + 1] = p end
  end
  return #kept > 0 and table.concat(kept, separator) or nil
end

-- The seconds of an RFC 3339 timestamp, or nil when it carries none. The
-- contract's timestamps are UTC (docs/cli-json.md), so no zone is read.
local function opened_time(last_opened)
  if type(last_opened) ~= "string" then return nil end
  local y, mo, d, h, mi, s = last_opened:match(
    "^(%d%d%d%d)%-(%d%d)%-(%d%d)[Tt](%d%d):(%d%d):(%d%d)")
  if not y then return nil end
  return os.time({
    year = y, month = mo, day = d, hour = h, min = mi, sec = s, isdst = false })
end
M.opened_time = opened_time

-- One line of an age, as the facts say it: "3 days ago". last_opened is an
-- RFC 3339 timestamp the CLI printed, or nil when never opened.
local function ago(last_opened, now)
  if not last_opened then return nil end
  local then_ = opened_time(last_opened)
  if not then_ then return "opened before" end
  local seconds = math.floor(now - then_)
  if seconds < 0 then seconds = 0 end
  if seconds < 60 then return "opened just now" end
  local minutes, hours, days = math.floor(seconds / 60),
    math.floor(seconds / 3600), math.floor(seconds / 86400)
  if minutes < 60 then return "opened " .. minutes .. (minutes == 1 and " minute" or " minutes") .. " ago" end
  if hours < 24 then return "opened " .. hours .. (hours == 1 and " hour" or " hours") .. " ago" end
  if days < 30 then return "opened " .. days .. (days == 1 and " day" or " days") .. " ago" end
  return "opened over a month ago"
end
M.ago = ago

-- What the icon says: a terminal when the project is open, a folder when
-- not (spec §4.2). This reads the stored snapshot; the open path cross-checks
-- the live sessions itself, so the icon is display only.
local function icon_of(row)
  return (row.open ~= nil and row.open ~= false) and "terminal" or "folder"
end

-- A facts field that is a list of strings, joined; nil when absent or not a
-- list. `list --facts` (V3.2) is the producer; until then rows carry none.
local function fact_parts(facts, key)
  local parts = facts and facts[key]
  if type(parts) ~= "table" then return nil end
  return M.join(" · ", unpack(parts))
end

-- What the subtitle says below the name: the git facts first, then the
-- session it is open in (spec §4.2). With no facts (no `--facts` yet) it is
-- the session line or nothing -- Lua only joins what is there.
local function subtitle_of(row)
  local open = (row.open ~= nil and row.open ~= false) and row.open or nil
  local session = open and open.session_label and "in " .. open.session_label
  return M.join(" · ", fact_parts(row.facts, "subtitle_parts"), session)
end

-- What the detail line at the end of the row says: the path, how many
-- repositories it has, when it was last opened, then the facts' own detail
-- parts.
local function detail_of(row, facts)
  local path = row.root_path or ""
  local repos = (type(row.repositories) == "table" and row.repositories)
    or (facts and facts.repositories)
  local count = repos and #repos
  if count ~= nil then
    count = count .. (count == 1 and " repo" or " repos")
  end
  return M.join(" · ", path ~= "" and path, count,
    ago(row.last_opened_at, os.time()), fact_parts(facts, "detail_parts"))
end

--- The picker item for a decoded `list --format json` row (the fields per
--- docs/cli-json.md §"Listing row"). Only what the contract guarantees is
--- read: a null `open` is closed, and a missing facts field means none.
function M.make_project_item(row)
  row = row or {}
  local facts = (type(row.facts) == "table") and row.facts or nil
  return {
    id = row.id,
    title = row.name,
    subtitle = subtitle_of(row),
    icon = icon_of(row),
    detail = detail_of(row, facts),
  }
end

--- The picker items for every row.
function M.project_items(rows)
  local items = {}
  for i, row in ipairs(rows or {}) do
    items[i] = M.make_project_item(row)
  end
  return items
end

--- The picker items for every row in the order the picker offers them:
--- favorites first, then the most recently opened (spec §4.1); a tie keeps
--- the order the CLI printed. The rows are not mutated.
function M.ordered_project_items(rows)
  local entries = {}
  for i, row in ipairs(rows or {}) do
    entries[i] = { row = row, order = i }
  end
  table.sort(entries, function(a, b)
    local af, bf = a.row.favorite == true, b.row.favorite == true
    if af ~= bf then return af end
    local ao = opened_time(a.row.last_opened_at) or 0
    local bo = opened_time(b.row.last_opened_at) or 0
    if ao ~= bo then return ao > bo end
    return a.order < b.order
  end)
  local items = {}
  for i, entry in ipairs(entries) do
    items[i] = M.make_project_item(entry.row)
  end
  return items
end

--- The last part of a path: what a repository is called. nil for an empty
--- or missing path.
function M.basename(path)
  if type(path) ~= "string" then return nil end
  return path:gsub("/+$", ""):match("([^/]+)$")
end

--- The picker item for a decoded `repo list --format json` row (docs/cli-json.md
--- §"Repository record"): the repository's directory name, its default branch
--- when there is one, and its path.
function M.make_repo_item(row)
  row = row or {}
  return {
    id = row.id,
    title = M.basename(row.root_path) or row.id,
    subtitle = row.default_branch,
    icon = "branch",
    detail = M.join(" · ", row.root_path),
  }
end

--- The picker items for every repository row.
function M.repo_items(rows)
  local items = {}
  for i, row in ipairs(rows or {}) do
    items[i] = M.make_repo_item(row)
  end
  return items
end

return M
