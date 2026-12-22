-- The `jot` table that every configuration file sees. It is made once and stays, so a file may keep `local map = jot.map`.
-- host(what, a, b) does the work in the editor and returns an error text, or nil (config.rs, Jot::host).
-- The second half is for code that runs later: plugins, and the functions that a file gives to jot.map and jot.command.
-- Every such call is a coroutine, so it can wait for a program or an answer while Jot goes on (plugins.rs).
local host, takes_value = ...
local load, os_all = load, os
local create, resume, status, yield, running, yieldable = coroutine.create, coroutine.resume, coroutine.status, coroutine.yield, coroutine.running, coroutine.isyieldable
local pack, unpack, tostring = table.pack, table.unpack, tostring
os = nil

-- the level points the error at the line of the configuration file: call <- the function below <- the file
local function call(what, a, b)
	local err = host(what, a, b)
	if err then error(err, 3) end
end

local function write_only(name)
	return function(_, k) error(name .. "." .. tostring(k) .. " can only be set, not read", 2) end
end

jot = {}

jot.opt = setmetatable({}, {
	__index = write_only("jot.opt"),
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
	__index = write_only("jot.color"),
	__newindex = function(_, k, v)
		if type(v) ~= "string" then error(tostring(k) .. ' needs a color like "#282a36"', 2) end
		call("color", tostring(k), v)
	end,
})

local owner = ""         -- the plugin whose code runs now; "" is a configuration file
local task               -- the call that runs now: { co, owner, waits }
local keys = {}          -- the functions of jot.map: number -> { fn, owner }
local commands = {}      -- the functions of jot.command: name -> { fn, owner }
local waiting = {}       -- the calls that wait: number -> task
local options = {}       -- plugin -> what jot.plugin said about it
local modules = {}       -- "plugin/file" -> { what the file returned }
local last = 0           -- the last number given to a function or a wait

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

function jot.source(file)
	if type(file) ~= "string" then error('usage: jot.source("colors.lua")', 2) end
	call("source", file)
end

-- anything else that can be typed after a ":"
function jot.cmd(command)
	if type(command) ~= "string" then error('usage: jot.cmd("cd ~/projects")', 2) end
	call("cmd", command)
end

function jot.theme(file)
	if type(file) ~= "string" then error('usage: jot.theme("dracula.lua")', 2) end
	call("theme", file)
end

function jot.plugin(name, opts)
	if type(name) ~= "string" or opts ~= nil and type(opts) ~= "table" then error('usage: jot.plugin("git"), or jot.plugin("git", { program = "git" })', 2) end
	options[name] = opts or {}
	call("plugin", name, owner)
end

function jot.command(name, fn)
	if type(name) ~= "string" or type(fn) ~= "function" then error('usage: jot.command("hello", function(arg) ... end)', 2) end
	call("command", name, owner)
	commands[name] = { fn = fn, owner = owner }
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

-- jot.run({ "git", "status" }, { cwd = "..." }) -> { code = 0, out = "...", err = "..." }. No shell is involved.
function jot.run(args, opts)
	local usage = 'usage: jot.run({ "git", "status" }), and { cwd = "folder" } after it if needed'
	if type(args) ~= "table" or #args == 0 or opts ~= nil and type(opts) ~= "table" then error(usage, 2) end
	local list = {}
	for i, a in ipairs(args) do
		if type(a) ~= "string" and type(a) ~= "number" or tostring(a):find("\0", 1, true) then error(usage, 2) end
		list[i] = tostring(a)
	end
	local cwd = opts and opts.cwd
	if cwd ~= nil and type(cwd) ~= "string" then error(usage, 2) end
	local code, out, err = wait("jot.run", "run", table.concat(list, "\0"), cwd)
	return { code = code, out = out, err = err }
end

-- the answer, or nil after Esc
function jot.ask(question, text)
	if type(question) ~= "string" or text ~= nil and type(text) ~= "string" then error('usage: jot.ask("Name: "), and the text to start with after it if needed', 2) end
	return wait("jot.ask", "ask", question, text)
end

function jot.sleep(seconds)
	if type(seconds) ~= "number" or not (seconds >= 0 and seconds <= 1e6) then error("usage: jot.sleep(seconds)", 2) end
	wait("jot.sleep", "sleep", tostring(seconds))
end

-- These read any file, and take compiled Lua, which can crash Jot. jot.source is the way to run another file.
_G.dofile, _G.loadfile, _G.load = nil, nil, nil

local function copy(t)
	local new = {}
	for k, v in pairs(t) do new[k] = v end
	return new
end

local shared = _G

-- the global names of a plugin: its own, and behind them the usual ones
local function env_of(name)
	local env = { os = { time = os_all.time, date = os_all.date, clock = os_all.clock, getenv = os_all.getenv } }
	env._G = env
	function env.require(what)                    -- "part" is part.lua of this plugin, else the plugin with that name
		if type(what) ~= "string" then error('usage: require("part")', 2) end
		local m = modules[name .. "/" .. what] or modules[what .. "/init"]
		if not m then
			call("module", what, name)            -- comes back to dispatch.module
			m = modules[name .. "/" .. what]
		end
		return m[1]
	end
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

local envs = {}
local function load_file(name, file, text, ...)
	local fn, err = load(text, "@" .. name .. "/" .. file .. ".lua", "t", envs[name])
	if not fn then error(err, 0) end
	modules[name .. "/" .. file] = { true }       -- two files that require each other
	modules[name .. "/" .. file] = { as(name, fn, ...) }
end

-- Go on with a call. Returns whose it was and the error, if it failed.
local function go(t, ...)
	local owner_before, task_before = owner, task
	owner, task, t.waits = t.owner, t, nil
	local ok, err = resume(t.co, ...)
	owner, task = owner_before, task_before
	if not ok then
		return t.owner, err
	elseif status(t.co) == "suspended" and not t.waits then
		return t.owner, "coroutine.yield waits for nothing here (jot.sleep waits for a time)"      -- or it ran too long: config.rs
	end
end

-- what Jot calls (config::call)
local dispatch = {}

function dispatch.load(name, text)
	envs[name] = env_of(name)
	load_file(name, "init", text, options[name])
end

function dispatch.module(name, file, text)
	load_file(name, file, text)
end

-- everything that a plugin has set up, before it is loaded again or because it failed
function dispatch.forget(name)
	for n, k in pairs(copy(keys)) do
		if k.owner == name then
			keys[n] = nil
			host("unmap", "<function " .. n .. ">")
		end
	end
	for _, list in ipairs({ commands, waiting }) do
		for k, v in pairs(copy(list)) do
			if v.owner == name then list[k] = nil end
		end
	end
	for k in pairs(copy(modules)) do
		if k:sub(1, #name + 1) == name .. "/" then modules[k] = nil end
	end
end

function dispatch.command(name, arg)
	local c = commands[name]
	if c then return go({ co = create(c.fn), owner = c.owner }, arg) end
end

function dispatch.key(n)
	local k = keys[n]
	if k then return go({ co = create(k.fn), owner = k.owner }) end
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
