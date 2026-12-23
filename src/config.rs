// The configuration files are Lua. This file knows Lua and nothing about the window: the editor hands over a `host`
// function that does what a file asks for (Jot::host in main.rs), and gets errors back as one line of text.
//
//   settings.lua (and the files it sources) calls the functions of the `jot` table, see config/prelude.lua
//   servers.lua and languages.lua return a table: they are data
//
// One Lua state lives as long as Jot does. The functions in `jot` find the host of the moment in the registry, so they
// stay valid between two files, and Lua code that Jot calls later only needs a `with_host` around the call (`call`).
// There is no io, package or debug library: plugins (plugins.rs) start programs with jot.run. Someone else's theme is
// run by jot.theme, where only jot.color exists.
//
// Lua runs in the thread of the window, so code that goes on for MAX_RUN is stopped, see Limit.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use mlua::chunk::ChunkMode;
use mlua::debug::HookTriggers;
use mlua::{Function, IntoLuaMulti, Lua, LuaOptions, StdLib, Table, Value, VmState};

use crate::lsp::ServerDef;

pub mod migrate;

const HOST: &str = "jot.host";
const DISPATCH: &str = "jot.dispatch";            // what the prelude returns: the way into plugins and other later code
const MAX_RUN: Duration = Duration::from_secs(2);
pub const TOO_LONG: &str = "it ran for 2 seconds without a pause, and was stopped";
pub const FLAGS: &[&str] = &["number", "wrap", "cursorline", "cul", "matchbracket", "mb", "showtabs", "splash", "lsp", "lsplog", "autoindent", "ai", "expandtab", "et", "autopair", "ignorecase", "smartcase", "hlsearch", "incsearch", "is", "ligatures", "bomb"];
// the options of :set that can be followed by something
pub const TAKES_VALUE: &[&str] = &["relativenumber", "rnu", "syntax", "autosave", "swap", "pairs", "caret", "font", "home", "cfontsize", "sfontsize", "termsize", "winborder", "hlcount", "scrolloff", "so", "tabstop", "ts", "shiftwidth", "sw", "softtabstop", "sts", "fileformat", "ff", "fileencoding", "fenc"];

// what is asked for ("set", "map", ...) and its two arguments; returns an error, or None
pub type Host<'a> = &'a mut dyn FnMut(&str, &str, &str) -> Option<String>;

// When the Lua code that runs now has to be done. Time that Jot itself takes for it does not count.
//  A call that can wait is paused, and never goes on: unlike an error, no pcall can catch that. Other code (a
// configuration file, a table.sort) gets an error the next time.
// ponytail: one slow string.find is not seen, and a pcall in a loop inside table.sort goes on; only a second thread could end those
#[derive(Default)]
struct Limit {
	until: Cell<Option<Instant>>,    // None: no Lua runs
	strikes: Cell<u32>,
}

impl Limit {
	// `f` runs Lua. Inside of another run it shares its time.
	fn run<R>(&self, f: impl FnOnce() -> R) -> R {
		if self.until.get().is_some() {
			return f();
		}
		self.strikes.set(0);
		self.until.set(Some(Instant::now() + MAX_RUN));
		let r = f();
		self.until.set(None);
		r
	}

	fn check(&self) -> mlua::Result<VmState> {
		let now = Instant::now();
		if self.until.get().is_none_or(|t| now < t) {
			return Ok(VmState::Continue);
		}
		let n = self.strikes.get();
		self.strikes.set(n + 1);
		self.until.set(Some(now + Duration::from_millis(50)));      // for what is left to do, like handing the error on
		if n % 2 == 0 { Ok(VmState::Yield) } else { Err(mlua::Error::runtime(TOO_LONG)) }
	}
}

fn limit(lua: &Lua) -> Rc<Limit> {
	lua.app_data_ref::<Rc<Limit>>().expect("new_lua sets it").clone()
}

pub fn new_lua() -> Lua {
	let make = || {
		let lua = Lua::new_with(StdLib::TABLE | StdLib::STRING | StdLib::MATH | StdLib::UTF8 | StdLib::COROUTINE | StdLib::OS, LuaOptions::default())?;
		let limit = Rc::new(Limit::default());
		lua.set_app_data(limit.clone());
		lua.set_global_hook(HookTriggers::new().every_nth_instruction(10_000), move |_, _| limit.check())?;
		let host = lua.create_function(|lua, args: (String, String, Option<String>)| match lua.named_registry_value::<Option<Function>>(HOST)? {
			Some(f) => f.call::<Option<String>>(args),
			None => Ok(Some("the jot functions cannot be used here".to_owned())),      // servers.lua, languages.lua
		})?;
		let takes_value = lua.create_table_from(TAKES_VALUE.iter().map(|n| (*n, true)))?;
		let dispatch: Function = lua.load(include_str!("config/prelude.lua")).set_name("@prelude.lua").call((host, takes_value))?;
		lua.set_named_registry_value(DISPATCH, dispatch)?;
		Ok::<_, mlua::Error>(lua)
	};
	make().expect("the prelude is part of Jot")
}

