-- The `jot` table that every configuration file sees. It is made once and stays, so a file may keep `local map = jot.map`.
-- host(what, a, b) does the work in the editor and returns an error text, or nil (config.rs, Jot::host). What was asked
-- for comes back the same way, with a \0 in front.
-- The second half is for code that runs later: plugins, and the functions that a file gives to jot.map and jot.command.
-- Every such call is a coroutine, so it can wait for a program or an answer while Jot goes on (plugins.rs).
local host, takes_value, json = ...
local load, os_all = load, os
local create, resume, status, yield, running, yieldable = coroutine.create, coroutine.resume, coroutine.status, coroutine.yield, coroutine.running, coroutine.isyieldable
local coroutine_close = coroutine.close
local pack, unpack, tostring = table.pack, table.unpack, tostring
os = nil

-- the level points the error at the line of the configuration file: call <- the function below <- the file
local function call(what, a, b)
	local err = host(what, a, b)
	if err then error(err, 3) end
end

-- the same for what gives an answer. `return (ask(...))` keeps its brackets: without them the level would be wrong
local function ask(what, a, b, level)
	local r = host(what, a or "", b)
	if not r or r:byte() ~= 0 then error(r, level or 3) end
	return r:sub(2)
end

jot = {}

jot.opt = setmetatable({}, {
	-- what it is now: true or false, a number, a text, or for syntax a table. Setting it to that changes nothing.
	__index = function(_, k)
		local kind, v = ask("option", tostring(k)):match("^(.)(.*)$")
		if kind == "b" then return v == "true" end
		if kind == "n" then return math.tointeger(tonumber(v)) or tonumber(v) end
		if kind == "s" then return v end
		if kind == "t" then
			local list = {}
			for word in v:gmatch("%S+") do list[#list + 1] = word end
			return list
		end
	end,
	__newindex = function(_, k, v)
		k = tostring(k)
		if v == true then
			call("set", k)
		elseif v == false then
			call("set", "no" .. k)
		elseif not takes_value[k] then
			error(k .. " is not an option that takes a value (true and false turn an option on and off)", 2)
		elseif type(v) == "table" then
			call("set", k .. " " .. table.concat(v, " "))
		elseif type(v) == "string" or type(v) == "number" then
			call("set", k .. " " .. v)
		else
			error(k .. " cannot be a " .. type(v), 2)
		end
	end,
})

jot.color = setmetatable({}, {
	__index = function(_, k) return (ask("color of", tostring(k))) end,       -- as "#282a36"
	__newindex = function(_, k, v)
		if type(v) ~= "string" then error(tostring(k) .. ' needs a color like "#282a36"', 2) end
		call("color", tostring(k), v)
	end,
})

local owner = ""         -- the plugin whose code runs now; "" is a configuration file
local task               -- the call that runs now: { co, owner, waits, chain, complete, where }
                         -- chain: the functions of jot.on that led to it, ",3,8,". What it does is not reported to them,
                         -- or a function that saves would run at its own save, for ever.
local function chain() return task and task.chain end

local handlers = {}      -- the functions of jot.on: number -> { fn, owner }
local keys = {}          -- the functions of jot.map: number -> { fn, owner }
local commands = {}      -- the functions of jot.command: name -> { fn, owner, complete, where }
local watches = {}       -- the functions of jot.watch: number -> { fn, owner, path }
local waiting = {}       -- the calls that wait: number -> task
local options = {}       -- plugin -> what jot.plugin said about it
local modules = {}       -- "plugin/file" -> { what the file returned }
local last = 0           -- the last number given to a function or a wait

local function can_wait()
	return task and running() == task.co and yieldable()
end

-- Asks the host for something that takes time, and pauses the call that runs now until Jot has it (dispatch.done).
local function wait(name, what, a, b)
	if not task or running() ~= task.co then
		error(name .. " has to wait, so it only works in a command or a shortcut, not while a file is loaded or in a coroutine of your own", 3)
	elseif not yieldable() then
		error(name .. " cannot wait here (inside table.sort or string.gsub, for example)", 3)
	end
	last = last + 1
	local n, t = last, task
	local err = host(what, n .. "\0" .. a, b)
	if err then error(err, 3) end
	t.waits, waiting[n] = n, t
	return yield()
end

local function copy(t)
	local new = {}
	for k, v in pairs(t) do new[k] = v end
	return new
end

function jot.map(key, text)
	if type(key) ~= "string" or type(text) ~= "string" and type(text) ~= "function" then
		error('usage: jot.map("ctrl+q", ":q<CR>"), or a function in place of the text', 2)
	end
	if type(text) == "function" then
		last = last + 1
		local n = last
		call("map", key, "<function " .. n .. ">")       -- Jot::apply_key knows this text
		keys[n] = { fn = text, owner = owner }
	else
		call("map", key, text)
	end
end

function jot.unmap(key)
	if type(key) ~= "string" then error('usage: jot.unmap("ctrl+q")', 2) end
	call("unmap", key)
end

-- The shortcuts, or only the one of `key` (nil when it has none). Each is a table: key = "ctrl+s", written as jot.map takes
-- it, and text = ":w<CR>", or fn, the function that it runs (nvim_get_keymap and maparg in Neovim).
function jot.keymap(key)
	if key ~= nil and type(key) ~= "string" then error('usage: jot.keymap(), or jot.keymap("ctrl+q")', 2) end
	local list = {}
	for k, text in ask("keymap", key, key and "one"):gmatch("([^\0]*)\0([^\0]*)\0") do
		local f = keys[math.tointeger(text:match("^<function (%d+)>$"))]
		list[#list + 1] = { key = k, text = not f and text or nil, fn = f and f.fn }
	end
	if key then return list[1] end
	return list
end

local function is_path(path) return type(path) == "string" and path:find("%S") end

function jot.source(file)
	if type(file) ~= "string" then error('usage: jot.source("colors.lua")', 2) end
	call("source", file)
end

-- anything else that can be typed after a ":"
function jot.cmd(command)
	if type(command) ~= "string" then error('usage: jot.cmd("cd ~/projects")', 2) end
	call("cmd", command, chain())
	-- a command of a plugin that makes Jot wait has not come to its end yet
	if can_wait() and ask("frozen") ~= "" then wait("jot.cmd", "after thaw", "") end
end

function jot.theme(file)
	if type(file) ~= "string" then error('usage: jot.theme("dracula.lua")', 2) end
	call("theme", file)
end

-- `folder` is for a plugin that is not in the plugins folder
function jot.plugin(name, opts, folder)
	if type(name) ~= "string" or opts ~= nil and type(opts) ~= "table" or folder ~= nil and not is_path(folder) then
		error('usage: jot.plugin("git"), and { program = "git" } and the path of its folder after it if needed', 2)
	end
	options[name] = opts or {}
	call("plugin", name .. "\0" .. (folder or ""), owner)
end

-- a table with names in it, or an empty one, and not a list
local function named(v) return type(v) == "table" and v[1] == nil end

-- A new table: the defaults, with opts over them. Tables with names are merged too, a list is replaced as a whole
-- (vim.tbl_deep_extend("force", defaults, opts) in Neovim).
function jot.merge(defaults, opts)
	if type(defaults) ~= "table" or type(opts) ~= "table" then error('usage: jot.merge({ program = "git" }, opts)', 2) end
	local all = copy(defaults)
	for k, v in pairs(opts) do
		all[k] = named(v) and named(all[k]) and jot.merge(all[k], v) or v
	end
	return all
end

-- a value as JSON text, and back (vim.json in Neovim). config/json.rs does the work.
jot.json = { null = json.null, empty_dict = json.empty_dict }

function jot.json.encode(value)
	if value == nil then error('usage: jot.json.encode({ name = "Ann" })', 2) end
	local text, err = json.encode(value)
	if err then error("jot.json.encode: " .. err, 2) end
	return text
end

function jot.json.decode(text)
	if type(text) ~= "string" then error("usage: jot.json.decode('{ \"name\": \"Ann\" }')", 2) end
	local value, err = json.decode(text)
	if err then error("jot.json.decode: " .. err, 2) end
	return value
end

-- What Tab fills in, from { complete = ... }: "dir" (folders), "file" (folders and files), a table of texts, or a function
-- that gives one. The names are those of vim.ui.input and nvim_create_user_command. With popup = true they are in the list
-- that completes code, and not in the status bar.
local function completion(usage, opts)
	if opts == nil then return end
	local c = type(opts) == "table" and opts.complete
	if type(opts) ~= "table" or c and c ~= "dir" and c ~= "file" and type(c) ~= "table" and type(c) ~= "function" then
		error("usage: " .. usage .. ', where complete is "dir", "file", a table of texts or a function that gives one', 3)
	end
	return c, opts.popup and "popup " or ""
end

function jot.command(name, fn, opts)
	local usage = 'jot.command("hello", function(arg) ... end), and { complete = { "one", "two" } } after it if needed'
	if type(name) ~= "string" or type(fn) ~= "function" then error("usage: " .. usage, 2) end
	local complete, where = completion(usage, opts)
	call("command", name, owner)
	commands[name] = { fn = fn, owner = owner, complete = complete, where = where }
end

-- event: "open", "presave" (its text can still be changed), "save", "enter", "leave", "close", "dirchanged", "resize", or "quit":
-- Jot is about to close. fn gets the buffer, at "dirchanged" the new working folder, at "resize" what jot.size() gives.
function jot.on(event, fn)
	if type(event) ~= "string" or type(fn) ~= "function" then error('usage: jot.on("save", function(buf) ... end)', 2) end
	last = last + 1
	call("on", last .. "\0" .. event, owner)
	handlers[last] = { fn = fn, owner = owner, event = event }
end

function jot.print(...)
	local parts = pack(...)
	for i = 1, parts.n do parts[i] = tostring(parts[i]) end
	call("print", table.concat(parts, " "))
end

function jot.show(title, text)
	if type(title) ~= "string" or type(text) ~= "string" then error('usage: jot.show("title", "text")', 2) end
	call("show", title, text)
end

-- A buffer. Lines and columns start at 1, and a column counts bytes, like the functions of string. A place is in front of
-- the character at that column.
local Buf = {}
Buf.__index = Buf
Buf.__name = "buffer"

local function buffer(id, path)
	return setmetatable({ id = id, path = path ~= "" and path or nil }, Buf)
end

-- "7\0" .. "3 1", from the buffer and its numbers
local function place(usage, buf, ...)
	local n = pack(...)
	local ok = getmetatable(buf) == Buf
	for i = 1, n.n do
		n[i] = math.tointeger(n[i])
		ok = ok and n[i] and n[i] >= 1
	end
	if not ok then error("usage: " .. usage .. ", lines and columns are whole numbers from 1", 3) end
	return buf.id .. "\0" .. table.concat(n, " ")
end

local function numbers(text)
	local n = {}
	for d in text:gmatch("%d+") do n[#n + 1] = math.tointeger(d) end
	return unpack(n)
end

function Buf:count()
	return (numbers(ask("buf count", place("buf:count()", self))))
end

function Buf:changed()                    -- is there something in it that is not saved?
	return ask("buf changed", place("buf:changed()", self)) ~= ""
end

function Buf:name()                       -- as :ls and the tabs show it, also for a buffer without a file
	return (ask("buf name", place("buf:name()", self)))
end

function Buf:switch()                     -- show it, like :b
	ask("buf switch", place("buf:switch()", self), chain())
end

function Buf:lines(from, to)
	from = from or 1
	local at = place("buf:lines(from, to)", self, from, to or from)
	local count = numbers(ask("buf count", at))
	to = math.min(to or count, count)
	local list = {}
	if from <= to then
		for l in (ask("buf lines", self.id .. "\0" .. from .. " " .. to) .. "\n"):gmatch("(.-)\n") do list[#list + 1] = l end
	end
	return list
end

function Buf:line(n)                  -- nil after the last line
	local at = place("buf:line(n)", self, n)
	if n <= numbers(ask("buf count", at)) then return (ask("buf lines", at .. " " .. n)) end
end

function Buf:text(l1, c1, l2, c2)     -- all of it, or a part
	if l1 == nil and getmetatable(self) == Buf then return (ask("buf text", self.id .. "\0")) end
	return (ask("buf text", place("buf:text(line, col, line, col)", self, l1, c1, l2, c2)))
end

function Buf:caret()                  -- line, col
	return numbers(ask("buf caret", place("buf:caret()", self)))
end

function Buf:selection()              -- line, col, line, col, or nothing
	return numbers(ask("buf selection", place("buf:selection()", self)))
end

function Buf:go(line, col)
	ask("buf go", place("buf:go(line, col)", self, line, col or 1))
end

-- Each of these three is one step for Ctrl+Z.
function Buf:insert(text)             -- at the caret, or in place of the selection
	if type(text) ~= "string" then error('usage: buf:insert("text")', 2) end
	ask("buf insert", place('buf:insert("text")', self), text)
end

function Buf:replace(l1, c1, l2, c2, text)
	local usage = 'buf:replace(line, col, line, col, "text")'
	if type(text) ~= "string" then error("usage: " .. usage, 2) end
	ask("buf replace", place(usage, self, l1, c1, l2, c2), text)
end

function Buf:set_lines(from, to, lines)       -- to = from - 1 puts them in front of line `from`
	local usage = "buf:set_lines(from, to, { ... })"
	if type(lines) ~= "table" or type(to) ~= "number" then error("usage: " .. usage, 2) end
	local at = place(usage, self, from, to + 1)
	for i = 1, #lines do
		if type(lines[i]) ~= "string" and type(lines[i]) ~= "number" then error("usage: " .. usage .. ", with only texts in the table", 2) end
	end
	ask("buf set_lines", at .. " " .. #lines, table.concat(lines, "\n"))
end

function jot.buf()
	return buffer(ask("buf"):match("(%d+) (.*)"))
end

-- all of them, in the order of :ls
function jot.bufs()
	local list = {}
	for id, path in ask("bufs"):gmatch("(%d+)\0([^\0]*)\0") do list[#list + 1] = buffer(id, path) end
	return list
end

-- like :e, and gives the buffer
function jot.open(path, line, col)
	local ok = type(path) == "string" and path:find("%S")
	for _, n in pairs({ line, col }) do ok = ok and math.tointeger(n) and n >= 1 end
	if not ok then error('usage: jot.open("file.txt"), and a line and a column after it if needed', 2) end
	call("open", path, chain())
	local buf = jot.buf()
	if line then buf:go(line, col) end
	return buf
end

-- the text of a file, or nil and why not
function jot.read(path)
	if type(path) ~= "string" then error('usage: jot.read("file.txt")', 2) end
	local r = host("read", path)
	if r:byte() ~= 0 then return nil, r end
	return r:sub(2)
end

-- true for a file of any kind and size, false for a folder or when there is nothing (vim.uv.fs_stat in Neovim)
function jot.file_exists(path)
	if type(path) ~= "string" then error('usage: jot.file_exists("file.txt")', 2) end
	return ask("file exists", path) ~= ""
end

function jot.write(path, text)
	if type(path) ~= "string" or type(text) ~= "string" then error('usage: jot.write("file.txt", "text")', 2) end
	call("write", path, text)
end

-- a new empty file, or a folder when there is a "/" at the end. The folders above it are made too. Fails if it is there already.
function jot.create(path)
	if not is_path(path) then error('usage: jot.create("file.txt"), or jot.create("folder/")', 2) end
	call("create", path)
end

-- a file or a folder; an open buffer goes along. Fails if there is something with the new name.
function jot.rename(from, to)
	if not is_path(from) or not is_path(to) then error('usage: jot.rename("old.txt", "new.txt")', 2) end
	call("rename", from, to)
end

-- a file, or a folder with everything in it. Does not ask, and cannot be undone.
function jot.delete(path)
	if not is_path(path) then error('usage: jot.delete("file.txt")', 2) end
	call("delete", path)
end

-- the names in a folder, those of folders with a "/" at the end, or nil and why not
function jot.list(path)
	if path ~= nil and type(path) ~= "string" then error('usage: jot.list("folder")', 2) end
	local r, list = host("list", path or "."), {}
	if r:byte() ~= 0 then return nil, r end
	for name in r:sub(2):gmatch("[^\0]+") do list[#list + 1] = name end
	return list
end

-- Calls fn(path) after something in this folder was added, removed or renamed, or after this file has changed (plugins/watch.rs).
local Watch = {}
Watch.__index = Watch

function jot.watch(path, fn)
	if type(path) ~= "string" or type(fn) ~= "function" then error('usage: jot.watch("folder", function(path) ... end)', 2) end
	last = last + 1
	call("watch", last .. "\0" .. path)
	watches[last] = { fn = fn, owner = owner, path = path }
	return setmetatable({ n = last }, Watch)
end

function Watch:stop()                    -- also when it has stopped already
	if getmetatable(self) ~= Watch then error("usage: watch:stop()", 2) end
	watches[self.n] = nil
	call("unwatch", tostring(self.n))
end

-- the working folder, as "dirchanged" gives it (vim.fn.getcwd in Neovim)
function jot.cwd() return (ask("cwd")) end

-- The folder where this plugin can keep files, which is made if needed (stdpath("data") in Neovim, but each plugin has its
-- own). In a configuration file it is the folder that those of the plugins are in.
function jot.data() return (ask("data", owner)) end

-- how many columns and rows fit in Jot, above the status bar
function jot.size()
	local cols, rows = numbers(ask("size"))
	return { cols = cols, rows = rows }
end

-- the number of the call that runs now, for what is gone when it ends
local function call_id(name, level)
	if not task then error(name .. " only works in a command, a shortcut or jot.on, not while a file is loaded", level or 3) end
	if not task.id then
		last = last + 1
		task.id = last
	end
	return task.id
end

-- A window (plugins/windows.rs). It is closed when the call that opened it ends, or with keep = true by w:close().
local Win = { __name = "window" }
local windows = setmetatable({}, { __mode = "v" })       -- number -> window, for jot.wait

-- "- 5 40 -": whole numbers, "-" for what is not there
local function places(usage, level, ...)
	local n = pack(...)
	for i = 1, n.n do
		local v = n[i]
		if v ~= nil then
			v = type(v) == "number" and math.tointeger(math.floor(v))
			if not v then error("usage: " .. usage, level + 1) end
		end
		n[i] = v and tostring(v) or "-"
	end
	return table.concat(n, " ")
end

local function win(usage, w)
	if getmetatable(w) ~= Win then error("usage: " .. usage, 3) end
	return w.id .. "\0"
end

-- margin and padding: 1 is all four sides, { 1, 2 } is top and bottom, left and right, { top = 1 } is that side
local function sides(usage, v)
	if v == nil then return end
	if type(v) == "number" then v = { v } end
	if type(v) ~= "table" then error("usage: " .. usage, 4) end
	local top, right = v.top or v[1] or 0, v.right or v[2] or v[1] or 0
	return top, right, v.bottom or v[3] or v[1] or 0, v.left or v[4] or v[2] or v[1] or 0
end

local function box(usage, o, last)
	local mt, mr, mb, ml = sides(usage, o.margin)
	local pt, pr, pb, pl = sides(usage, o.padding)
	local all = {}
	for i, k in ipairs({ "x", "y", "cols", "rows" }) do
		local v = o[k]                        -- "50%" goes as it is
		all[i] = type(v) == "string" and v:match("^%d+%.?%d*%%$") or places(usage, 3, v)
	end
	all[5] = places(usage, 3, mt, mr, mb, ml, pt, pr, pb, pl, last)
	return table.concat(all, " ")
end

-- a table of lines, or a text
local function text_of(usage, lines)
	if type(lines) == "string" then return lines end
	if type(lines) ~= "table" then error("usage: " .. usage, 3) end
	for i = 1, #lines do
		if type(lines[i]) ~= "string" and type(lines[i]) ~= "number" then error("usage: " .. usage .. ", with only texts in the table", 3) end
	end
	return table.concat(lines, "\n")
end

local methods = {}

function Win.__index(w, k)
	if k == "cols" or k == "rows" then
		local cols, rows = numbers(ask("win size", w.id .. "\0"))
		return k == "cols" and cols or k == "rows" and rows
	end
	return methods[k]
end

-- border, title_pos, title_size, footer, footer_pos, footer_size and colors; `new`: a window that is wrong is not opened
local function look(usage, w, opts, new)
	local colors = opts.colors or {}
	if type(colors) ~= "table" then error("usage: " .. usage, 3) end
	local all = { border = opts.border, title_pos = opts.title_pos, title_size = opts.title_size, footer = opts.footer, footer_pos = opts.footer_pos, footer_size = opts.footer_size, side = opts.side, movable = opts.movable, resizable = opts.resizable }
	for name, color in pairs(colors) do all["color " .. tostring(name)] = color end
	for name, value in pairs(all) do
		local r = host("win look", w.id .. "\0\0" .. name, tostring(value))
		if not r or r:byte() ~= 0 then
			if new then host("win close", w.id .. "\0") end
			error(r, 3)
		end
	end
end

function jot.window(opts)
	local usage = 'jot.window({ cols = 40, rows = "50%" }), and x, y, parent, margin, padding, gap, border, title, title_pos, title_size, footer, footer_pos, footer_size, colors, side, keep, external, movable, resizable, input ("" or a text to start with), multiline and complete if needed'
	if type(opts) ~= "table" or opts.title ~= nil and type(opts.title) ~= "string" or opts.footer ~= nil and type(opts.footer) ~= "string" or opts.input ~= nil and type(opts.input) ~= "string" or opts.parent ~= nil and getmetatable(opts.parent) ~= Win then error("usage: " .. usage, 2) end
	local complete = completion('jot.window({ input = "", complete = "dir" })', opts)
	if complete and not (opts.input or opts.multiline) then error('complete is for a window to type in, with input = ""', 2) end
	if opts.external and (opts.parent or opts.side) then error("a window with external = true is outside of Jot, so it has no parent and no side", 2) end
	local at = box(usage, opts, opts.gap)
	local id = call_id("jot.window")
	local w = setmetatable({ id = ask("win open", id .. "\0" .. at .. "\0" .. (opts.parent and opts.parent.id or "") .. (opts.multiline and "\0m" .. (opts.input or "") or opts.input and "\0i" .. opts.input or ""), opts.title), owner = owner, complete = complete, where = "" }, Win)
	windows[w.id] = w
	if opts.keep or opts.external then ask("win keep", w.id .. "\0", owner) end
	if opts.external then ask("win external", w.id .. "\0") end
	if complete then ask("win complete", w.id .. "\0") end
	look(usage, w, opts, true)
	return w
end

function methods:set(lines)               -- a table of lines, or a text
	local id = win("w:set({ ... })", self)
	ask("win set", id, text_of("w:set({ ... })", lines))
end

-- Writes over what is there, and leaves the rest alone. col counts characters, not bytes: it is a place in the window.
-- `background` is the color behind the text, which fills the whole cells.
function methods:put(line, col, text, color, background)
	local usage = 'w:put(line, col, "text", "keyword", "#282a36"), where col can be "center" or "right", and both colors can be left out'
	local id = win(usage, self)
	if type(text) == "number" then text = tostring(text) end
	if not line or not col or color ~= nil and type(color) ~= "string" or background ~= nil and type(background) ~= "string" then error("usage: " .. usage, 2) end
	if col ~= "center" and col ~= "right" then
		if type(col) ~= "number" then error("usage: " .. usage, 2) end
		col = places(usage, 2, math.max(col, 1) - 1)
	end
	ask("win put", id .. places(usage, 2, line) .. "\0" .. col, (color or "") .. "\0" .. (background or "") .. "\0" .. text_of(usage, text))
end

function methods:text()
	return (ask("win text", win("w:text()", self)))
end

function methods:select(line)             -- nil: none
	local usage = "w:select(line)"
	ask("win select", win(usage, self) .. places(usage, 2, line))
end

function methods:color(line, from, to, name, background)      -- from and to as string.find gives them
	local usage = 'w:color(line, from, to, "keyword", "#282a36"): the color of the text and the one behind it, one of them can be nil'
	if not line or name == nil and background == nil or name ~= nil and type(name) ~= "string" or background ~= nil and type(background) ~= "string" then error("usage: " .. usage, 2) end
	ask("win color", win(usage, self) .. places(usage, 2, line, from, to), (name or "") .. "\0" .. (background or ""))
end

function methods:file(path, line)
	local usage = 'w:file("file.txt", line)'
	if type(path) ~= "string" then error("usage: " .. usage, 2) end
	ask("win file", win(usage, self) .. places(usage, 2, line), path)
end

function methods:buf(buf, line)
	local usage = 'w:buf(jot.buf(), line)'
	if getmetatable(buf) ~= Buf then error("usage: " .. usage, 2) end
	ask("win buf", win(usage, self) .. places(usage, 2, line), buf.id)
end

function methods:move(opts)
	local usage = "w:move({ x = 1, y = 1, cols = 40, rows = \"50%\", margin = 0, padding = 0, border = \"single\", title = \"\", footer = \"\", colors = {}, movable = true, resizable = true }), what is left out stays as it is"
	if type(opts) ~= "table" or opts.title ~= nil and type(opts.title) ~= "string" or opts.footer ~= nil and type(opts.footer) ~= "string" then error("usage: " .. usage, 2) end
	ask("win move", win(usage, self) .. box(usage, opts, opts.title and 1), opts.title)
	look(usage, self, opts)
end

function methods:close()                  -- also when it is closed already
	host("win close", win("w:close()", self))
end

function methods:closed()
	return ask("win open?", win("w:closed()", self)) == ""
end

function methods:focus()                  -- of the windows that jot.wait names, this one gets the keyboard from now on
	ask("win focus", win("w:focus()", self))
end

-- Many lines that are searched on another thread (plugins/lists.rs). A list is gone when the call that made it ends.
local List = { __name = "list" }
List.__index = List
local lists = setmetatable({}, { __mode = "v" })

local function new_list(answer, files)
	local id, folder = answer:match("^(%d+)\0(.*)$")
	local l = setmetatable({ id = id, files = files, folder = folder }, List)
	lists[id] = l
	return l
end

local function of_files(what, opts)
	local usage = ('usage: jot.%s(), or jot.%s({ cwd = "folder", hidden = true, ignored = true })'):format(what, what)
	opts = opts or {}
	if type(opts) ~= "table" or opts.cwd ~= nil and type(opts.cwd) ~= "string" then error(usage, 3) end
	local flags = (opts.hidden and "h" or "") .. (opts.ignored and "i" or "")
	return new_list(ask("list " .. what, call_id("jot." .. what, 4) .. "\0" .. flags, opts.cwd, 4), true)
end

-- the files of the working folder, or of `cwd`; `hidden` and `ignored` (by .gitignore) ones if you ask for them
function jot.files(opts) return (of_files("files", opts)) end

-- the lines in these files that match the query, which is a pattern as / takes it
function jot.grep(opts) return (of_files("grep", opts)) end

function jot.lines(lines)
	local id = call_id("jot.lines")
	return new_list(ask("list lines", tostring(id), text_of("jot.lines({ ... })", lines)), false)
end

local function list_id(usage, l, level)
	if getmetatable(l) ~= List then error("usage: " .. usage, level or 3) end
	return l.id
end

local function state(l)
	return ask("list state", list_id("list:count()", l, 4), nil, 4):match("(%d+) (%d+) (%d) (%d)")
end

function List:query(text)
	if type(text) ~= "string" then error('usage: list:query("text")', 2) end
	ask("list query", list_id('list:query("text")', self), text)
end

function List:count()                     -- how many match, and how many there are
	local found, total = state(self)
	return math.tointeger(found), math.tointeger(total)
end

function List:ready()                     -- are these the results of the last query?
	local _, _, ready = state(self)
	return ready == "1"
end

function List:done()                      -- and are there no more lines to come?
	local _, _, _, done = state(self)
	return done == "1"
end

-- The results from..to, the best one is 1. An item has text, n (which line it is), matches ({ from, to } for each part
-- that matches, as w:color takes them), in a list of files path, and in one of jot.grep line and col too.
function List:items(from, to)
	local usage = "list:items(from, to)"
	local id = list_id(usage, self)
	if type(from) ~= "number" or type(to) ~= "number" then error("usage: " .. usage, 2) end
	local items = {}
	for n, at, place, text in ask("list items", id .. "\0" .. places(usage, 2, math.max(from, 1), math.max(to, 0))):gmatch("(%d+)\0([^\0]*)\0([^\0]*)\0([^\0]*)\0") do
		local matches = {}
		for a, b in at:gmatch("(%d+)-(%d+)") do matches[#matches + 1] = { math.tointeger(a), math.tointeger(b) } end
		local line, col, name = place:match("(%d+) (%d+) (%d+)")
		items[#items + 1] = {
			text = text, n = math.tointeger(n), matches = matches, line = math.tointeger(line), col = math.tointeger(col),
			path = self.files and self.folder .. text:sub(1, math.tointeger(name) or -1) or nil,
		}
	end
	return items
end

-- What happens next in one of these windows, as a table:
--   key = "down"          a key (in an input window only those that do not edit its text or move in it), written as in jot.map
--   text = "abc"          the text of an input window, after it changed
--   click = 1             a click (2: a double click) on `line` and `col`; no line below the last one
--   drag = true           the pointer went to another place with the button of a click still down. `line` and `col` are the
--                         nearest ones when it is outside of the text or the window
--   release = true        after a drag that button came up, at the last `line` and `col`
--   hover = true          the pointer is on another `line`
--   wheel = 3             the wheel, in lines; negative is up
--   size = true           jot.size() or the size of the window is not what it was
--   outside = true        a click beside the windows
--   results = true        a list has found something else, or more; `list` says which one
-- and `window`, where it happened.
function jot.wait(...)
	local list = pack(...)
	local windows_too = false
	for i = 1, list.n do
		local kind = getmetatable(list[i])
		if kind ~= Win and kind ~= List then error("usage: jot.wait(window, ...)", 2) end
		windows_too = windows_too or kind == Win
		list[i] = list[i].id
	end
	if not windows_too then error("usage: jot.wait(window, ...), with one window at least", 2) end
	local id, what, text, n, line, col = wait("jot.wait", "wait", call_id("jot.wait") .. "\0" .. table.concat(list, " "))
	local ev = { window = windows[id], list = lists[id], line = line, col = col }
	if what == "key" or what == "text" then ev[what] = text else ev[what] = n or true end
	return ev
end

-- jot.run({ "git", "status" }, { cwd = "..." }) -> { code = 0, out = "...", err = "..." }. No shell is involved.
-- stdin = "text" is what the program reads.
-- With wait = true Jot itself stands still until the program is done, or Ctrl+C stops it: that is the error "interrupted".
-- With a number of seconds the program is stopped after that time too, and `code` is 124. Neovim does the same.
function jot.run(args, opts)
	local usage = 'usage: jot.run({ "git", "status" }), and { cwd = "folder", stdin = "text", wait = 10 } after it if needed'
	if type(args) ~= "table" or #args == 0 or opts ~= nil and type(opts) ~= "table" then error(usage, 2) end
	local list = {}
	for i, a in ipairs(args) do
		if type(a) ~= "string" and type(a) ~= "number" or tostring(a):find("\0", 1, true) then error(usage, 2) end
		list[i] = tostring(a)
	end
	local cwd = opts and opts.cwd
	if cwd ~= nil and type(cwd) ~= "string" then error(usage, 2) end
	local stdin = opts and opts.stdin
	if stdin ~= nil and type(stdin) ~= "string" then error(usage, 2) end
	if stdin then cwd = (cwd or "") .. "\0" .. stdin end
	local seconds = opts and opts.wait
	if seconds then
		if seconds ~= true and (type(seconds) ~= "number" or not (seconds > 0 and seconds <= 1e6)) then error(usage, 2) end
		local all = (seconds == true and 0 or math.ceil(seconds * 1000)) .. "\0" .. table.concat(list, "\0")
		if can_wait() and ask("frozen") == "" then
			local code, out, err = wait("jot.run", "run and wait", all, cwd)
			if not code then error("interrupted", 0) end
			return { code = code, out = out, err = err }
		end
		local r = ask("run and block", "0\0" .. all, cwd)
		local code, size, at = r:match("^(%-?%d+) (%d+) ()")
		return { code = math.tointeger(code), out = r:sub(at, at + size - 1), err = r:sub(at + size) }
	end
	local code, out, err = wait("jot.run", "run", table.concat(list, "\0"), cwd)
	return { code = code, out = out, err = err }
end

-- the answer, or nil after Esc
function jot.ask(question, text, opts)
	local usage = 'jot.ask("Name: "), and the text to start with and { complete = "dir" } after it if needed'
	if type(question) ~= "string" or text ~= nil and type(text) ~= "string" then error("usage: " .. usage, 2) end
	local complete, where = completion(usage, opts)
	if task then task.complete, task.where = complete, where end           -- for as long as it waits, see dispatch.complete
	return wait("jot.ask", "ask", question, text)
end

function jot.sleep(seconds)
	if type(seconds) ~= "number" or not (seconds >= 0 and seconds <= 1e6) then error("usage: jot.sleep(seconds)", 2) end
	wait("jot.sleep", "sleep", tostring(seconds))
end

-- to the clipboard
function jot.copy(text)
	if type(text) ~= "string" and type(text) ~= "number" then error('usage: jot.copy("text")', 2) end
	call("copy", tostring(text))
end

-- The keys of a folder's list (files.rs), netrw's: % new file, d new folder, R rename, D delete. `name` is the entry at the
-- caret, a folder ends in "/".
local function folder_key(key, dir, name)
	local folder, bare = name:sub(-1) == "/", name:gsub("/$", "")
	local at, err, said = "", nil, nil              -- the entry to go to, what went wrong, what was done
	if key == "D" then
		local answer = jot.ask("Delete " .. (folder and "the folder " .. bare .. " and everything in it" or name) .. "? (y/n) ")
		answer = answer and answer:lower():match("^%s*(%a+)%s*$")
		if answer ~= "y" and answer ~= "yes" then return end
		err, said = host("delete", dir .. name), "deleted " .. name
	elseif key == "R" then
		local new = jot.ask("Rename " .. bare .. " to: ", bare)
		if not is_path(new) or new == bare then return end
		err, said = host("rename", dir .. name, dir .. new), bare .. " is now " .. new
		at = folder and not new:find("/$") and new .. "/" or new
	else
		local new = jot.ask(key == "d" and "New folder: " or "New file: ")
		if not is_path(new) then return end
		if key == "d" and not new:find("[/\\]$") then new = new .. "/" end
		err, said, at = host("create", dir .. new), "created " .. new, new
	end
	-- of "a/b.txt" the list shows "a/"; after an error it can have changed too
	host("relist", dir, err and name or at:match("^[^/]*/?"))
	if err then error(err, 0) end
	jot.print(said)
end

-- These read any file, and take compiled Lua, which can crash Jot. jot.source is the way to run another file.
_G.dofile, _G.loadfile, _G.load = nil, nil, nil

local shared = _G

-- The `require` of a plugin, or of the configuration files ("").
local function require_of(name)
	return function(what)                         -- "part" is part.lua in its folder, else the plugin with that name
		if type(what) ~= "string" then error('usage: require("part")', 2) end
		local m = modules[name .. "/" .. what] or modules[what .. "/init"]
		if not m then
			call("module", what, name)            -- comes back to dispatch.module
			m = modules[name .. "/" .. what]
		end
		return m[1]
	end
end
shared.require = require_of("")

-- the global names of a plugin: its own, and behind them the usual ones
local function env_of(name)
	local env = { os = { time = os_all.time, date = os_all.date, clock = os_all.clock, getenv = os_all.getenv } }
	env._G = env
	env.require = require_of(name)
	return setmetatable(env, { __index = shared })
end

-- run `fn` as the code of a plugin, not as a call that can wait
local function as(name, fn, ...)
	local owner_before, task_before = owner, task
	owner, task = name, nil
	local r = pack(pcall(fn, ...))
	owner, task = owner_before, task_before
	if not r[1] then error(r[2], 0) end
	return r[2]
end

local envs = { [""] = shared }
local function load_file(name, file, text, ...)
	local key = name .. "/" .. file
	local fn, err = load(text, "@" .. key:gsub("^/", "") .. ".lua", "t", envs[name])
	if not fn then error(err, 0) end
	modules[key] = { true }                       -- two files that require each other
	local ok, result = pcall(as, name, fn, ...)
	modules[key] = ok and { result } or nil       -- after an error the next require runs it again
	if not ok then error(result, 0) end
end

-- Go on with a call. Returns whose it was and the error, if it failed.
local function go(t, ...)
	local owner_before, task_before = owner, task
	owner, task, t.waits = t.owner, t, nil
	local ok, err = resume(t.co, ...)
	owner, task = owner_before, task_before
	local ended = status(t.co) == "dead"
	if ended or not t.waits then
		coroutine_close(t.co)                     -- a call that failed still has its local <close> variables
		if t.id then host("win end", tostring(t.id), ok and ended and "" or "failed") end
	end
	if not ok then
		return t.owner, err
	elseif not ended and not t.waits then
		return t.owner, "coroutine.yield waits for nothing here (jot.sleep waits for a time)"      -- or it ran too long: config.rs
	end
end

-- what Jot calls (config::call)
local dispatch = {}

function dispatch.load(name, text)
	envs[name] = env_of(name)
	load_file(name, "init", text, options[name] or {})
end

function dispatch.module(name, file, text)
	load_file(name, file, text)
end

local function forget_modules(name)
	for k in pairs(copy(modules)) do
		if k:sub(1, #name + 1) == name .. "/" then modules[k] = nil end
	end
end

-- a configuration file is sourced: what it requires is read again
function dispatch.sourcing() forget_modules("") end

local function forget_watches(name)
	for n, w in pairs(copy(watches)) do
		if w.owner == name then
			watches[n] = nil
			host("unwatch", tostring(n))
		end
	end
end

-- settings.lua runs (again), and says what the options are
function dispatch.settings()
	options = {}
	forget_watches("")
end

-- everything that a plugin has set up, before it is loaded again or because it failed
function dispatch.forget(name)
	for n, k in pairs(copy(keys)) do
		if k.owner == name then
			keys[n] = nil
			host("unmap", "<function " .. n .. ">")
		end
	end
	for n, t in pairs(waiting) do
		if t.owner == name then
			host("stop", tostring(n))
			coroutine_close(t.co)
			if t.id then host("win end", tostring(t.id), "failed") end
		end
	end
	forget_watches(name)
	for _, list in ipairs({ commands, waiting, handlers }) do
		for k, v in pairs(copy(list)) do
			if v.owner == name then list[k] = nil end
		end
	end
	forget_modules(name)
end

function dispatch.command(name, arg)
	local c = commands[name]
	if c then return go({ co = create(c.fn), owner = c.owner, chain = chain() }, arg) end
end

-- What `complete` of a command, a question or a window gives. `line` is what is typed there and `word` the part that is
-- completed (Neovim's ArgLead). The host picks those that fit.
local function candidates(c, word, line)
	local from = c and c.complete
	if not from then return end
	if type(from) == "string" then
		host("candidates", c.where .. from)
		return
	end
	local ok, list = true, from
	if type(from) == "function" then ok, list = pcall(as, c.owner, from, word, line) end
	if not ok then return c.owner, list end
	local texts = {}
	for i, text in ipairs(type(list) == "table" and list or {}) do
		if type(text) ~= "string" and type(text) ~= "number" then list = false break end
		texts[i] = text
	end
	if list ~= nil and type(list) ~= "table" then return c.owner, "complete needs a table with only texts" end
	host("candidates", c.where .. "list", table.concat(texts, "\0"))
end

-- Tab after the command `name`, or in the answer to the question with the number `name`
function dispatch.complete(name, word, line) return candidates(commands[name] or waiting[name], word, line) end

-- Ctrl+Space in a window
function dispatch.complete_window(id, word, line) return candidates(windows[id], word, line) end

function dispatch.key(n)
	local k = keys[n]
	if k then return go({ co = create(k.fn), owner = k.owner, chain = chain() }) end
end

function dispatch.folder(...)
	return go({ co = create(folder_key), owner = "", chain = chain() }, ...)
end

function dispatch.event(n, id, path, from)
	local h = handlers[n]
	if h then return go({ co = create(h.fn), owner = h.owner, chain = from .. n .. "," }, h.event == "resize" and jot.size() or id == "0" and path or buffer(id, path)) end
end

function dispatch.watched(n)
	local w = watches[n]
	if w then return go({ co = create(w.fn), owner = w.owner, chain = chain() }, w.path) end
end

-- Shift+Esc: the call with this number is over
function dispatch.stop(id)
	for n, t in pairs(copy(waiting)) do
		if t.id == id then
			waiting[n] = nil
			host("stop", tostring(n))
			coroutine_close(t.co)
		end
	end
end

function dispatch.done(n, ...)
	local t = waiting[n]                          -- nil: its plugin was loaded again
	waiting[n] = nil
	if t then return go(t, ...) end
end

-- A theme may be someone else's. It sees this and nothing more, so all it can do is set colors.
function dispatch.theme(name, text)
	local env = setmetatable({}, { __index = function(_, k) error("a theme can only set colors, there is no " .. tostring(k), 2) end })
	env.jot = setmetatable({}, {
		__index = function(_, k)
			if k == "color" then return jot.color end
			error("a theme can only set colors, there is no jot." .. tostring(k), 2)
		end,
	})
	env.string, env.table, env.math = copy(string), copy(table), copy(math)
	env.pairs, env.ipairs, env.next, env.type, env.tostring, env.tonumber = pairs, ipairs, next, type, tostring, tonumber
	local fn, err = load(text, "@" .. name, "t", env)
	if not fn then error(err, 0) end
	fn()
end

return function(what, ...) return dispatch[what](...) end
