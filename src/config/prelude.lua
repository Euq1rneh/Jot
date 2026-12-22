-- The `jot` table that every configuration file sees. It is made once and stays, so a file may keep `local map = jot.map`.
-- host(what, a, b) does the work in the editor and returns an error text, or nil (config.rs, Jot::host).
local host, takes_value = ...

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

function jot.map(key, text)
	if type(key) ~= "string" or type(text) ~= "string" then error('usage: jot.map("ctrl+q", ":q<CR>")', 2) end
	call("map", key, text)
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

-- These read any file, and take compiled Lua, which can crash Jot. jot.source is the way to run another file.
dofile, loadfile, load = nil, nil, nil