// While `f` runs, the functions of `jot` go to `host`. Calls can be nested (a file that sources a file).
fn with_host<R>(lua: &Lua, host: Host, f: impl FnOnce() -> mlua::Result<R>) -> mlua::Result<R> {
	let before: Value = lua.named_registry_value(HOST)?;
	let limit = limit(lua);
	let result = lua.scope(|scope| {
		let now = scope.create_function_mut(|_, (what, a, b): (String, String, Option<String>)| {
			let start = Instant::now();
			let r = host(&what, &a, b.as_deref().unwrap_or(""));
			limit.until.set(limit.until.get().map(|t| t + start.elapsed()));
			Ok(r)
		})?;
		lua.set_named_registry_value(HOST, now)?;
		limit.run(f)
	});
	lua.set_named_registry_value(HOST, before)?;
	result
}

fn chunk(lua: &Lua, name: &str, text: &str) -> mlua::Result<Function> {
	let text = text.trim_start_matches('\u{feff}');       // Notepad can put an invisible marker (BOM) at the start of a file
	lua.load(text).set_name(format!("@{name}")).set_mode(ChunkMode::Text).into_function()
}

// "settings.lua:3: Unknown set argument x", without the stack trace
fn message(e: mlua::Error) -> String {
	let text = match e {
		mlua::Error::CallbackError { cause, .. } => return message((*cause).clone()),
		mlua::Error::RuntimeError(m) | mlua::Error::SyntaxError { message: m, .. } => m,
		other => other.to_string(),
	};
	first_line(&text)
}

pub fn run(lua: &Lua, name: &str, text: &str, host: Host) -> Result<(), String> {
	with_host(lua, host, || chunk(lua, name, text)?.call::<()>(())).map_err(message)
}

// Calls `dispatch` of the prelude. Returns the error and the plugin it comes from ("" for a configuration file).
pub fn call(lua: &Lua, host: Host, args: impl IntoLuaMulti) -> Option<(String, String)> {
	let result = with_host(lua, host, || lua.named_registry_value::<Function>(DISPATCH)?.call::<(Option<String>, Value)>(args));
	match result {
		Ok((None, _)) => None,
		Ok((Some(owner), _)) if limit(lua).strikes.get() > 0 => Some((owner, TOO_LONG.to_owned())),
		Ok((Some(owner), Value::Error(e))) => Some((owner, message(*e))),
		Ok((Some(owner), e)) => Some((owner, first_line(&e.to_string().unwrap_or_default()))),
		Err(e) => Some((String::new(), message(e))),
	}
}

fn first_line(text: &str) -> String {
	text.lines().find(|l| !l.trim().is_empty()).unwrap_or("it failed without a message").trim_end().to_owned()
}

// the table that a data file returns (a file that returns nothing gives an empty one)
fn data(lua: &Lua, name: &str, text: &str) -> Result<Table, String> {
	match limit(lua).run(|| chunk(lua, name, text).and_then(|f| f.call::<Value>(()))).map_err(message)? {
		Value::Table(t) => Ok(t),
		Value::Nil => lua.create_table().map_err(message),
		other => Err(format!("{name}: it must return a table, not a {}", other.type_name())),
	}
}

// "rs" or { "rs", "rsx" }
fn words(v: Value) -> Option<Vec<String>> {
	match v {
		Value::String(s) => Some(vec![s.to_str().ok()?.to_owned()]),
		Value::Table(t) => t.sequence_values::<Value>().map(|v| match v {
			Ok(Value::String(s)) => Some(s.to_str().ok()?.to_owned()),
			_ => None,
		}).collect(),
		_ => None,
	}
}

// servers.lua: return { { ext = "rs", cmd = "rust-analyzer" }, ... }
pub fn servers(lua: &Lua, name: &str, text: &str) -> Result<Vec<ServerDef>, String> {
	data(lua, name, text)?.sequence_values::<Value>().enumerate().map(|(i, v)| {
		let bad = || format!("{name}: server {} must look like {{ ext = \"rs\", cmd = \"rust-analyzer\" }}", i + 1);
		let Ok(Value::Table(t)) = v else { return Err(bad()) };
		let get = |k: &str| t.raw_get::<Value>(k).unwrap_or(Value::Nil);
		let markers = match get("markers") {
			Value::Nil => Vec::new(),
			v => words(v).ok_or_else(bad)?,
		};
		let exts = words(get("ext")).filter(|e| !e.is_empty()).ok_or_else(bad)?;
		let cmd = match get("cmd") {
			Value::String(s) => s.to_string_lossy().trim().to_owned(),
			_ => String::new(),
		};
		if cmd.is_empty() { Err(bad()) } else { Ok(ServerDef { exts, cmd, markers }) }
	}).collect()
}

// languages.lua: return { ["//"] = { "rs", "c" }, ... }  ->  (extension or file name in lowercase, what starts a comment)
pub fn comments(lua: &Lua, name: &str, text: &str) -> Result<Vec<(String, String)>, String> {
	let mut out = Vec::new();
	for pair in data(lua, name, text)?.pairs::<Value, Value>() {
		let bad = || format!("{name}: an entry must look like [\"//\"] = {{ \"rs\", \"c\" }}");
		let (Value::String(token), exts) = pair.map_err(message)? else { return Err(bad()) };
		let token = token.to_string_lossy().to_string();
		for e in words(exts).ok_or_else(bad)? {
			out.push((e.trim_start_matches('.').to_lowercase(), token.clone()));
		}
	}
	out.sort();          // a Lua table has no order
	Ok(out)
}

#[cfg(test)]
mod tests;
