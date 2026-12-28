// Plugins: folders with Lua code, in <config>/plugins or where jot.plugin says. Those that jot.plugin names are loaded, but not
// those in DISABLED_FILE, and it gives them their options. How their calls are run and paused is in config/prelude.lua, what they ask of Jot is here.
//
// jot.run, jot.ask and jot.sleep pause the call that asks, under a number. When Jot has what it waits for (a frame
// looks: poll_plugins), the call goes on with it. So Lua runs in the thread of the window, always between two things
// that Jot does, and only the programs it starts run beside it.

use std::collections::VecDeque;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use mlua::IntoLuaMulti;

use crate::editor::Editor;
use crate::buffer::Buffer;
use crate::disk::Disk;
use crate::{Error, Jot, Message, Mode, NO_NAME, PLUGINS_DIR_NAME, SETTINGS_FILE, SHELL_MAX, config, file_name_of, is_page, key_label, parse_key, path_key};

mod frozen;
mod fuzzy;
mod grep;
mod leave;
mod lists;
mod presave;
mod walk;
mod watch;
pub mod windows;
use frozen::Frozen;
use leave::Leaving;
use presave::Saving;
use watch::Watches;
use windows::{Shown, Windows};

// what the prelude calls the init.lua of a plugin
const INIT: &str = "init";

const DATA_DIR: &str = "data";                                // in the config folder: what plugins keep, not in their own folders, which an update replaces
const DISABLED_FILE: &str = "disabled-plugins.txt";          // in the config folder, a name on each line

// The commands of Jot itself, which a plugin cannot take (the tests compare it with Jot::run).
pub const BUILT_IN: &[&str] = &[
	"mode", "pwd", "term", "terminal", "kill", "def", "definition", "gd", "hover", "fmt", "format", "diag", "dn", "dp", "lsp", "complete",
	"rename", "rn", "action", "ca",
	"match", "set", "tutor", "help", "follow", "back", "syntax", "r", "map", "unmap", "mapclear", "color", "source", "theme", "plugin",
	"plugins", "w", "wq", "wa", "wqa", "xa", "qa", "recover", "ls", "buffers", "files", "b", "buffer", "bn", "bnext", "bp", "bprevious",
	"bN", "bd", "bdelete", "e", "cd", "noh", "nohlsearch", "comment", "gc", "moveup", "mu", "movedown", "md", "q",
];

struct Plugin {
	name: String,
	loaded: bool,
	error: Option<String>,       // the last one
}

struct Question {
	n: i64,
	text: String,
	answer: String,              // what the command bar starts out with
}

// a function of jot.on
struct Handler {
	n: i64,
	event: String,
	owner: String,
	file: String,                // the configuration file that set it up, which does so again when it is sourced again
}

const EVENTS: [&str; 9] = ["open", "presave", "save", "enter", "leave", "close", "dirchanged", "resize", "quit"];

// something that happened to a buffer with a file, for jot.on; or `path` is the new working folder; or Jot has another size
struct Event {
	what: &'static str,
	id: u64,
	path: String,
	chain: String,               // the functions of jot.on that caused it, see `task` in the prelude
}

// a program that has ended, and its exit code (-1: it was stopped)
type Done = (i64, i32);

pub struct Plugins {
	list: Vec<Plugin>,
	done: Vec<String>,                       // the plugins that settings.lua has named, or a plugin it named, while it runs
	elsewhere: Vec<(String, PathBuf)>,       // the plugins that are not in the plugins folder, and where they are
	loading: Vec<String>,                    // the plugin whose init.lua runs, and those that led to it
	commands: Vec<(String, String)>,         // the command and its plugin
	load_error: Option<String>,              // the first error since settings.lua started
	tx: mpsc::Sender<Done>,
	rx: mpsc::Receiver<Done>,
	running: Vec<Running>,
	finished: Vec<Done>,                     // not reported yet
	frozen: Option<Frozen>,
	after_thaw: Vec<i64>,                    // calls that go on when Jot does
	saving: Option<Saving>,
	leaving: Option<Leaving>,
	quit_told: bool,
	handlers: Vec<Handler>,
	events: VecDeque<Event>,                 // not reported yet
	pub closed: Vec<crate::Doc>,             // buffers that are gone, until the functions for "close" have read them
	calls: VecDeque<(i64, String, String, String)>,      // functions of jot.on to run: number, buffer, its file, chain
	chain: String,                           // for the events that happen now
	entered: (u64, String),                  // the buffer that "enter" was last reported for, and its file
	folder: Option<String>,                  // the working folder that "dirchanged" was last reported for
	pub windows: Windows,
	reader: Disk,                            // reads the files of w:file
	shown_tx: mpsc::Sender<Shown>,
	shown_rx: mpsc::Receiver<Shown>,
	watches: Watches,                        // jot.watch
	sleeping: Vec<(i64, Instant)>,
	questions: VecDeque<Question>,           // not asked yet
	asking: Option<Question>,                // in the command bar now
	answers: Vec<(i64, Option<String>)>,
	candidates: Option<(String, String)>,    // what `complete` has just given: "dir", "file", or "list" and the texts; "popup " in front: not in the status bar
	in_popup: bool,                          // it had that
	pub popup: Option<(String, Vec<String>)>,        // for the list over the text, which the window opens: what stays in front, and the texts
	pub copied: Option<String>,              // jot.copy: for the clipboard, which the window can write to
	pub note: Option<String>,                    // what a plugin had to say while a command was being typed
}

impl Default for Plugins {
	fn default() -> Self {
		let (tx, rx) = mpsc::channel();
		let (shown_tx, shown_rx) = mpsc::channel();
		Self {
			reader: Disk::default(), shown_tx, shown_rx,
			list: Vec::new(), done: Vec::new(), elsewhere: Vec::new(), loading: Vec::new(), commands: Vec::new(), load_error: None, tx, rx, running: Vec::new(), finished: Vec::new(), frozen: None, after_thaw: Vec::new(), saving: None, leaving: None, folder: None, quit_told: false, handlers: Vec::new(),
			events: VecDeque::new(), closed: Vec::new(), calls: VecDeque::new(), chain: ",".to_owned(), entered: (0, String::new()), windows: Windows::default(), watches: Watches::default(), sleeping: Vec::new(),
			questions: VecDeque::new(), asking: None, answers: Vec::new(), candidates: None, in_popup: false, popup: None, copied: None, note: None,
		}
	}
}

