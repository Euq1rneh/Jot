// Plugins: folders with Lua code in <config>/plugins, which settings.lua names with jot.plugin. How their calls are run
// and paused is in config/prelude.lua, what they ask of Jot is here.
//
// jot.run, jot.ask and jot.sleep pause the call that asks, under a number. When Jot has what it waits for (a frame
// looks: poll_plugins), the call goes on with it. So Lua runs in the thread of the window, always between two things
// that Jot does, and only the programs it starts run beside it.

use std::collections::VecDeque;
use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use mlua::IntoLuaMulti;

use crate::{Error, Jot, Message, Mode, PLUGINS_DIR_NAME, SETTINGS_FILE, SHELL_MAX, config, file_name_of, path_key};

// what the prelude calls the init.lua of a plugin
const INIT: &str = "init";

// The commands of Jot itself, which a plugin cannot take (the tests compare it with Jot::run).
pub const BUILT_IN: &[&str] = &[
	"mode", "pwd", "term", "terminal", "kill", "def", "definition", "gd", "hover", "fmt", "format", "diag", "dn", "dp", "lsp", "complete",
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

// a program that has ended: its exit code (-1: it was stopped), output and errors
type Done = (i64, i32, String, String);

pub struct Plugins {
	list: Vec<Plugin>,
	commands: Vec<(String, String)>,         // the command and its plugin
	load_error: Option<String>,              // the first error since settings.lua started
	tx: mpsc::Sender<Done>,
	rx: mpsc::Receiver<Done>,
	sleeping: Vec<(i64, Instant)>,
	questions: VecDeque<Question>,           // not asked yet
	asking: Option<Question>,                // in the command bar now
	answers: Vec<(i64, Option<String>)>,
	note: Option<String>,                    // what a plugin had to say while a command was being typed
}

impl Default for Plugins {
	fn default() -> Self {
		let (tx, rx) = mpsc::channel();
		Self {
			list: Vec::new(), commands: Vec::new(), load_error: None, tx, rx, sleeping: Vec::new(),
			questions: VecDeque::new(), asking: None, answers: Vec::new(), note: None,
		}
	}
}

impl Plugins {
	pub fn has_command(&self, name: &str) -> bool {
		self.commands.iter().any(|c| c.0 == name)
	}
}

// "<function 3>" is what the list of shortcuts holds for a function that jot.map was given
pub fn function_key(text: &str) -> Option<i64> {
	text.strip_prefix("<function ")?.strip_suffix('>')?.parse().ok()
}

// All of a pipe as text. Too much of it stops the program.
fn read_all(mut pipe: impl Read, child: &std::sync::Mutex<Child>) -> String {
	let mut bytes = Vec::new();
	let _ = pipe.by_ref().take(SHELL_MAX).read_to_end(&mut bytes);
	if bytes.len() as u64 == SHELL_MAX {
		let _ = child.lock().unwrap().kill();
		bytes.extend_from_slice(b"\n[cut, there was too much]");
	}
	String::from_utf8_lossy(&bytes).replace("\r\n", "\n")
}

impl Jot {
	// ---------------------------------------------------------------- loading

	// jot.plugin("git"). A plugin that fails is reported when the files are done, and does not stop settings.lua.
	fn load_plugin(&mut self, name: &str, asked_by: &str) -> Option<String> {
		let settings = path_key(&self.config_dir.join(SETTINGS_FILE));
		if !asked_by.is_empty() || self.source_stack.len() != 1 || path_key(&self.source_stack[0]) != settings {
			return Some(format!("plugins are named in {SETTINGS_FILE}, nowhere else"));
		}
		if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\', ':']) {
			return Some(format!("'{name}' is not the name of a folder in {PLUGINS_DIR_NAME}"));
		}
		self.forget_plugin(name);
		let result = match self.plugin_file(name, INIT) {
			Ok(text) => self.lua_error(("load", name, text)).map(|(_, e)| e),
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
		None
	}

	fn plugin_file(&self, name: &str, file: &str) -> Result<String, String> {
		let path = self.config_dir.join(PLUGINS_DIR_NAME).join(name).join(format!("{file}.lua"));
		std::fs::read_to_string(&path).map(|t| t.trim_start_matches('\u{feff}').to_owned()).map_err(|e| format!("cannot open {}: {e}", path.display()))
	}

	fn forget_plugin(&mut self, name: &str) {
		self.lua_error(("forget", name));
		self.plugins.commands.retain(|c| c.1 != name);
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
			self.cmd = self.plugin_failed(&owner, &e);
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
		let (typed, asking, inc, preview) = (std::mem::take(&mut self.cmd), self.plugins.asking.take(), self.inc.take(), self.preview_re.take());
		self.run_lua(args);
		// a question that it asked waits for its turn (next_question), so what is in the bar now is a message
		let said = std::mem::replace(&mut self.cmd, typed);
		(self.mode, self.plugins.asking, self.inc, self.preview_re) = (Mode::Command, asking, inc, preview);
		if !said.is_empty() {
			self.plugins.note = Some(said);
		}
	}

	// called every frame
	pub fn poll_plugins(&mut self) {
		for (n, text) in std::mem::take(&mut self.plugins.answers) {
			self.go_on_with(("done", n, text));
		}
		while let Ok((n, code, out, err)) = self.plugins.rx.try_recv() {
			self.go_on_with(("done", n, code, out, err));
		}
		let now = Instant::now();
		let (due, later) = std::mem::take(&mut self.plugins.sleeping).into_iter().partition(|s| s.1 <= now);
		self.plugins.sleeping = later;
		let due: Vec<(i64, Instant)> = due;
		for (n, _) in due {
			self.go_on_with(("done", n));
		}
		if let Some(next) = self.plugins.sleeping.iter().map(|s| s.1).min() {
			self.wake.after(next.saturating_duration_since(now).max(Duration::from_millis(1)));
		}
		if !self.plugins.answers.is_empty() {
			self.wake.now();
		}
		self.next_question();
		if self.mode == Mode::Edit && let Some(note) = self.plugins.note.take() {
			self.cmd = if self.cmd.is_empty() { note } else { format!("{} | {note}", self.cmd) };
		}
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
		// what waits comes with its number
		let numbered = || a.split_once('\0').and_then(|(n, rest)| Some((n.parse::<i64>().ok()?, rest))).expect("the prelude sends a number");
		match what {
			"plugin" => return self.load_plugin(a, b),
			"module" => {
				let ok = !a.is_empty() && a.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c)) && !a.contains("..");
				let text = if ok { self.plugin_file(b, a) } else { Err(format!("'{a}' is not the name of a file or a plugin")) };
				return match text {
					Ok(text) => self.lua_error(("module", b, a, text)).map(|(_, e)| e),
					Err(e) => Some(e),
				};
			}
			"command" => {
				if !a.starts_with(|c: char| c.is_alphabetic()) || !a.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_') {
					return Some(format!("'{a}' cannot be a command (letters, digits, - and _)"));
				}
				if BUILT_IN.contains(&a) {
					return Some(format!(":{a} is a command of Jot"));
				}
				match self.plugins.commands.iter().find(|c| c.0 == a) {
					Some((_, other)) if other != b => return Some(format!(":{a} is taken by {}", if other.is_empty() { "a configuration file" } else { other })),
					Some(_) => {}
					None => self.plugins.commands.push((a.to_owned(), b.to_owned())),
				}
			}
			"print" => self.cmd = a.to_owned(),
			"show" => {
				self.panel.focus = false;
				self.open_output(a);
				self.ed.append(&format!("{}\n", b.trim_end()));
				self.cmd.clear();
			}
			"run" => {
				let (n, args) = numbered();
				let dir = if b.is_empty() { self.work_dir.clone().into() } else { self.resolve(b) };
				let args: Vec<&str> = args.split('\0').collect();
				if let Err(e) = self.start_program(n, &args, &dir) {
					return Some(format!("could not run {}: {e}", args[0]));
				}
			}
			"ask" => {
				let (n, text) = numbered();
				let one_line = |s: &str| s.replace(['\n', '\r'], " ");
				self.plugins.questions.push_back(Question { n, text: one_line(text), answer: one_line(b) });
			}
			"sleep" => {
				let (n, seconds) = numbered();
				self.plugins.sleeping.push((n, Instant::now() + Duration::from_secs_f64(seconds.parse().unwrap_or(0.0))));
				self.wake.now();             // a frame sets the alarm
			}
			other => unreachable!("prelude.lua asked for {other}"),
		}
		None
	}

	fn start_program(&self, n: i64, args: &[&str], dir: &std::path::Path) -> io::Result<()> {
		if !dir.is_dir() {
			return Err(io::Error::other(format!("there is no folder {}", dir.display())));
		}
		let mut c = Command::new(args[0]);
		c.args(&args[1..]).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
		#[cfg(windows)]
		std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);      // no console window
		let mut child = c.spawn()?;
		let (out, err) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
		let (tx, wake) = (self.plugins.tx.clone(), self.wake.clone());
		std::thread::spawn(move || {
			let child = std::sync::Mutex::new(child);
			// both at once: a program stops when one of them is full and nobody reads it
			let (out, err) = std::thread::scope(|s| {
				let err = s.spawn(|| read_all(err, &child));
				(read_all(out, &child), err.join().unwrap_or_default())
			});
			let code = child.into_inner().unwrap().wait().ok().and_then(|s| s.code()).unwrap_or(-1);
			let _ = tx.send((n, code, out, err));
			wake.now();
		});
		Ok(())
	}

	// ---------------------------------------------------------------- :plugin

	pub fn plugin_cmd(&mut self, arg: &str) {
		if !arg.trim().is_empty() {
			return self.error_log(Error::WrongArgument { arg: arg.trim().to_owned(), cmd: "plugin".to_owned() });
		}
		if self.plugins.list.is_empty() {
			self.cmd = format!("no plugins (jot.plugin(\"name\") in {SETTINGS_FILE} loads one)");
			return;
		}
		let mut lines = Vec::new();
		for p in &self.plugins.list {
			let commands: Vec<String> = self.plugins.commands.iter().filter(|c| c.1 == p.name).map(|c| format!(":{}", c.0)).collect();
			lines.push(format!("{}  {}", p.name, if p.loaded { commands.join(" ") } else { "not loaded".to_owned() }).trim_end().to_owned());
			if let Some(e) = &p.error {
				lines.push(format!("\tlast error: {e}"));
			}
		}
		self.open_output(":plugin");
		self.ed.append(&format!("{}\n", lines.join("\n")));
	}
}

#[cfg(test)]
mod tests;
