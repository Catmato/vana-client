-- Hotbars' group building in the Builder: a search for several names, members picked by clicking, Add All Shown,
-- Move Up and Remove in the group's own list, and a group of system commands. Editing a group: an older one's trusts
-- saved as spells, the chosen member and the last pick staying on their actions, and added members taking the target.

local spells = {
  [1] = { name = "Ayame", kind = 8, mp = 0, cast_time = 1, recast = 1, targets = 1 },
  [2] = { name = "Kupipi", kind = 8, mp = 0, cast_time = 1, recast = 1, targets = 1 },
  [3] = { name = "Zeid", kind = 8, mp = 0, cast_time = 1, recast = 1, targets = 1 },
  [4] = { name = "Cure", kind = 1, mp = 8, cast_time = 1, recast = 1, targets = 0x1f },
  [5] = { name = "Cure II", kind = 1, mp = 24, cast_time = 1, recast = 1, targets = 0x1f },
  [6] = { name = "Dia", kind = 1, mp = 7, cast_time = 1, recast = 1, targets = 0x20 },
}
res = setmetatable({ spell = function(id) return spells[id] end, ability = function() end,
  job = function(id) return ({ [22] = "RUN" })[id] end }, { __index = function() return function() end end })
game = setmetatable({ player = function() return { main_job = 22, sub_job = 0 } end,
  spells = function() return { 1, 2, 3, 4, 5, 6 } end, abilities = function() return {} end,
  find_items = function() return {} end,
  recasts = function() return { spells = {}, abilities = {}, totals = { spells = {}, abilities = {} } } end },
  { __index = function() return function() return {} end end })
chat = { add = function() end }
local on_window = ui.on
ui.on = function(id, f)
  if id == "manager" then H = f end
  on_window(id, f)
end
local data = require("src.data")
data.init({ read = function() return nil end, write = function() end, decode = json.decode, encode = json.encode })
local builder = require("src.builder")
local manager = require("src.manager")
manager.hooks = { changed = function() end, rebind = function() end }
manager.open()

local function press(id, index) H("manager", { kind = "press", id = id, index = index }) end
local function click(index) H("manager", { kind = "select", id = "found", index = index }) end
local function kind(k) H("manager", { kind = "set", id = "btype", index = builder.type_index(k) }) end
local function search(text)
  ui.update("manager", "q", { text = text })
  H("manager", { kind = "edit", id = "q", text = text })
end
local function names(entry)
  local out = {}
  for k, m in ipairs(entry.group) do out[k] = m.name end
  return table.concat(out, ",")
end

-- Commas separate search terms: any one matching is enough.
local found = {}
for k, e in ipairs(builder.find("trust", " kupipi , zeid,")) do found[k] = e.name end
assert(table.concat(found, ",") == "Kupipi,Zeid", table.concat(found, ","))

-- Pick for a Group starts empty; a click adds a result, another takes it out.
press("lbtn", 1)
kind("trust")
search("kupipi, zeid")
press("grp", 2)
click(2)
click(1)
click(1)
click(1)
-- Show Members, then the second member up one place.
press("grp", 3)
click(2)
press("ord", 1)
-- Show All, Add All Shown (Ayame is new), back to the members and Remove it.
press("grp", 3)
press("grp", 2)
press("grp", 3)
click(3)
press("ord", 3)
press("bbar", 2)
local it = data.library("RUN")[1]
assert(it and names(it.entry) == "Kupipi,Zeid", it and names(it.entry) or "not saved")
assert(it.entry.name == "Kupipi", it.entry.name)

-- Commands group too: the one picked starts it, under its title, and each keeps its own target.
press("lbtn", 1)
kind("cmd")
click(2)
press("grp", 2)
click(1)
press("bbar", 2)
local cmds = data.library("RUN")[2]
assert(cmds and names(cmds.entry) == "Disengage,Attack", cmds and names(cmds.entry) or "not saved")
local first, second = cmds.entry.group[1].action, cmds.entry.group[2].action
assert(first.name == "/attackoff" and first.target == "", first.name .. " " .. first.target)
assert(second.name == "/attack" and second.target == "t", second.name .. " " .. second.target)

-- An older group's trusts, saved as spells, are marked and taken out like any other.
local function trust(name) return { name = name, action = { kind = "ma", name = name, target = "me" } } end
local old = data.save_entry("RUN", nil, { name = "Old", group = { trust("Kupipi"), trust("Zeid"), trust("Ayame") } })
manager.edit_entry(old)
-- Zeid chosen, then Kupipi (above it) taken out from the results: Zeid stays chosen and moves down.
click(2)
press("grp", 3)
click(2)
press("grp", 3)
press("ord", 2)
press("bbar", 2)
local saved = data.get_entry("RUN", old)
assert(names(saved) == "Ayame,Zeid", names(saved))
assert(saved.group[1].action.kind == "trust", saved.group[1].action.kind)

-- The last pick follows its member when the group is reordered.
data.set_last_member(data.macro_of("RUN", old), 2)
manager.edit_entry(old)
click(2)
press("ord", 1)
press("bbar", 2)
assert(names(data.get_entry("RUN", old)) == "Zeid,Ayame")
assert(data.current_member(data.macro_of("RUN", old)).name == "Zeid")

-- Members added by a click or Add All Shown take the group's target.
local function targets(entry)
  local out = {}
  for k, m in ipairs(entry.group) do out[k] = m.name .. " " .. m.action.target end
  return table.concat(out, ",")
end
local function target_at(value)
  for i, c in ipairs(builder.TARGETS) do
    if c[1] == value then H("manager", { kind = "set", id = "target", index = i }) end
  end
end
press("lbtn", 1)
search("")
press("grp", 2)
search("cure")
click(1)
target_at("p1")
search("dia")
click(1)
search("cure ii")
press("grp", 2)
press("bbar", 2)
local lib = data.library("RUN")
local last = lib[#lib].entry
assert(targets(last) == "Cure p1,Dia p1,Cure II p1", targets(last))