impl Plugins {
	pub fn has_command(&self, name: &str) -> bool {
		self.commands.iter().any(|c| c.0 == name)
	}

	pub fn names(&self) -> impl Iterator<Item = &str> {
		self.list.iter().map(|p| p.name.as_str())
	}

	// a configuration file is about to run (again)
	pub fn forget_file(&mut self, file: &str) {
		self.handlers.retain(|h| !h.owner.is_empty() || h.file != file);
	}
}

// where the last word of a line starts
fn last_word(line: &str) -> usize {
	line.trim_end_matches(|c: char| !c.is_whitespace()).len()
}

// a \0 in front: it is what was asked for, not an error
fn give(r: Result<String, String>) -> Option<String> {
	Some(r.map_or_else(|e| e, |text| format!("\0{text}")))
}

// the end may not come before the start
fn range(b: &Buffer, n: &[usize]) -> Result<Range<usize>, String> {
	let (from, to) = (position(b, n[0], n[1]), position(b, n[2], n[3]));
	if from <= to { Ok(from..to) } else { Err("the end is in front of the start".to_owned()) }
}

// what jot.buf tells about a text; None: `what` is something that changes it
fn read_buf(ed: &Editor, what: &str, n: &[usize]) -> Result<Option<String>, String> {
	let b = &ed.buf;
	Ok(Some(match what {
		"count" => b.len_lines().to_string(),
		"lines" => {
			let to = n[n.len() - 1].min(b.len_lines());
			(n[0] - 1..to).map(|l| b.line_text(l)).collect::<Vec<_>>().join("\n")
		}
		"text" => {
			let r = if n.is_empty() { 0..b.len_chars() } else { range(b, n)? };
			b.slice_string(r.start, r.end).replace("\r\n", "\n")
		}
		"caret" => line_col(b, ed.caret),
		"selection" if ed.anchor == ed.caret => String::new(),
		"selection" => format!("{} {}", line_col(b, ed.anchor.min(ed.caret)), line_col(b, ed.anchor.max(ed.caret))),
		_ => return Ok(None),
	}))
}

// what jot.buf changes: the chars that go, and what comes there
fn buf_edit(ed: &Editor, what: &str, n: &[usize], text: &str) -> Result<(Range<usize>, String), String> {
	let b = &ed.buf;
	if b.read_only() {
		return Err("this file is still being read".to_owned());
	}
	let count = b.len_lines();
	let too_far = || format!("the buffer has only {count} lines");
	if n.first().is_some_and(|&l| l > count + (what == "set_lines") as usize) || what == "replace" && n[2] > count {
		return Err(too_far());
	}
	match what {
		"insert" => Ok((ed.anchor.min(ed.caret)..ed.anchor.max(ed.caret), text.to_owned())),
		"replace" => Ok((range(b, n)?, text.to_owned())),
		"set_lines" => {
			// lines a up to (not including) z; counted from 0
			let (a, z, new) = (n[0] - 1, n[1] - 1, n[2]);
			if z < a {
				return Err("the end is in front of the start".to_owned());
			}
			if z > count {
				return Err(too_far());
			}
			Ok(match (z > a, new > 0) {
				(true, true) => (b.line_to_char(a)..b.line_end(z - 1), text.to_owned()),
				(false, true) if a == count => (b.len_chars()..b.len_chars(), format!("\n{text}")),
				(false, true) => (b.line_to_char(a)..b.line_to_char(a), format!("{text}\n")),
				// lines go with a line ending: their own, or for the last ones the one in front of them
				(_, false) if z < count => (b.line_to_char(a)..b.line_to_char(z), String::new()),
				(_, false) => (if a == 0 { 0 } else { b.line_end(a - 1) }..b.len_chars(), String::new()),
			})
		}
		other => unreachable!("prelude.lua asked for buf {other}"),
	}
}

// The position of a line and a column that count from 1, the column in bytes. Clamped to the text.
fn position(b: &Buffer, line: usize, col: usize) -> usize {
	let line = line.min(b.len_lines()) - 1;
	let text = b.line_text(line);
	let mut byte = (col - 1).min(text.len());
	while !text.is_char_boundary(byte) {
		byte -= 1;
	}
	b.idx_at(line, text[..byte].chars().count())
}

fn line_col(b: &Buffer, idx: usize) -> String {
	let (line, col) = b.line_col(idx);
	let bytes: usize = b.line_text(line).chars().take(col).map(char::len_utf8).sum();
	format!("{} {}", line + 1, bytes + 1)
}

fn read_lua(path: &Path) -> Result<String, String> {
	std::fs::read_to_string(path).map(|t| t.trim_start_matches('\u{feff}').to_owned()).map_err(|e| format!("cannot open {}: {e}", path.display()))
}

// "<function 3>" is what the list of shortcuts holds for a function that jot.map was given
pub fn function_key(text: &str) -> Option<i64> {
	text.strip_prefix("<function ")?.strip_suffix('>')?.parse().ok()
}

// what a program has written so far
#[derive(Clone, Default)]
struct Output(Arc<Mutex<Vec<u8>>>);

impl Output {
	fn text(&self) -> String {
		String::from_utf8_lossy(&self.0.lock().unwrap()).replace("\r\n", "\n")
	}

	// all of a pipe; too much of it stops the program
	fn read(&self, mut pipe: impl Read, child: &Mutex<Child>) {
		let mut part = vec![0; 1 << 16];
		while let Ok(n @ 1..) = pipe.read(&mut part) {
			let mut all = self.0.lock().unwrap();
			all.extend_from_slice(&part[..n]);
			if all.len() as u64 >= SHELL_MAX {
				all.truncate(SHELL_MAX as usize);
				all.extend_from_slice(b"\n[cut, there was too much]");
				let _ = child.lock().unwrap().kill();
				return;
			}
		}
	}
}

// a program of jot.run
struct Running {
	n: i64,
	child: Arc<Mutex<Child>>,
	out: Output,
	err: Output,
}

impl Running {
	fn kill(&self) {
		let _ = self.child.lock().unwrap().kill();
	}
}

impl Jot {
	// ---------------------------------------------------------------- loading

	// jot.plugin("git"): only what settings.lua names runs, and what such a plugin names (`asked_by`). A plugin that fails is
	// reported when the files are done, and does not stop settings.lua. When no file runs, the plugin that asks gets the error.
	// `folder` is where it is, "" for the plugins folder.
	fn load_plugin(&mut self, name: &str, folder: &str, asked_by: &str) -> Option<String> {
		let settings = path_key(&self.config_dir.join(SETTINGS_FILE));
		if asked_by.is_empty() && (self.source_stack.len() != 1 || path_key(&self.source_stack[0]) != settings) {
			return Some(format!("plugins are named in {SETTINGS_FILE} or by a plugin, nowhere else"));
		}
		if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\', ':']) {
			return Some(format!("'{name}' is not the name of a folder in {PLUGINS_DIR_NAME}"));
		}
		let name = &self.plugin_folder(name).unwrap_or_else(|| name.to_owned());
		if self.plugins.loading.contains(name) {
			return Some(format!("{name} is being loaded already"));
		}
		self.plugins.elsewhere.retain(|p| p.0 != *name);
		if !folder.is_empty() {
			let folder = self.resolve(folder);
			self.plugins.elsewhere.push((name.clone(), folder));
		}
		self.plugins.done.push(name.to_owned());
		let later = !self.source_stack.is_empty();
		if self.disabled_plugins().contains(name) {
			self.disable_now(name);
			return (!later).then(|| format!("{name} is disabled (:plugin {name} enable)"));
		}
		self.load_now(name);
		if later { None } else { self.plugins.load_error.take().map(|e| e.trim_start_matches("E: ").to_owned()) }
	}

	// settings.lua is done: what it does not name any more stops
	pub fn forget_other_plugins(&mut self) {
		let done = std::mem::take(&mut self.plugins.done);
		let gone: Vec<String> = self.plugins.names().filter(|n| !done.iter().any(|d| d == n)).map(str::to_owned).collect();
		for name in gone {
			self.forget_plugin(&name);
		}
	}

	// a file is sourced, not by another one
	pub fn sourcing(&mut self) {
		self.lua_error(("sourcing",));
	}

	pub fn settings_start(&mut self) {
		self.plugins.done.clear();
		self.plugins.elsewhere.clear();
		self.plugins.close_kept("");        // those of the configuration files: what opened them is gone
		self.lua_error(("settings",));
	}

	fn disable_now(&mut self, name: &str) {
		self.forget_plugin(name);
		self.plugins.list.push(Plugin { name: name.to_owned(), loaded: false, error: None });
	}

	// where the files of a plugin are
	fn plugin_dir(&self, name: &str) -> PathBuf {
		let elsewhere = self.plugins.elsewhere.iter().find(|p| p.0 == name).map(|p| p.1.clone());
		elsewhere.unwrap_or_else(|| self.config_dir.join(PLUGINS_DIR_NAME).join(name))
	}

	// the folders in plugins that are one, and those that are elsewhere
	fn plugin_folders(&self) -> Vec<String> {
		let dir = std::fs::read_dir(self.config_dir.join(PLUGINS_DIR_NAME)).into_iter().flatten();
		let mut names: Vec<String> = dir.flatten().filter(|e| e.path().join(format!("{INIT}.lua")).is_file())
			.filter_map(|e| e.file_name().into_string().ok()).filter(|n| !n.starts_with('.')).collect();
		names.extend(self.plugins.elsewhere.iter().filter(|p| p.1.join(format!("{INIT}.lua")).is_file()).map(|p| p.0.clone()));
		names.sort();
		names.dedup();
		names
	}

	// that folder as it is written on the disk: Windows finds it in any case, and it has to stay one plugin
	fn plugin_folder(&self, name: &str) -> Option<String> {
		self.plugin_folders().into_iter().find(|n| path_key(Path::new(n)) == path_key(Path::new(name)))
	}

	// read each time: another Jot may have changed it
	fn disabled_plugins(&self) -> Vec<String> {
		let text = std::fs::read_to_string(self.config_dir.join(DISABLED_FILE)).unwrap_or_default();
		text.trim_start_matches('\u{feff}').lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'))
			.map(|l| self.plugin_folder(l).unwrap_or_else(|| l.to_owned())).collect()
	}

	fn load_now(&mut self, name: &str) {
		self.forget_plugin(name);
		let folder = self.plugin_dir(name);
		let result = match self.plugin_file(name, INIT) {
			Err(_) if !folder.is_dir() => Some(format!("there is no folder {}", folder.display())),
			Err(_) if !folder.join(format!("{INIT}.lua")).exists() => Some(format!("there is no {INIT}.lua in {}", folder.display())),
			Ok(text) => {
				self.plugins.loading.push(name.to_owned());
				let failed = self.lua_error(("load", name, text)).map(|(_, e)| e);
				self.plugins.loading.pop();
				failed
			}
			Err(e) => Some(e),
		};
		if result.is_some() {
			self.forget_plugin(name);            // half a plugin is worse than none
		}
		self.plugins.list.push(Plugin { name: name.to_owned(), loaded: result.is_none(), error: None });
		if let Some(e) = result {
			let e = self.plugin_failed(name, &e);
			self.plugins.load_error.get_or_insert(e);
		}
	}

	fn help_file(&self, name: &str) -> PathBuf {
		self.plugin_dir(name).join("doc").join(format!("{name}.txt"))
	}

	// the name of a plugin as its folder has it, and its help page; one that is disabled has it too
	pub fn plugin_help(&self, name: &str) -> Result<(String, String), String> {
		let name = self.plugin_folder(name).ok_or_else(|| format!("there is no plugin {name} (:plugin lists them, :help alone is the help of Jot)"))?;
		let path = self.help_file(&name);
		match std::fs::read_to_string(&path) {
			Ok(t) => Ok((name, t.trim_start_matches('\u{feff}').to_owned())),
			Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!("the plugin {name} has no help page (doc/{name}.txt in its folder)")),
			Err(e) => Err(format!("cannot open {}: {e}", path.display())),
		}
	}

	pub fn plugins_with_help(&self) -> Vec<String> {
		self.plugin_folders().into_iter().filter(|n| self.help_file(n).is_file()).collect()
	}

	fn plugin_file(&self, name: &str, file: &str) -> Result<String, String> {
		read_lua(&self.plugin_dir(name).join(format!("{file}.lua")))
	}

	// require("utils") in a configuration file
	fn own_file(&self, name: &str) -> Result<String, String> {
		let path = self.config_dir.join(format!("{name}.lua"));
		if !path.exists() {
			return Err(format!("there is no {name}.lua next to {SETTINGS_FILE}, and no plugin {name} that is loaded by now"));
		}
		read_lua(&path)
	}

	fn forget_plugin(&mut self, name: &str) {
		self.lua_error(("forget", name));
		self.plugins.close_kept(name);
		self.plugins.commands.retain(|c| c.1 != name);
		self.plugins.handlers.retain(|h| h.owner != name);
		self.plugins.list.retain(|p| p.name != name);
	}

	// settings.lua is done: what went wrong takes the place of "Sourced"
	pub fn plugins_loaded(&mut self) {
		if let Some(e) = self.plugins.load_error.take().filter(|_| !self.cmd.starts_with("E:")) {
			self.cmd = e;
		}
	}

	// jot.theme and :theme
	pub fn theme(&mut self, path: &std::path::Path) {
		let Ok(text) = std::fs::read_to_string(path) else { return self.error_log(Error::CannotOpen(path.display().to_string())) };
		let text = text.trim_start_matches('\u{feff}');
		match self.lua_error(("theme", file_name_of(path), text)) {
			Some((_, e)) => self.cmd = format!("E: {e}"),
			None => self.message_log(Message::Sourced(path.display().to_string())),
		}
	}

	// ---------------------------------------------------------------- calling Lua

	fn lua_error(&mut self, args: impl IntoLuaMulti) -> Option<(String, String)> {
		let lua = self.lua.clone();             // a handle to the same Lua
		config::call(&lua, &mut |what, a, b| self.host(what, a, b), args)
	}

	// Runs or goes on with a command, a shortcut, ... An error ends that call and is shown.
	pub fn call_lua(&mut self, args: impl IntoLuaMulti) {
		self.run_lua(args);
		self.next_question();
	}

	fn run_lua(&mut self, args: impl IntoLuaMulti) {
		if let Some((owner, e)) = self.lua_error(args) {
			let typed = self.typed();
			self.cmd = self.plugin_failed(&owner, &e);
			self.keep_typed(typed);
		}
	}

	// keeps the error for :plugin, and says whose it is unless it does so itself
	fn plugin_failed(&mut self, owner: &str, e: &str) -> String {
		let text = if owner.is_empty() || e.starts_with(&format!("{owner}/")) { format!("E: {e}") } else { format!("E: {owner}: {e}") };
		if let Some(p) = self.plugins.list.iter_mut().find(|p| p.name == owner) {
			p.error = Some(text["E: ".len()..].to_owned());
		}
		text
	}

	// Goes on with a call that has waited. If a command or an answer is being typed by now, that stays as it is, and what
	// the call has to say is shown afterwards.
	fn go_on_with(&mut self, args: impl IntoLuaMulti) {
		if self.mode != Mode::Command {
			return self.call_lua(args);
		}
		self.run_behind_bar(args);
	}

	// what is in the command bar stays there
	fn run_behind_bar(&mut self, args: impl IntoLuaMulti) {
		let mode = self.mode;
		let (typed, asking, inc, preview) = (std::mem::take(&mut self.cmd), self.plugins.asking.take(), self.inc.take(), self.preview_re.take());
		self.run_lua(args);
		// a question that it asked waits for its turn (next_question), so what is in the bar now is a message
		let said = std::mem::replace(&mut self.cmd, typed);
		(self.mode, self.plugins.asking, self.inc, self.preview_re) = (mode, asking, inc, preview);
		if !said.is_empty() {
			self.plugins.note = Some(said);
		}
	}

	// called every frame
	pub fn poll_plugins(&mut self) {
		let now = Instant::now();
		while let Ok(done) = self.plugins.rx.try_recv() {
			self.plugins.finished.push(done);
		}
		self.poll_shown();
		// one after the other: each of them can freeze Jot, and then the rest has to wait for that
		loop {
			if !self.thaw() {
				return;
			}
			if self.frozen() {
				continue;
			}
			if self.plugins.saving.is_some() {
				self.go_on_saving();
				continue;
			}
			self.note_entered();
			let p = &mut self.plugins;
			if let Some(n) = p.after_thaw.pop() {              // the last one first: it is inside of the others
				self.go_on_with(("done", n));
			} else if p.leaving.is_some() {
				self.go_on_leaving();
			} else if let Some((n, id, path, chain)) = p.calls.pop_front() {
				self.go_on_with(("event", n, id, path, chain));
			} else if !p.events.is_empty() {
				self.next_event();
			} else if !p.answers.is_empty() {
				let (n, text) = p.answers.remove(0);
				self.go_on_with(("done", n, text));
			} else if !p.finished.is_empty() {
				let (n, code) = p.finished.remove(0);
				self.program_done(n, code);
			} else if let Some(i) = p.sleeping.iter().position(|s| s.1 < now) {
				let (n, _) = p.sleeping.remove(i);
				self.go_on_with(("done", n));
			} else if let Some(n) = p.watches.next() {
				self.go_on_with(("watched", n));
			} else if !self.report_window_event() {
				self.plugins.closed.clear();
				break;
			}
		}
		if let Some(next) = self.plugins.sleeping.iter().map(|s| s.1).min() {
			self.wake.after(next.saturating_duration_since(now).max(Duration::from_millis(1)));
		}
		self.next_question();
		if self.mode == Mode::Edit && let Some(note) = self.plugins.note.take() {
			self.cmd = if self.cmd.is_empty() { note } else { format!("{} | {note}", self.cmd) };
		}
	}

	// ---------------------------------------------------------------- jot.on

	// the file of a buffer; None for a folder, a terminal, the tutor, a help page, [Output] and what has no name yet
	fn doc_file(&self, i: usize) -> Option<String> {
		let f = self.doc_path(i);
		(self.doc_full(i).is_none() && f != NO_NAME && !is_page(&f) && !f.is_empty() && !f.ends_with('/')).then_some(f)
	}

	// Something happened to buffer `i`. The next frame reports it, so never in the middle of what Jot is doing.
	pub fn event(&mut self, what: &'static str, i: usize) {
		if let Some(path) = self.doc_file(i) {
			self.plugins.events.push_back(Event { what, id: self.doc_id(i), path, chain: self.plugins.chain.clone() });
			self.wake.now();
		}
	}

	// "enter" compares: a command like :wa goes through all buffers and comes back, which is nobody's business
	fn note_entered(&mut self) {
		if self.plugins.folder.as_ref() != Some(&self.work_dir) {
			let first = self.plugins.folder.replace(self.work_dir.clone()).is_none();      // the one that Jot starts in
			if !first {
				self.plugins.events.push_back(Event { what: "dirchanged", id: 0, path: self.work_dir.clone(), chain: self.plugins.chain.clone() });
				self.wake.now();
			}
		}
		if self.plugins.leaving.is_some() {
			return;
		}
		let now = (self.edit_id, self.doc_file(self.cur).unwrap_or_default());
		if now != self.plugins.entered {
			let old = std::mem::replace(&mut self.plugins.entered, now);
			// one that is closed has had its "close"
			if old.0 != self.edit_id && let Some(i) = (0..self.docs.len()).find(|&i| self.doc_id(i) == old.0) {
				self.event("leave", i);
			}
			self.event("enter", self.cur);
		}
	}

	// `f` does something for a plugin that was itself started by the functions in `chain`
	pub fn caused_by<R>(&mut self, chain: &str, f: impl FnOnce(&mut Self) -> R) -> R {
		self.note_entered();
		let before = self.plugins.chain.clone();
		if !chain.is_empty() {
			self.plugins.chain = chain.to_owned();
		}
		let r = f(self);
		self.note_entered();
		self.plugins.chain = before;
		r
	}

	// the functions that are to hear of the oldest event
	fn next_event(&mut self) {
		if let Some(e) = self.plugins.events.pop_front() {
			let known = |h: &&Handler| h.event == e.what && !e.chain.contains(&format!(",{},", h.n));
			let numbers: Vec<i64> = self.plugins.handlers.iter().filter(known).map(|h| h.n).collect();
			if e.what == "leave" {
				return self.leave(e, numbers.into());
			}
			self.plugins.calls.extend(numbers.into_iter().map(|n| (n, e.id.to_string(), e.path.clone(), e.chain.clone())));
		}
	}

	// ---------------------------------------------------------------- jot.buf

	// `what` is "count", "lines", ...; the numbers have been checked by the prelude: there are enough of them, from 1
	fn buf_host(&mut self, what: &str, a: &str, text: &str) -> Result<String, String> {
		let (id, n) = a.split_once('\0').expect("the prelude sends a buffer");
		let n: Vec<usize> = n.split_whitespace().map(|d| d.parse().unwrap_or(usize::MAX)).collect();
		let i = (0..self.docs.len()).find(|&i| self.doc_id(i).to_string() == id);
		let closed = self.plugins.closed.iter().find(|d| d.id.to_string() == id);
		let ed = match i {
			Some(i) if i == self.cur => &self.ed,
			Some(i) => &self.docs[i].as_ref().expect("only the current one is out").ed,
			None => &closed.ok_or("this buffer is closed")?.ed,
		};
		match what {
			"name" => return Ok(i.map_or_else(|| closed.map_or_else(String::new, |d| file_name_of(Path::new(&d.filename))), |i| self.doc_name(i))),
			"changed" => return Ok(if i.is_some_and(|i| self.doc_dirty(i)) { "yes" } else { "" }.to_owned()),
			_ => if let Some(answer) = read_buf(ed, what, &n)? {
				return Ok(answer);
			}
		}
		let i = i.ok_or("this buffer is closed")?;           // from here on it is changed
		match what {
			"switch" => self.caused_by(text, |j| j.switch_to(i)),
			"go" => {
				let idx = position(&ed.buf, n[0], n[1]);
				if i == self.cur { &mut self.ed } else { &mut self.docs[i].as_mut().expect("as above").ed }.jump_to(idx);
			}
			_ => {
				if self.doc_full(i).is_some() || self.doc_path(i).ends_with('/') || self.output_index() == Some(i) {
					return Err("this buffer cannot be changed".to_owned());
				}
				let (at, text) = buf_edit(ed, what, &n, text)?;
				self.edit_doc(i, at, &text, what == "insert");
			}
		}
		Ok(String::new())
	}

	// One undo step. A buffer that is not the current one is that for a moment, without what a real switch does.
	fn edit_doc(&mut self, i: usize, at: Range<usize>, text: &str, caret_after: bool) {
		let (cur, stale, ls) = (self.cur, self.swap_stale, self.show_ls);
		if i != cur {
			self.put_aside(i);
		} else {
			self.cancel_search();                // its positions belong to the old text
		}
		let ed = &mut self.ed;
		ed.readonly = false;                     // a frame sets it, and this buffer may not have seen one yet
		let text = ed.fit_newlines(text);
		let end = at.start + ed.buf.units(&text);
		if ed.apply_edits(vec![(at.start, at.end, text)]) {
			self.dirty = true;
			self.swap_stale = true;
		}
		if caret_after {
			(self.ed.caret, self.ed.anchor) = (end, end);
		}
		self.ed.changed = false;                 // noted here, and a :w may follow before the next frame
		if i != cur {
			if self.swap_stale && !is_page(&self.filename) {
				self.write_swap();
			}
			self.put_aside(cur);
			(self.swap_stale, self.show_ls) = (stale, ls);
		}
	}

	// make `i` the current buffer, and nothing else
	fn put_aside(&mut self, i: usize) {
		let old = self.take_current();
		self.docs[self.cur] = Some(old);
		let d = self.docs[i].take().expect("a buffer that is not the current one");
		self.put_current(d);
		self.cur = i;
	}

	// ---------------------------------------------------------------- jot.read, jot.list

	fn read_file(&self, path: &str) -> Result<String, String> {
		let path = self.resolve(path);
		let fail = |e: io::Error| format!("cannot read {}: {e}", path.display());
		let mut bytes = Vec::new();
		std::fs::File::open(&path).and_then(|f| f.take(SHELL_MAX + 1).read_to_end(&mut bytes)).map_err(fail)?;
		if bytes.len() as u64 > SHELL_MAX {
			return Err(format!("{} is too large, over {} MB", path.display(), SHELL_MAX >> 20));
		}
		String::from_utf8(bytes).map_err(|_| format!("{} is not text (UTF-8)", path.display()))
	}

	fn list_folder(&self, path: &str) -> Result<String, String> {
		let path = self.resolve(path);
		let entries = std::fs::read_dir(&path).map_err(|e| format!("cannot list {}: {e}", path.display()))?;
		let mut names: Vec<String> = entries.flatten().map(|e| {
			// the folder says already what most of them are; to ask for each one takes long in a large folder on Windows
			let folder = e.file_type().is_ok_and(|t| if t.is_symlink() { e.path().is_dir() } else { t.is_dir() });
			format!("{}{}", e.file_name().to_string_lossy(), if folder { "/" } else { "" })
		}).collect();
		names.sort_by_cached_key(|n| (n.to_lowercase(), n.clone()));
		Ok(names.join("\0"))
	}

	// ---------------------------------------------------------------- jot.ask

	// what the command bar asks, if it does
	pub fn question(&self) -> Option<&str> {
		self.plugins.asking.as_ref().map(|q| q.text.as_str())
	}

	pub fn answer(&mut self, text: Option<String>) {
		if let Some(q) = self.plugins.asking.take() {
			self.plugins.answers.push((q.n, text));
			self.wake.now();
		}
	}

	// Tab in an answer, or behind a command of a plugin: what stays in front, and all that can come after it, also
	// what does not fit. A path is all that was typed, as in :e; other texts are its last word, but in an answer all of
	// it. None: something else is typed there.
	fn plugin_completion(&mut self) -> Option<(String, Vec<String>)> {
		let cmd = self.cmd.clone();
		let at = if self.question().is_some() { 0 } else { cmd.find(' ')? + 1 };
		let (head, line) = cmd.split_at(at);
		if at > 0 && !self.plugins.has_command(head.trim_start_matches(':').trim_end()) {
			return None;
		}
		Some(self.ask_candidates(head, line).unwrap_or_default())
	}

	// the same as build_hits; false: it is not about a plugin
	pub fn plugin_hits_here(&mut self) -> bool {
		let Some((head, mut texts)) = self.plugin_completion() else { return false };
		if self.plugins.in_popup {
			self.plugins.popup = Some((head, texts));
			return true;
		}
		let typed = self.cmd[head.len()..].to_lowercase();
		texts.retain(|t| t.to_lowercase().starts_with(&typed));
		(self.head, self.hits) = (head, texts);
		true
	}

	// `head` is the command with its space, `line` what comes after it
	fn ask_candidates(&mut self, head: &str, line: &str) -> Option<(String, Vec<String>)> {
		let (before, word) = line.split_at(if head.is_empty() { 0 } else { last_word(line) });
		(self.plugins.candidates, self.plugins.in_popup) = (None, false);
		match self.plugins.asking.as_ref().map(|q| q.n) {
			Some(n) => self.run_behind_bar(("complete", n, word, line)),
			None => self.run_behind_bar(("complete", head.trim_start_matches(':').trim_end(), word, line)),
		}
		self.given_candidates(head, before, line)
	}

	// Ctrl+Space in a window with `complete`: the list for what is in front of the caret. In a box that is its line, and
	// of a text that is not a path only the last word.
	pub fn complete_window(&mut self, id: u64) {
		let Some(w) = self.plugins.window(id) else { return };
		let start = w.ed.buf.line_to_char(w.ed.buf.line_col(w.ed.caret).0);
		let line = w.ed.buf.slice_string(start, w.ed.caret);
		let (before, word) = line.split_at(if w.multiline { last_word(&line) } else { 0 });
		self.plugins.candidates = None;
		self.run_lua(("complete_window", id.to_string(), word, line.as_str()));
		let Some((head, texts)) = self.given_candidates("", before, &line) else { return };
		let Some(w) = self.plugins.window(id) else { return };
		w.ed.popup_colors = self.theme.popup;
		w.ed.open_texts(texts, start + head.chars().count());
	}

	// What `complete` has given. `before` is the part of `line` that stays when it is not a path.
	fn given_candidates(&mut self, head: &str, before: &str, line: &str) -> Option<(String, Vec<String>)> {
		let (kind, texts) = self.plugins.candidates.take()?;
		let kind = kind.strip_prefix("popup ").inspect(|_| self.plugins.in_popup = true).unwrap_or(&kind);
		if kind != "list" {
			return self.path_hits(head, line, kind == "dir");
		}
		let one_line = texts.replace(['\n', '\r'], " ");
		let hits = one_line.split('\0').filter(|t| !t.is_empty()).map(str::to_owned).collect();
		Some((format!("{head}{before}"), hits))
	}

	// one at a time, and never over a command that is being typed
	fn next_question(&mut self) {
		if self.mode == Mode::Edit && let Some(q) = self.plugins.questions.pop_front() {
			self.set_mode(Mode::Command);
			self.cmd = q.answer.clone();
			self.plugins.asking = Some(q);
		}
	}

	// ---------------------------------------------------------------- what plugins ask for

	pub fn plugin_host(&mut self, what: &str, a: &str, b: &str) -> Option<String> {
		if let Some(answer) = self.plugin_query(what, a, b) {
			return give(answer);
		}
		match what {
			"write" => {
				let path = self.resolve(a);
				return std::fs::write(&path, b).err().map(|e| format!("cannot write {}: {e}", path.display()));
			}
			"create" | "rename" | "delete" => return self.change_file(what, a, b).err(),
			"relist" => self.list_again(a, b),
			"plugin" => {
				let (name, folder) = a.split_once('\0').expect("the prelude sends a folder");
				return self.load_plugin(name, folder, b);
			}
			"module" => return self.load_module(a, b),
			"command" => return self.add_command(a, b).err(),
			"candidates" => self.plugins.candidates = Some((a.to_owned(), b.to_owned())),
			"print" => {
				let typed = self.typed();
				self.cmd = a.to_owned();
				self.keep_typed(typed);
			}
			"copy" => self.plugins.copied = Some(a.to_owned()),
			"show" => {
				self.panel.focus = false;
				self.open_output(a);
				self.ed.append(&format!("{}\n", b.trim_end()));
				self.cmd.clear();
			}
			"unwatch" => self.plugins.watches.remove(a.parse().unwrap_or(0)),
			"stop" => self.stop_waiting(a.parse().unwrap_or(0)),
			_ => return self.numbered_host(what, a, b),
		}
		None
	}

	// the questions that have an answer; None: it is something to do
	fn plugin_query(&mut self, what: &str, a: &str, b: &str) -> Option<Result<String, String>> {
		if let Some(what) = what.strip_prefix("buf ") {
			return Some(self.buf_host(what, a, b));
		}
		if let Some(what) = what.strip_prefix("win ") {
			return Some(self.window_host(what, a, b));
		}
		if let Some(what) = what.strip_prefix("list ") {
			return Some(self.list_host(what, a, b));
		}
		Some(match what {
			"option" => self.option(a).ok_or_else(|| format!("there is no option '{a}'")),
			"color of" => self.color_of(a).ok_or_else(|| format!("there is no color '{a}'")),
			"size" => Ok(format!("{} {}", self.plugins.size().0, self.plugins.size().1)),
			"buf" => Ok(format!("{} {}", self.edit_id, self.doc_file(self.cur).unwrap_or_default())),
			"bufs" => Ok((0..self.docs.len()).map(|i| format!("{}\0{}\0", self.doc_id(i), self.doc_file(i).unwrap_or_default())).collect()),
			"keymap" => {
				let key = parse_key(a);
				if key.is_none() && !b.is_empty() {
					return Some(Err(format!("'{a}' is not a key, write it like ctrl+s, alt+shift+f, f5 or ctrl+k a")));
				}
				let wanted = self.keymap.iter().filter(|k| key.as_ref().is_none_or(|key| k.0 == *key));
				Ok(wanted.map(|(k, text)| format!("{}\0{text}\0", key_label(k))).collect())
			}
			"cwd" => Ok(self.work_dir.clone()),
			"data" => {                          // `a` is the plugin, "" for a configuration file
				let path = self.config_dir.join(DATA_DIR).join(a);
				let made = std::fs::create_dir_all(&path).map_err(|e| format!("cannot create {}: {e}", path.display()));
				made.map(|()| path.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_owned())
			}
			"read" => self.read_file(a),
			"list" => self.list_folder(a),
			"file exists" => Ok(if self.resolve(a).is_file() { "yes" } else { "" }.to_owned()),
			"frozen" => Ok(if self.frozen() { "yes" } else { "" }.to_owned()),
			_ => return None,
		})
	}

	// What goes on with some code later. Its number is in front of `a`.
	fn numbered_host(&mut self, what: &str, a: &str, b: &str) -> Option<String> {
		let (n, rest) = a.split_once('\0').and_then(|(n, rest)| Some((n.parse::<i64>().ok()?, rest))).expect("the prelude sends a number");
		match what {
			"wait" => return self.wait_for_windows(n, rest),
			"watch" => {
				let path = self.resolve(rest);
				self.plugins.watches.add(n, path, &self.wake);
			}
			"on" => {
				if !EVENTS.contains(&rest) {
					return Some(format!("there is no event '{rest}', only {}", EVENTS.join(", ")));
				}
				let file = self.source_stack.last().map(|p| path_key(p)).unwrap_or_default();
				self.plugins.handlers.push(Handler { n, event: rest.to_owned(), owner: b.to_owned(), file });
			}
			"after thaw" => self.plugins.after_thaw.push(n),
			"ask" => {
				let one_line = |s: &str| s.replace(['\n', '\r'], " ");
				self.plugins.questions.push_back(Question { n, text: one_line(rest), answer: one_line(b) });
			}
			"sleep" => {
				self.plugins.sleeping.push((n, Instant::now() + Duration::from_secs_f64(rest.parse().unwrap_or(0.0))));
				self.wake.now();             // a frame sets the alarm
			}
			"run" | "run and wait" | "run and block" => return self.run_for_plugin(what, n, rest, b),
			other => unreachable!("prelude.lua asked for {other}"),
		}
		None
	}

	// nobody waits for the code with this number any more
	fn stop_waiting(&mut self, n: i64) {
		self.plugins.sleeping.retain(|s| s.0 != n);
		self.plugins.questions.retain(|q| q.n != n);
		self.plugins.after_thaw.retain(|a| *a != n);
		if self.plugins.frozen.as_ref().is_some_and(|f| f.is(n)) {
			self.plugins.frozen = None;
		}
		for r in self.plugins.running.extract_if(.., |r| r.n == n) {
			r.kill();
		}
	}

	// `plugin`: whose code asks for it, "" for a configuration file
	fn load_module(&mut self, name: &str, plugin: &str) -> Option<String> {
		let ok = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c)) && !name.contains("..");
		if !ok {
			return Some(format!("'{name}' is not the name of a file or a plugin"));
		}
		let text = if plugin.is_empty() { self.own_file(name) } else { self.plugin_file(plugin, name) };
		match text {
			Ok(text) => self.lua_error(("module", plugin, name, text)).map(|(_, e)| e),
			Err(e) => Some(e),
		}
	}

	// `owner`: the plugin, "" for a configuration file
	fn add_command(&mut self, name: &str, owner: &str) -> Result<(), String> {
		if !name.starts_with(|c: char| c.is_alphabetic()) || !name.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_') {
			return Err(format!("'{name}' cannot be a command (letters, digits, - and _)"));
		}
		if BUILT_IN.contains(&name) {
			return Err(format!(":{name} is a command of Jot"));
		}
		match self.plugins.commands.iter().find(|c| c.0 == name) {
			Some((_, other)) if other != owner => return Err(format!(":{name} is taken by {}", if other.is_empty() { "a configuration file" } else { other })),
			Some(_) => {}
			None => self.plugins.commands.push((name.to_owned(), owner.to_owned())),
		}
		Ok(())
	}

	// `args` are the program and its arguments, `b` the folder and what the program reads, if anything
	fn run_for_plugin(&mut self, what: &str, n: i64, args: &str, b: &str) -> Option<String> {
		let (dir, stdin) = b.split_once('\0').map_or((b, None), |(d, s)| (d, Some(s.to_owned())));
		let dir = if dir.is_empty() { self.work_dir.clone().into() } else { self.resolve(dir) };
		// the ones that wait start with how many milliseconds, 0 for no limit
		let (limit, args) = if what == "run" { ("0", args) } else { args.split_once('\0').expect("the prelude sends a limit") };
		let limit = limit.parse().ok().filter(|l| *l > 0).map(Duration::from_millis);
		let args: Vec<&str> = args.split('\0').collect();
		let failed = |e| format!("could not run {}: {e}", args[0]);
		if what == "run and block" {
			return give(self.run_and_block(&args, &dir, stdin, limit).map_err(failed));
		}
		match self.start_program(n, &args, &dir, stdin, self.plugins.tx.clone()) {
			Ok(running) => self.plugins.running.push(running),
			Err(e) => return Some(failed(e)),
		}
		if what == "run and wait" {
			self.freeze(n, &file_name_of(Path::new(args[0])), limit);
		}
		None
	}

	// The same without a way to pause the code: while a file is loaded, or inside of table.sort. Then the thread of the
	// window waits, so there is no Ctrl+C. The answer is "code size out err", with the size of `out`.
	fn run_and_block(&self, args: &[&str], dir: &Path, stdin: Option<String>, time: Option<Duration>) -> io::Result<String> {
		let (tx, rx) = mpsc::channel();
		let r = self.start_program(0, args, dir, stdin, tx)?;
		let done = match time {
			Some(t) => rx.recv_timeout(t).ok(),
			None => rx.recv().ok(),
		};
		let code = done.map_or(frozen::TIMED_OUT, |d| d.1);
		if done.is_none() {
			r.kill();
		}
		let out = r.out.text();
		Ok(format!("{code} {} {out}{}", out.len(), r.err.text()))
	}

	// `n` goes to `tx` with the exit code when it is done
	fn start_program(&self, n: i64, args: &[&str], dir: &Path, stdin: Option<String>, tx: mpsc::Sender<Done>) -> io::Result<Running> {
		if !dir.is_dir() {
			return Err(io::Error::other(format!("there is no folder {}", dir.display())));
		}
		let mut c = Command::new(args[0]);
		c.args(&args[1..]).current_dir(dir).stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
		#[cfg(windows)]
		std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);      // no console window
		let mut child = c.spawn()?;
		let (out_pipe, err_pipe) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
		let in_pipe = child.stdin.take();
		let wake = self.wake.clone();
		let started = Running { n, child: Arc::new(Mutex::new(child)), out: Output::default(), err: Output::default() };
		let (child, out, err) = (started.child.clone(), started.out.clone(), started.err.clone());
		std::thread::spawn(move || {
			// both at once: a program stops when one of them is full and nobody reads it
			std::thread::scope(|s| {
				s.spawn(|| err.read(err_pipe, &child));
				if let (Some(mut pipe), Some(text)) = (in_pipe, stdin) {
					s.spawn(move || pipe.write_all(text.as_bytes()));        // it may end without reading all of it
				}
				out.read(out_pipe, &child);
			});
			// it has closed its output, so it has ended or is about to; not wait(), which would keep kill() waiting too
			let code = loop {
				match child.lock().unwrap().try_wait() {
					Ok(Some(s)) => break s.code().unwrap_or(-1),
					Ok(None) => {}
					Err(_) => break -1,
				}
				std::thread::sleep(Duration::from_millis(5));
			};
			let _ = tx.send((n, code));
			wake.now();
		});
		Ok(started)
	}

	// ---------------------------------------------------------------- :plugin

	// with the options that settings.lua gave it
	fn reload_plugin(&mut self, name: &str, said: &str) {
		self.source_stack.push(self.config_dir.join(SETTINGS_FILE));      // relative paths mean the same as at the start
		self.load_now(name);
		self.source_stack.pop();
		self.cmd = self.plugins.load_error.take().unwrap_or_else(|| format!("{name} is {said}"));
	}

	// :plugin git disable, enable or reload
	fn change_plugin(&mut self, name: &str, what: &str) {
		let Some(name) = &self.plugin_folder(name) else {
			self.cmd = format!("E: there is no plugin '{name}' in the {PLUGINS_DIR_NAME} folder");
			return;
		};
		if !self.is_named(name) {
			self.cmd = format!("E: {name} needs jot.plugin(\"{name}\") in {SETTINGS_FILE}, and then a new start of Jot");
			return;
		}
		let mut disabled = self.disabled_plugins();
		let was = disabled.contains(name);
		let loaded = self.plugins.list.iter().any(|p| p.name == *name && p.loaded);
		match what {
			"reload" if was => self.cmd = format!("E: {name} is disabled (:plugin {name} enable)"),
			"reload" => self.reload_plugin(name, "loaded again"),
			_ if was == (what == "disable") && loaded != was => self.cmd = format!("{name} is {what}d already"),
			_ => {
				disabled.retain(|d| d != name);
				if what == "disable" {
					disabled.push(name.clone());
				}
				let text: String = disabled.iter().map(|d| format!("{d}\n")).collect();
				let written = std::fs::write(self.config_dir.join(DISABLED_FILE), format!("# the plugins that :plugin <name> disable has turned off\n{text}"));
				if what == "enable" {
					self.reload_plugin(name, "enabled");
				} else {
					self.disable_now(name);
					self.cmd = format!("{name} is disabled");
				}
				if let Err(e) = written {
					self.cmd = format!("E: {name} is {what}d only until Jot closes, cannot write {DISABLED_FILE}: {e}");
				}
			}
		}
	}

	// did settings.lua name it, when it ran?
	fn is_named(&self, name: &str) -> bool {
		self.plugins.names().any(|n| n == name)
	}

	// what can come after ":plugin "
	pub fn plugin_hits(&self) -> Vec<String> {
		let disabled = self.disabled_plugins();
		self.plugin_folders().iter().filter(|n| self.is_named(n)).flat_map(|n| {
			let verbs: &[&str] = if disabled.contains(n) { &["enable"] } else { &["disable", "reload"] };
			verbs.iter().map(move |v| format!("{n} {v}"))
		}).collect()
	}

	pub fn plugin_cmd(&mut self, arg: &str) {
		let arg = arg.trim();
		if let Some((name, what @ ("disable" | "enable" | "reload"))) = arg.rsplit_once(' ') {
			return self.change_plugin(name.trim(), what);
		}
		if let Some(name) = arg.strip_prefix("reload ") {
			return self.change_plugin(name.trim(), "reload");
		}
		if !arg.is_empty() {
			self.cmd = "E: usage: :plugin <name> disable, enable or reload".to_owned();
			return;
		}
		let others: Vec<String> = self.plugin_folders().into_iter().filter(|n| !self.is_named(n)).collect();
		if self.plugins.list.is_empty() && others.is_empty() {
			self.cmd = format!("no plugins (a folder with an init.lua in {} is one)", self.config_dir.join(PLUGINS_DIR_NAME).display());
			return;
		}
		let disabled = self.disabled_plugins();
		let mut lines = Vec::new();
		for p in &self.plugins.list {
			let commands: Vec<String> = self.plugins.commands.iter().filter(|c| c.1 == p.name).map(|c| format!(":{}", c.0)).collect();
			lines.push(format!("{}  {}", p.name, if p.loaded { commands.join(" ") } else if disabled.contains(&p.name) { "disabled".to_owned() } else { "not loaded".to_owned() }).trim_end().to_owned());
			if self.help_file(&p.name).is_file() {
				lines.push(format!("\t:help {}", p.name));
			}
			if let Some(e) = &p.error {
				lines.push(format!("\tlast error: {e}"));
			}
		}
		lines.extend(others.iter().map(|n| format!("{n}  not in {SETTINGS_FILE}: jot.plugin(\"{n}\") there runs it")));
		self.open_output(":plugin");
		self.ed.append(&format!("{}\n", lines.join("\n")));
	}
}

#[cfg(test)]
mod tests;
