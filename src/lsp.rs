// Language servers (LSP). A server is a program (rust-analyzer, clangd, pyright, ...) that Jot talks to over its
// stdin and stdout with JSON-RPC. It is told what the open files hold, and answers with diagnostics, definitions, ...
//
//   <config>/servers.jot     lsp rs rust-analyzer                    one line per server: extensions, then the command
//                            lsp py,pyi pyright-langserver --stdio   (`ext:languageId` when the id is not the usual one)
//
// A server starts when the first file it handles is shown, with the nearest folder above that file that has a
// .git, Cargo.toml, ... as its root. Only text held in a rope is followed: a memory-mapped large file never is.
//
// Everything is asynchronous, the UI thread never waits for a server (only at exit, at most STOP_WAIT):
//   - a reader thread turns the server's output into Values on a channel, `poll` hands them to the UI as Events
//   - a writer thread owns the server's stdin, so a busy server cannot block a keystroke
//   - `sync` is called every frame with every buffer: it opens new files, sends the edits a Buffer recorded
//     (Buffer::track / take_changes, incremental sync), closes what is gone, and starts the server when it is needed
// Positions are converted by Buffer (chars <-> UTF-16 columns); Events carry the server's own numbers.
// ponytail: one server per line of servers.jot with one root (the first file's); a server that died stays dead
// until :lsp restart; no completion, rename or code actions; diagnostics are not moved by edits made after they
// arrived (the server sends new ones a moment later).

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use ropey::Rope;
use serde_json::{json, Value};

use crate::buffer::{Buffer, Change};

pub const SERVERS_FILE: &str = "servers.jot";
pub const LSP_DIR: &str = "lsp";       // in Jot's folder: the servers can live here (see path_dirs)
const STOP_WAIT: Duration = Duration::from_millis(400);   // how long a server gets to exit by itself before it is killed
const MAX_ITEMS: usize = 500;                            // of one completion answer
const MAX_FRAME: usize = 256 << 20;                       // a message bigger than this is not a server
const ROOT_MARKERS: &[&str] = &[".git", "Cargo.toml", "package.json", "go.mod", "pyproject.toml", "pom.xml", "CMakeLists.txt", "compile_commands.json"];

// ---------------------------------------------------------------- what the UI gets and asks

// a place a server named: the line and the UTF-16 column, as the server counts
pub struct Loc {
	pub path: String,
	pub line: usize,
	pub col: usize,
}

pub struct RawDiag {
	pub line: usize,
	pub col0: usize,
	pub end_line: usize,
	pub col1: usize,
	pub severity: u8,      // 1 error, 2 warning, 3 information, 4 hint
	pub message: String,
}

// one entry of a completion answer
pub struct CompItem {
	pub label: String,
	pub insert: String,      // what replaces the word typed so far
	pub filter: String,
	pub kind: u8,            // the server's CompletionItemKind
	pub snippet: bool,       // insert is in snippet syntax ($1, ${2:name}, $0)
}

pub struct RawEdit {
	pub start: (usize, usize),
	pub end: (usize, usize),
	pub text: String,
}

pub enum Event {
	Diagnostics { path: String, list: Vec<RawDiag> },
	Definition(Vec<Loc>),
	Hover { text: String, full: bool },
	Format { path: String, version: i64, edits: Vec<RawEdit> },
	Completion { seq: u64, items: Vec<CompItem> },
	Message(String),      // something to show (an error from a server, or its window/showMessage)
	Died(String),
}

#[derive(Clone, Copy)]
pub enum Req {
	Definition,
	Hover { full: bool },
	Format,
	Completion { seq: u64 },     // seq: the owner's number for it, so that an old answer can be told from the new one
}

enum Pending {
	Init,
	Definition,
	Hover { full: bool },
	Format { path: String, version: i64 },
	Completion { seq: u64 },
}

// ---------------------------------------------------------------- the wire

// "Content-Length: n\r\n\r\n" and then n bytes of JSON. `got` is called with every message and ends the loop by
// returning false. Lines that are not headers (a server that prints a banner) are skipped.
fn read_frames(mut r: impl BufRead, mut got: impl FnMut(Value) -> bool) {
	loop {
		let mut len = None;
		loop {
			let mut h = String::new();
			if r.read_line(&mut h).unwrap_or(0) == 0 {
				return;
			}
			let h = h.trim();
			if h.is_empty() {
				if len.is_some() {
					break;
				}
				continue;
			}
			if let Some((name, v)) = h.split_once(':') {
				if name.trim().eq_ignore_ascii_case("content-length") {
					len = v.trim().parse::<usize>().ok();
				}
			}
		}
		let len = len.unwrap_or(0);
		if len > MAX_FRAME {
			return;
		}
		let mut body = vec![0u8; len];
		if r.read_exact(&mut body).is_err() {
			return;
		}
		if let Ok(v) = serde_json::from_slice::<Value>(&body) {
			if !got(v) {
				return;
			}
		}
	}
}

fn frame(body: &str) -> String {
	format!("Content-Length: {}\r\n\r\n{body}", body.len())   // the length is in bytes
}

// What the writer thread is asked to send. A whole text travels as a Rope (a copy of it costs nothing) and is turned into
// JSON on the writer thread, so opening a big file never makes the window wait.
pub enum Out {
	Body(String),
	Open { uri: String, lang: String, version: i64, text: Rope },
	Whole { uri: String, version: i64, text: Rope },          // didChange with the whole text
	Save { uri: String, text: Rope },                         // didSave with the text
}

impl Out {
	pub fn body(self) -> String {
		let note = |method: &str, params: Value| json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string();
		match self {
			Out::Body(b) => b,
			Out::Open { uri, lang, version, text } => note("textDocument/didOpen", json!({"textDocument": {"uri": uri, "languageId": lang, "version": version, "text": text.to_string()}})),
			Out::Whole { uri, version, text } => note("textDocument/didChange", json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": [{"text": text.to_string()}]})),
			Out::Save { uri, text } => note("textDocument/didSave", json!({"textDocument": {"uri": uri}, "text": text.to_string()})),
		}
	}
}

// the last lines a server wrote to its stderr: what it says when it stops
#[derive(Default)]
struct Tail {
	lines: Mutex<Vec<String>>,
	done: AtomicBool,        // stderr ended
}

// cmd.exe reads "/" as the start of a switch, so the program's own path needs backslashes; and with /S it strips
// exactly the outer pair of quotes, so a command that holds quotes of its own (a path with blanks) survives
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_line(cmd: &str) -> String {
	let cmd = cmd.trim();
	let head_end = if cmd.starts_with('"') { 0 } else { cmd.find(char::is_whitespace).unwrap_or(cmd.len()) };
	let (head, rest) = cmd.split_at(head_end);
	format!("\"{}{}\"", head.replace('/', "\\"), rest)
}

struct Server {
	child: Option<Child>,
	tx: Option<Sender<Out>>,           // for the writer thread
	rx: Receiver<Value>,               // what the reader thread got
	next_id: u64,
	ready: bool,                       // initialize was answered
	sync: u8,                          // textDocumentSync: 0 none, 1 whole text, 2 incremental
	save: bool,                        // wants didSave
	save_text: bool,                   // ... with the text in it
	root: String,                      // uri
	pending: HashMap<u64, Pending>,
	name: String,                      // first word of the command, for messages
	stopped: bool,
	tail: Arc<Tail>,
}

impl Server {
	// `extra`: folders searched for the command before the system's PATH
	fn spawn(cmd: &str, root: &Path, extra: &[PathBuf], ctx: Option<egui::Context>) -> io::Result<Self> {
		let mut c = Command::new(if cfg!(windows) { "cmd" } else { "sh" });
		if !extra.is_empty() {
			let old = std::env::var_os("PATH").unwrap_or_default();
			if let Ok(path) = std::env::join_paths(extra.iter().cloned().chain(std::env::split_paths(&old))) {
				c.env("PATH", path);       // the server finds its own helpers there too
			}
		}
		#[cfg(windows)]
		{
			use std::os::windows::process::CommandExt;
			c.raw_arg("/S /C").raw_arg(windows_line(cmd)).creation_flags(0x0800_0000);      // no console window
		}
		#[cfg(not(windows))]
		c.arg("-c").arg(format!("exec {cmd}"));                        // exec: killing it kills the server, not just a shell
		c.current_dir(root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
		let mut child = c.spawn()?;
		let (mut stdin, stdout) = (child.stdin.take().expect("stdin was piped"), child.stdout.take().expect("stdout was piped"));
		let tail = Arc::new(Tail::default());
		if let Some(err) = child.stderr.take() {            // always read: a full pipe would stop the server
			let tail = tail.clone();
			std::thread::spawn(move || {
				for line in BufReader::new(err).lines().map_while(Result::ok) {
					let mut lines = tail.lines.lock().unwrap_or_else(|e| e.into_inner());
					if !line.trim().is_empty() {
						lines.push(line.trim().chars().take(300).collect());
						if lines.len() > 4 {
							lines.remove(0);
						}
					}
				}
				tail.done.store(true, Ordering::Release);
			});
		}
		let (tx, wrx) = mpsc::channel::<Out>();
		std::thread::spawn(move || {
			for out in wrx {
				if stdin.write_all(frame(&out.body()).as_bytes()).and_then(|_| stdin.flush()).is_err() {
					break;
				}
			}
		});
		let (rtx, rx) = mpsc::channel();
		std::thread::spawn(move || {
			let wake = || {
				if let Some(c) = &ctx {
					c.request_repaint();
				}
			};
			read_frames(BufReader::new(stdout), |v| {
				let ok = rtx.send(v).is_ok();
				wake();
				ok
			});
			drop(rtx);
			wake();                      // so the UI notices that the server is gone
		});
		let name = program_name(cmd);
		let mut s = Self::new(Some(child), tx, rx, name);
		s.tail = tail;
		Ok(s)
	}

	fn new(child: Option<Child>, tx: Sender<Out>, rx: Receiver<Value>, name: String) -> Self {
		Self {
			child, tx: Some(tx), rx, next_id: 1, ready: false, sync: 2, save: false, save_text: false,
			root: String::new(), pending: HashMap::new(), name, stopped: false, tail: Arc::default(),
		}
	}

	fn send(&self, v: Value) {
		if let Some(tx) = &self.tx {
			let _ = tx.send(Out::Body(v.to_string()));
		}
	}

	fn send_out(&self, o: Out) {
		if let Some(tx) = &self.tx {
			let _ = tx.send(o);
		}
	}

	fn notify(&self, method: &str, params: Value) {
		self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
	}

	fn request(&mut self, method: &str, params: Value, p: Pending) {
		let id = self.next_id;
		self.next_id += 1;
		self.pending.insert(id, p);
		self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
	}

	fn reply(&self, id: Value, result: Value) {
		self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
	}

	fn init(&mut self, root: &Path) {
		self.root = uri_of(&root.to_string_lossy());
		let folder = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
		let params = json!({
			"processId": std::process::id(),
			"clientInfo": {"name": "Jot", "version": env!("CARGO_PKG_VERSION")},
			"rootUri": self.root,
			"workspaceFolders": [{"uri": self.root, "name": folder}],
			"capabilities": {
				"general": {"positionEncodings": ["utf-16"]},
				"workspace": {"configuration": true, "workspaceFolders": true, "applyEdit": false},
				"window": {"showMessage": {}},
				"textDocument": {
					"synchronization": {"didSave": true},
					"publishDiagnostics": {"versionSupport": true},
					"hover": {"contentFormat": ["plaintext", "markdown"]},
					"definition": {"linkSupport": true},
					"formatting": {},
					"completion": {"completionItem": {"snippetSupport": true}},
				},
			},
		});
		self.request("initialize", params, Pending::Init);
	}

	// how a dead server ended, for the message
	// the last thing it said on stderr (it gets a moment to finish saying it)
	fn last_words(&self) -> String {
		let t = Instant::now();
		while !self.tail.done.load(Ordering::Acquire) && t.elapsed() < Duration::from_millis(150) {
			std::thread::sleep(Duration::from_millis(10));
		}
		let lines = self.tail.lines.lock().unwrap_or_else(|e| e.into_inner());
		lines.last().map(|l| format!(": {l}")).unwrap_or_default()
	}

	fn exit_note(&mut self) -> String {
		self.child.as_mut().and_then(|c| c.try_wait().ok().flatten()).map(|st| format!(" ({st})")).unwrap_or_default()
	}

	// shutdown and exit, then a moment to leave by itself, then the end of it
	fn stop(&mut self) {
		if self.stopped {
			return;
		}
		self.stopped = true;
		if self.ready {
			let id = self.next_id;
			self.send(json!({"jsonrpc": "2.0", "id": id, "method": "shutdown"}));
			self.send(json!({"jsonrpc": "2.0", "method": "exit"}));
		}
		self.tx = None;                    // the writer thread ends after it has written what is queued
		if let Some(mut c) = self.child.take() {
			let t = Instant::now();
			while t.elapsed() < STOP_WAIT {
				if matches!(c.try_wait(), Ok(Some(_))) {
					return;
				}
				std::thread::sleep(Duration::from_millis(10));
			}
			let _ = c.kill();
			let _ = c.wait();
		}
	}
}

impl Drop for Server {
	fn drop(&mut self) {
		self.stop();
	}
}

// ---------------------------------------------------------------- the servers of servers.jot

struct Cfg {
	exts: Vec<(String, String)>,       // (extension or whole file name, language id), lowercase
	cmd: String,
}

impl Cfg {
	fn name(&self) -> &str {
		self.cmd.split_whitespace().next().and_then(|c| Path::new(c.trim_matches('"')).file_name()).and_then(|n| n.to_str()).unwrap_or(&self.cmd)
	}
}

fn default_lang(ext: &str) -> String {
	match ext {
		"rs" => "rust",
		"py" | "pyi" => "python",
		"js" | "mjs" | "cjs" => "javascript",
		"jsx" => "javascriptreact",
		"ts" | "mts" | "cts" => "typescript",
		"tsx" => "typescriptreact",
		"c" | "h" => "c",
		"cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
		"cs" => "csharp",
		"sh" | "bash" => "shellscript",
		"rb" => "ruby",
		"kt" | "kts" => "kotlin",
		"hs" => "haskell",
		"yml" | "yaml" => "yaml",
		"md" => "markdown",
		other => other,
	}.to_owned()
}

// `lsp rs,rsx rust-analyzer`, `lsp ts:typescript,tsx:typescriptreact typescript-language-server --stdio`; `#` starts a comment
fn parse_servers(text: &str) -> Vec<Cfg> {
	text.lines().filter_map(|l| {
		let l = l.split('#').next().unwrap_or("").trim();
		let (key, rest) = l.split_once(char::is_whitespace)?;
		if key != "lsp" {
			return None;
		}
		let (exts, cmd) = rest.trim().split_once(char::is_whitespace)?;
		let exts: Vec<(String, String)> = exts.split(',').filter(|e| !e.is_empty()).map(|e| {
			let e = e.trim_start_matches('.').to_lowercase();
			match e.split_once(':') {
				Some((x, lang)) => (x.to_owned(), lang.to_owned()),
				None => (e.clone(), default_lang(&e)),
			}
		}).collect();
		let cmd = cmd.trim();
		(!exts.is_empty() && !cmd.is_empty()).then(|| Cfg { exts, cmd: cmd.to_owned() })
	}).collect()
}

enum Slot {
	Off,                // not started: no file for it has been shown yet
	Starting(Receiver<Result<Server, String>>),   // being started on another thread: starting a program can take a while
	Running(Server),
	Failed(String),     // did not start, or stopped: stays so until :lsp restart
}

struct Doc {
	slot: usize,
	uri: String,
	version: i64,
	open: bool,         // the server has been told about it (didOpen) and the Buffer records its edits
}

#[derive(Default)]
pub struct Lsp {
	cfgs: Vec<Cfg>,
	slots: Vec<Slot>,                  // one per cfg
	docs: HashMap<String, Doc>,        // by key(path)
	queued: Vec<Event>,                // for the next poll
	ctx: Option<egui::Context>,        // so the reader threads can wake the window
	dir: PathBuf,                      // <config>/lsp
}

// <config>/lsp and the folders in it (one per server, like the language packs): a server put there is found by its name
fn path_dirs(dir: &Path) -> Vec<PathBuf> {
	if dir.as_os_str().is_empty() {
		return Vec::new();
	}
	let mut dirs = vec![dir.to_path_buf()];
	let mut subs: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
	subs.sort();
	dirs.extend(subs);
	dirs
}

// A relative path in a command (`c/clangd.exe`) is looked for in the lsp folder, where the servers live: the working
// folder of a server is the project, so there it would never be found. Names without a slash use the PATH, which has
// the lsp folders first (path_dirs).
fn in_lsp_dir(cmd: &str, dir: &Path) -> String {
	let cmd = cmd.trim();
	if cmd.starts_with('"') {
		return cmd.to_owned();
	}
	let (head, rest) = cmd.split_at(cmd.find(char::is_whitespace).unwrap_or(cmd.len()));
	if !head.contains(['/', '\\']) || Path::new(head).is_absolute() {
		return cmd.to_owned();
	}
	let mut tries = vec![dir.join(head)];
	if cfg!(windows) && Path::new(head).extension().is_none() {
		tries.push(dir.join(format!("{head}.exe")));
	}
	match tries.into_iter().find(|p| p.is_file()) {
		Some(p) => {
			let p = p.to_string_lossy().into_owned();
			format!("\"{}\"{rest}", if cfg!(windows) { p.replace('/', "\\") } else { p })
		}
		None => cmd.to_owned(),
	}
}

// the program's file name, for messages
fn program_name(cmd: &str) -> String {
	let first = cmd.trim().trim_start_matches('"');
	let first = first.split(['"']).next().unwrap_or(first);
	let first = if cmd.trim().starts_with('"') { first } else { first.split_whitespace().next().unwrap_or(first) };
	Path::new(first).file_name().map_or_else(|| first.to_owned(), |n| n.to_string_lossy().into_owned())
}

// how paths are compared (as path_key in main.rs does)
pub fn key(path: &str) -> String {
	let k = path.replace('\\', "/");
	if cfg!(windows) { k.to_lowercase() } else { k }
}

// "" when the path is not absolute
fn uri_of(path: &str) -> String {
	url::Url::from_file_path(path).map(String::from).unwrap_or_default()
}

fn path_of(uri: &str) -> Option<String> {
	let p = url::Url::parse(uri).ok()?.to_file_path().ok()?;
	Some(p.to_string_lossy().replace('\\', "/"))
}

// the nearest folder at or above the file's that holds one of the ROOT_MARKERS (else the file's folder)
fn root_of(path: &str) -> PathBuf {
	let dir = Path::new(path).parent().unwrap_or(Path::new("."));
	for d in dir.ancestors() {
		if ROOT_MARKERS.iter().any(|m| d.join(m).exists()) {
			return d.to_path_buf();
		}
	}
	dir.to_path_buf()
}

fn change_json(c: &Change) -> Value {
	json!({
		"range": {"start": {"line": c.start.0, "character": c.start.1}, "end": {"line": c.end.0, "character": c.end.1}},
		"text": c.text,
	})
}

impl Lsp {
	pub fn set_ctx(&mut self, ctx: &egui::Context) {
		if self.ctx.is_none() {
			self.ctx = Some(ctx.clone());
		}
	}

	// (Re)read servers.jot; running servers are stopped. Returns how many servers it names.
	pub fn load(&mut self, config_dir: &Path) -> usize {
		self.stop_all();
		self.dir = config_dir.join(LSP_DIR);
		self.cfgs = parse_servers(&std::fs::read_to_string(config_dir.join(SERVERS_FILE)).unwrap_or_default());
		self.slots = self.cfgs.iter().map(|_| Slot::Off).collect();
		self.cfgs.len()
	}

	// every server stops, and starts again when a file needs it
	pub fn restart(&mut self) {
		self.stop_all();
	}

	// the servers stop on another thread (they get a moment to leave by themselves); see Drop for the one at exit
	pub fn stop_all(&mut self) {
		for s in &mut self.slots {
			if let Slot::Running(server) = std::mem::replace(s, Slot::Off) {
				std::thread::spawn(move || drop(server));      // dropping a Server stops it
			}
		}
		self.docs.clear();
	}

	fn cfg_for(&self, path: &str) -> Option<(usize, String)> {
		let file = Path::new(path).file_name()?.to_string_lossy().to_lowercase();
		let ext = file.rsplit_once('.').map(|(_, e)| e.to_owned());
		self.cfgs.iter().enumerate().find_map(|(i, c)| {
			c.exts.iter().find(|(e, _)| *e == file || Some(e) == ext.as_ref()).map(|(_, lang)| (i, lang.clone()))
		})
	}

	// Everything slow (looking for the root, starting the program) happens on another thread: the answer is picked up by
	// `poll`, and the window keeps working meanwhile. The files wait untracked until the server is ready.
	fn start(&mut self, slot: usize, path: &str) {
		let (cmd, dir, path, ctx) = (in_lsp_dir(&self.cfgs[slot].cmd, &self.dir), self.dir.clone(), path.to_owned(), self.ctx.clone());
		let (tx, rx) = mpsc::channel();
		std::thread::spawn(move || {
			let root = root_of(&path);
			let made = Server::spawn(&cmd, &root, &path_dirs(&dir), ctx.clone()).map(|mut s| {
				s.init(&root);
				s
			});
			let _ = tx.send(made.map_err(|e| e.to_string()));
			if let Some(c) = ctx {
				c.request_repaint();
			}
		});
		self.slots[slot] = Slot::Starting(rx);
	}

	fn close_doc(&mut self, k: &str) {
		let Some(d) = self.docs.remove(k) else { return };
		if let (true, Some(Slot::Running(s))) = (d.open, self.slots.get(d.slot)) {
			s.notify("textDocument/didClose", json!({"textDocument": {"uri": d.uri}}));
		}
	}

	// Called every frame with every buffer that has a real file name. Tells the servers what changed since the last
	// call: new files (didOpen, and the Buffer starts recording its edits), edits (didChange), files that are gone
	// (didClose). Starts a server when a file needs one. `enabled` false: everything is stopped and forgotten.
	pub fn sync(&mut self, enabled: bool, files: &mut [(String, &mut Buffer)]) {
		if !enabled {
			self.stop_all();
			for (_, b) in files.iter_mut() {
				if b.tracking() {
					b.track(false);
				}
			}
			return;
		}
		let mut seen = HashSet::new();
		for (path, buf) in files.iter_mut() {
			let k = key(path);
			seen.insert(k.clone());
			let Some((slot, lang)) = self.cfg_for(path) else { continue };
			if buf.rope().is_none() {          // a large file is never followed
				self.close_doc(&k);
				continue;
			}
			if matches!(self.slots[slot], Slot::Off) {
				self.start(slot, path);
			}
			let Slot::Running(s) = &mut self.slots[slot] else {
				if buf.tracking() {
					buf.track(false);          // nobody reads what it records
				}
				continue;
			};
			let uri = uri_of(path);
			if !s.ready || uri.is_empty() {
				continue;
			}
			let d = self.docs.entry(k).or_insert_with(|| Doc { slot, uri, version: 0, open: false });
			d.slot = slot;
			if d.open && !buf.tracking() {     // the buffer was replaced under this name (:e)
				s.notify("textDocument/didClose", json!({"textDocument": {"uri": d.uri}}));
				d.open = false;
			}
			if !d.open {
				d.version += 1;
				buf.track(true);               // together with the text it starts from
				s.send_out(Out::Open { uri: d.uri.clone(), lang, version: d.version, text: buf.rope().cloned().unwrap_or_default() });
				d.open = true;
				continue;
			}
			let changes = buf.take_changes();
			if changes.is_empty() || s.sync == 0 {
				continue;
			}
			d.version += 1;
			if s.sync == 1 {                   // a server that wants the whole text
				s.send_out(Out::Whole { uri: d.uri.clone(), version: d.version, text: buf.rope().cloned().unwrap_or_default() });
			} else {
				let content: Vec<Value> = changes.iter().map(change_json).collect();
				s.notify("textDocument/didChange", json!({"textDocument": {"uri": d.uri, "version": d.version}, "contentChanges": content}));
			}
		}
		let gone: Vec<String> = self.docs.keys().filter(|k| !seen.contains(*k)).cloned().collect();
		for k in gone {
			self.close_doc(&k);
		}
	}

	// the file was saved (call `sync` first, so the server has the edits)
	pub fn saved(&mut self, path: &str, buf: &Buffer) {
		let Some(d) = self.docs.get(&key(path)).filter(|d| d.open) else { return };
		if let Some(Slot::Running(s)) = self.slots.get(d.slot) {
			if s.save {
				if s.save_text {
					s.send_out(Out::Save { uri: d.uri.clone(), text: buf.rope().cloned().unwrap_or_default() });
				} else {
					s.notify("textDocument/didSave", json!({"textDocument": {"uri": d.uri}}));
				}
			}
		}
	}

	// the version of a file as the server has it (None: it is not followed)
	pub fn doc_version(&self, path: &str) -> Option<i64> {
		self.docs.get(&key(path)).filter(|d| d.open).map(|d| d.version)
	}

	// Ask something about a position of a file (line, UTF-16 column). The answer comes later, through `poll`.
	pub fn request(&mut self, req: Req, path: &str, pos: (usize, usize)) -> Result<(), String> {
		let k = key(path);
		let Some(d) = self.docs.get(&k).filter(|d| d.open) else {
			return Err(match self.cfg_for(path) {
				None => "no language server for this file (see servers.jot)".to_owned(),
				Some(_) => "this file is not followed by its language server yet (:lsp shows why)".to_owned(),
			});
		};
		let Some(Slot::Running(s)) = self.slots.get_mut(d.slot) else { return Err("the language server is not running (:lsp restart)".to_owned()) };
		if !s.ready {
			return Err("the language server is still starting".to_owned());
		}
		let td = json!({"uri": d.uri});
		let at = json!({"textDocument": td, "position": {"line": pos.0, "character": pos.1}});
		match req {
			Req::Completion { seq } => {
				let mut p = at;
				p["context"] = json!({"triggerKind": 1});
				s.request("textDocument/completion", p, Pending::Completion { seq });
			}
			Req::Definition => s.request("textDocument/definition", at, Pending::Definition),
			Req::Hover { full } => s.request("textDocument/hover", at, Pending::Hover { full }),
			Req::Format => {
				let p = json!({"textDocument": td, "options": {"tabSize": 4, "insertSpaces": true}});
				s.request("textDocument/formatting", p, Pending::Format { path: path.to_owned(), version: d.version });
			}
		}
		Ok(())
	}

	// one line about the server of a file, for :lsp
	pub fn status(&self, path: &str) -> String {
		let Some((slot, _)) = self.cfg_for(path) else { return "no language server for this file (servers.jot)".to_owned() };
		let name = self.cfgs[slot].name();
		match &self.slots[slot] {
			Slot::Off => format!("{name}: not started yet"),
			Slot::Failed(e) => format!("{name}: {e} (:lsp restart)"),
			Slot::Starting(_) => format!("{name}: starting"),
			Slot::Running(s) if !s.ready => format!("{name}: starting"),
			Slot::Running(_) => match self.docs.get(&key(path)) {
				Some(d) if d.open => format!("{name}: ready, this file is followed (version {})", d.version),
				_ => format!("{name}: ready, this file is not followed (a large file?)"),
			},
		}
	}

	// what the servers have said since the last call
	pub fn poll(&mut self) -> Vec<Event> {
		let mut out = std::mem::take(&mut self.queued);
		let Self { slots, docs, cfgs, .. } = self;
		for (i, slot) in slots.iter_mut().enumerate() {
			let mut died = None;
			if let Slot::Starting(rx) = slot {
				match rx.try_recv() {
					Ok(Ok(s)) => *slot = Slot::Running(s),
					Ok(Err(e)) => {
						out.push(Event::Message(format!("E: lsp: cannot start {}: {e}", cfgs[i].name())));
						*slot = Slot::Failed(format!("cannot start: {e}"));
					}
					Err(TryRecvError::Empty) => {}
					Err(TryRecvError::Disconnected) => *slot = Slot::Failed("cannot start".to_owned()),
				}
			}
			if let Slot::Running(s) = slot {
				loop {
					match s.rx.try_recv() {
						Ok(m) => handle(s, &*docs, m, &mut out),
						Err(TryRecvError::Empty) => break,
						Err(TryRecvError::Disconnected) => {
							let note = format!("{}{}", s.exit_note(), s.last_words());
							died = Some(format!("{} stopped{note}", s.name));
							break;
						}
					}
				}
			}
			if let Some(why) = died {
				*slot = Slot::Failed(why.clone());
				for d in docs.values_mut().filter(|d| d.slot == i) {
					d.open = false;
				}
				out.push(Event::Died(why));
			}
		}
		out
	}
}

impl Drop for Lsp {
	fn drop(&mut self) {
		self.slots.clear();            // at exit nobody would wait for another thread: stop them here
	}
}

// ---------------------------------------------------------------- what a server says

fn pos(v: &Value) -> Option<(usize, usize)> {
	Some((v["line"].as_u64()? as usize, v["character"].as_u64()? as usize))
}

fn one_line(s: &str) -> String {
	s.split_whitespace().collect::<Vec<_>>().join(" ")
}

// a hover: MarkupContent, MarkedString, or a list of them
fn hover_text(v: &Value) -> String {
	match v {
		Value::String(s) => s.clone(),
		Value::Array(a) => a.iter().map(hover_text).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n"),
		Value::Object(o) => o.get("value").and_then(Value::as_str).unwrap_or("").to_owned(),
		_ => String::new(),
	}
}

// Location, Location[] or LocationLink[]
fn locations(v: &Value) -> Vec<Loc> {
	let items: Vec<&Value> = match v {
		Value::Array(a) => a.iter().collect(),
		Value::Object(_) => vec![v],
		_ => vec![],
	};
	items.into_iter().filter_map(|l| {
		let (uri, range) = match l.get("targetUri") {
			Some(u) => (u, l.get("targetSelectionRange").or_else(|| l.get("targetRange"))?),
			None => (l.get("uri")?, l.get("range")?),
		};
		let (line, col) = pos(&range["start"])?;
		Some(Loc { path: path_of(uri.as_str()?)?, line, col })
	}).collect()
}

// CompletionItem[] or {items}: sorted the way the server asked for, at most MAX_ITEMS of them
fn completions(v: &Value) -> Vec<CompItem> {
	let list = if v.is_array() { v } else { &v["items"] };
	let mut items: Vec<(String, CompItem)> = list.as_array().into_iter().flatten().filter_map(|i| {
		let label = i["label"].as_str()?.to_owned();
		let text = |v: &Value| v.as_str().map(str::to_owned);
		let insert = text(&i["textEdit"]["newText"]).or_else(|| text(&i["insertText"])).unwrap_or_else(|| label.clone());
		let filter = text(&i["filterText"]).unwrap_or_else(|| label.clone());
		let sort = text(&i["sortText"]).unwrap_or_else(|| label.clone());
		Some((sort, CompItem { label, insert, filter, kind: i["kind"].as_u64().unwrap_or(0) as u8, snippet: i["insertTextFormat"].as_u64() == Some(2) }))
	}).collect();
	items.sort_by(|a, b| a.0.cmp(&b.0));
	items.into_iter().take(MAX_ITEMS).map(|(_, i)| i).collect()
}

fn handle(s: &mut Server, docs: &HashMap<String, Doc>, msg: Value, out: &mut Vec<Event>) {
	let method = msg.get("method").and_then(Value::as_str);
	match (method, msg.get("id")) {
		// the server asks Jot something: it must be answered, or it waits for ever
		(Some(m), Some(id)) => {
			let result = match m {
				"workspace/configuration" => Value::Array(vec![Value::Null; msg["params"]["items"].as_array().map_or(0, Vec::len)]),
				"workspace/workspaceFolders" => json!([{"uri": s.root, "name": "root"}]),
				"workspace/applyEdit" => json!({"applied": false, "failureReason": "Jot does not apply edits a server sends"}),
				_ => Value::Null,      // client/registerCapability, window/workDoneProgress/create, ...
			};
			s.reply(id.clone(), result);
		}
		(Some(m), None) => match m {
			"textDocument/publishDiagnostics" => {
				let p = &msg["params"];
				let Some(path) = p["uri"].as_str().and_then(path_of) else { return };
				// diagnostics for a text that has been edited since are old news: the server is about to send new ones
				if let Some(v) = p["version"].as_i64() {
					if docs.get(&key(&path)).is_none_or(|d| d.version != v) {
						return;
					}
				}
				let list = p["diagnostics"].as_array().map(|a| a.iter().filter_map(|d| {
					let (line, col0) = pos(&d["range"]["start"])?;
					let (end_line, col1) = pos(&d["range"]["end"])?;
					Some(RawDiag { line, col0, end_line, col1, severity: d["severity"].as_u64().unwrap_or(1).clamp(1, 4) as u8, message: d["message"].as_str().unwrap_or("").to_owned() })
				}).collect()).unwrap_or_default();
				out.push(Event::Diagnostics { path, list });
			}
			"window/showMessage" if msg["params"]["type"].as_u64().is_some_and(|t| t <= 2) => {
				out.push(Event::Message(format!("{}: {}", s.name, one_line(msg["params"]["message"].as_str().unwrap_or("")))));
			}
			_ => {}
		},
		(None, Some(id)) => {
			let Some(p) = id.as_u64().and_then(|i| s.pending.remove(&i)) else { return };
			if let Some(e) = msg.get("error") {
				if matches!(e["code"].as_i64(), Some(-32801 | -32800)) {
					return;      // the text changed under the request (or it was cancelled): typing does that all the time
				}
				out.push(Event::Message(format!("E: {}: {}", s.name, one_line(e["message"].as_str().unwrap_or("error")))));
				return;
			}
			let r = &msg["result"];
			match p {
				Pending::Init => {
					let ts = &r["capabilities"]["textDocumentSync"];
					s.sync = ts.as_u64().or_else(|| ts["change"].as_u64()).unwrap_or(1) as u8;
					s.save = !ts["save"].is_null() && ts["save"] != Value::Bool(false);
					s.save_text = ts["save"]["includeText"].as_bool().unwrap_or(false);
					s.ready = true;
					s.notify("initialized", json!({}));
				}
				Pending::Definition => {
					let locs = locations(r);
					out.push(if locs.is_empty() { Event::Message("no definition found".to_owned()) } else { Event::Definition(locs) });
				}
				Pending::Hover { full } => {
					let text = hover_text(&r["contents"]);
					out.push(if text.trim().is_empty() { Event::Message("no hover information".to_owned()) } else { Event::Hover { text, full } });
				}
				Pending::Completion { seq } => out.push(Event::Completion { seq, items: completions(r) }),
				Pending::Format { path, version } => {
					let edits: Vec<RawEdit> = r.as_array().map(|a| a.iter().filter_map(|e| {
						Some(RawEdit { start: pos(&e["range"]["start"])?, end: pos(&e["range"]["end"])?, text: e["newText"].as_str()?.to_owned() })
					}).collect()).unwrap_or_default();
					out.push(Event::Format { path, version, edits });
				}
			}
		}
		(None, None) => {}
	}
}

// for the tests of main.rs: a server that is a pair of channels (what Jot sent, what the server says)
#[cfg(test)]
impl Lsp {
	pub fn attach_fake(&mut self, servers: &str) -> (Receiver<Out>, Sender<Value>) {
		self.cfgs = parse_servers(servers);
		self.slots = self.cfgs.iter().map(|_| Slot::Off).collect();
		let (tx, wrx) = mpsc::channel();
		let (rtx, rx) = mpsc::channel();
		let mut s = Server::new(None, tx, rx, "fake".to_owned());
		s.ready = true;
		s.root = "file:///tmp".to_owned();
		self.slots[0] = Slot::Running(s);
		(wrx, rtx)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::io::Cursor;

	// a server that is a pair of channels: what Jot sent comes out of the first, what it says goes into the second
	fn fake(l: &mut Lsp, slot: usize) -> (Receiver<Out>, Sender<Value>) {
		let (tx, wrx) = mpsc::channel();
		let (rtx, rx) = mpsc::channel();
		let mut s = Server::new(None, tx, rx, "fake".to_owned());
		s.ready = true;
		s.root = "file:///tmp".to_owned();
		l.slots[slot] = Slot::Running(s);
		(wrx, rtx)
	}

	fn sent(rx: &Receiver<Out>) -> Vec<Value> {
		rx.try_iter().map(|o| serde_json::from_str(&o.body()).unwrap()).collect()
	}

	fn lsp(text: &str) -> Lsp {
		let mut l = Lsp::default();
		l.cfgs = parse_servers(text);
		l.slots = l.cfgs.iter().map(|_| Slot::Off).collect();
		l
	}

	#[cfg(not(windows))]
	const P: &str = "/w/a.rs";
	#[cfg(windows)]
	const P: &str = "C:/w/a.rs";

	#[test]
	fn frames_are_read_whatever_comes_between_them() {
		let a = r#"{"id":1,"x":"é日"}"#;
		let b = r#"{"id":2}"#;
		let wire = format!("banner\n\ncontent-length: {}\r\nContent-Type: x\r\n\r\n{a}{}{b}", a.len(), frame(b));
		let mut got = Vec::new();
		read_frames(Cursor::new(wire.into_bytes()), |v| { got.push(v); true });
		assert_eq!(got.len(), 2);
		assert_eq!(got[0]["x"], "é日");                 // the length counts bytes, not chars
		assert_eq!(got[1]["id"], 2);
		let mut n = 0;
		read_frames(Cursor::new(format!("{}{}", frame(a), frame(b)).into_bytes()), |_| { n += 1; false });
		assert_eq!(n, 1);                               // the callback ends the loop
		read_frames(Cursor::new(b"Content-Length: 99\r\n\r\n{".to_vec()), |_| panic!("a cut message is not a message"));
		assert_eq!(frame("é"), "Content-Length: 2\r\n\r\né");
	}

	#[test]
	fn servers_json_is_parsed_and_matched_to_files() {
		let l = lsp("# c\nlsp rs rust-analyzer\nlsp .ts:typescript,TSX typescript-language-server --stdio  # x\nlsp bad\nnolsp rs x\nlsp Makefile make-ls\n");
		assert_eq!(l.cfgs.len(), 3);
		assert_eq!(l.cfgs[1].name(), "typescript-language-server");
		assert_eq!(l.cfg_for("/a/b/Main.RS"), Some((0, "rust".to_owned())));
		assert_eq!(l.cfg_for("/a/x.tsx"), Some((1, "typescriptreact".to_owned())));
		assert_eq!(l.cfg_for("/a/x.ts"), Some((1, "typescript".to_owned())));
		assert_eq!(l.cfg_for("/a/Makefile"), Some((2, "makefile".to_owned())));
		assert_eq!(l.cfg_for("/a/x.txt"), None);
		assert_eq!(l.cfg_for("/a/xrs"), None);
	}

	#[test]
	fn open_edit_and_close_reach_the_server_in_order() {
		let mut l = lsp("lsp rs fakels\n");
		let (out, _in) = fake(&mut l, 0);
		let mut a = Buffer::from_text("fn a() {}\n😀 x\n");
		let mut b = Buffer::from_text("other");
		l.sync(true, &mut [(P.to_owned(), &mut a), ("/w/notes.txt".to_owned(), &mut b)]);
		let m = sent(&out);
		assert_eq!(m.len(), 1);                         // notes.txt has no server
		assert_eq!(m[0]["method"], "textDocument/didOpen");
		assert_eq!(m[0]["params"]["textDocument"]["languageId"], "rust");
		assert_eq!(m[0]["params"]["textDocument"]["version"], 1);
		assert_eq!(m[0]["params"]["textDocument"]["text"], "fn a() {}\n😀 x\n");
		assert!(a.tracking() && !b.tracking());
		assert_eq!(l.doc_version(P), Some(1));

		l.sync(true, &mut [(P.to_owned(), &mut a)]);
		assert!(sent(&out).is_empty());                  // notes.txt left, but it was never followed: no didClose for it
		let mut a = Buffer::from_text("fn a() {}\n😀 x\n");
		l.sync(true, &mut [(P.to_owned(), &mut a)]);
		let m = sent(&out);                              // a new Buffer under the same name: closed and opened again
		assert_eq!(m.iter().map(|m| m["method"].as_str().unwrap()).collect::<Vec<_>>(), ["textDocument/didClose", "textDocument/didOpen"]);
		assert_eq!(l.doc_version(P), Some(2));

		// typing after the emoji: UTF-16 column 3 on line 1, in the text as it was
		let at = a.idx_at(1, 1);
		a.edit(at, 0, "ab", at, at + 2, crate::buffer::EditKind::Typing);
		a.edit(0, 2, "", 0, 0, crate::buffer::EditKind::Other);
		l.sync(true, &mut [(P.to_owned(), &mut a)]);
		let m = sent(&out);
		assert_eq!(m.len(), 1);
		assert_eq!(m[0]["method"], "textDocument/didChange");
		assert_eq!(m[0]["params"]["textDocument"]["version"], 3);
		let ch = &m[0]["params"]["contentChanges"];
		assert_eq!(ch.as_array().unwrap().len(), 2);
		assert_eq!(ch[0], json!({"range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 2}}, "text": "ab"}));
		assert_eq!(ch[1], json!({"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}, "text": ""}));

		l.sync(true, &mut [(P.to_owned(), &mut a)]);
		assert!(sent(&out).is_empty());                  // nothing changed: nothing sent
		l.saved(P, &a);
		assert!(sent(&out).is_empty());                  // this server did not ask for didSave
		if let Slot::Running(s) = &mut l.slots[0] { s.save = true; }
		l.saved(P, &a);
		assert_eq!(sent(&out)[0]["method"], "textDocument/didSave");

		l.sync(true, &mut []);                           // the buffer is gone
		assert_eq!(sent(&out)[0]["method"], "textDocument/didClose");
		assert_eq!(l.doc_version(P), None);
	}

	#[test]
	fn a_server_that_wants_the_whole_text_gets_it_and_a_large_file_is_left_alone() {
		let mut l = lsp("lsp rs fakels\n");
		let (out, _in) = fake(&mut l, 0);
		if let Slot::Running(s) = &mut l.slots[0] { s.sync = 1; }
		let mut a = Buffer::from_text("abc");
		l.sync(true, &mut [(P.to_owned(), &mut a)]);
		a.edit(1, 0, "X", 1, 2, crate::buffer::EditKind::Typing);
		l.sync(true, &mut [(P.to_owned(), &mut a)]);
		let m = sent(&out);
		assert_eq!(m[1]["params"]["contentChanges"], json!([{"text": "aXbc"}]));
		// a large file: nothing, however it is named
		let dir = std::env::temp_dir().join("jot_lsp_test");
		std::fs::create_dir_all(&dir).unwrap();
		std::fs::write(dir.join("big.rs"), "fn x() {}\n").unwrap();
		let mut big = Buffer::open_mapped(&dir.join("big.rs")).unwrap();
		let p = format!("{}/big.rs", dir.to_string_lossy().replace('\\', "/"));
		l.sync(true, &mut [(P.to_owned(), &mut a), (p, &mut big)]);
		assert!(sent(&out).is_empty() && !big.tracking());
		// switched off: everything stops, and the buffers stop recording
		l.sync(false, &mut [(P.to_owned(), &mut a)]);
		assert!(!a.tracking() && l.doc_version(P).is_none());
		assert!(matches!(l.slots[0], Slot::Off));
	}

	#[test]
	fn what_a_server_says_becomes_events() {
		let mut l = lsp("lsp rs fakels\n");
		let (out, input) = fake(&mut l, 0);
		let mut a = Buffer::from_text("let x = 1;\n");
		l.sync(true, &mut [(P.to_owned(), &mut a)]);
		let uri = uri_of(P);
		let range = |l0: u64, c0: u64, l1: u64, c1: u64| json!({"start": {"line": l0, "character": c0}, "end": {"line": l1, "character": c1}});
		// diagnostics: for the current version, and one for a text that is gone
		input.send(json!({"method": "textDocument/publishDiagnostics", "params": {"uri": uri, "version": 1, "diagnostics": [
			{"range": range(0, 4, 0, 5), "severity": 2, "message": "unused"}, {"range": range(0, 0, 1, 0), "message": "bad"}]}})).unwrap();
		input.send(json!({"method": "textDocument/publishDiagnostics", "params": {"uri": uri, "version": 7, "diagnostics": []}})).unwrap();
		// the server asks Jot things: Jot must answer
		input.send(json!({"id": 40, "method": "workspace/configuration", "params": {"items": [{}, {}]}})).unwrap();
		input.send(json!({"id": "x", "method": "client/registerCapability", "params": {}})).unwrap();
		input.send(json!({"method": "window/showMessage", "params": {"type": 1, "message": "it\nbroke"}})).unwrap();
		input.send(json!({"method": "window/showMessage", "params": {"type": 3, "message": "chatter"}})).unwrap();
		let ev = l.poll();
		assert_eq!(ev.len(), 2);
		let Event::Diagnostics { path, list } = &ev[0] else { panic!("diagnostics first") };
		assert_eq!(path, &P.replace('\\', "/"));
		assert_eq!((list.len(), list[0].severity, list[0].col0, list[1].severity, list[1].end_line), (2, 2, 4, 1, 1));
		assert!(matches!(&ev[1], Event::Message(m) if m == "fake: it broke"));
		let m = sent(&out);
		let answers: Vec<&Value> = m.iter().filter(|m| m.get("result").is_some()).collect();
		assert_eq!(answers[0], &json!({"jsonrpc": "2.0", "id": 40, "result": [null, null]}));
		assert_eq!(answers[1]["id"], "x");

		// requests and their answers
		assert!(l.request(Req::Definition, "/w/none.rs", (0, 0)).is_err());
		l.request(Req::Definition, P, (0, 4)).unwrap();
		l.request(Req::Hover { full: false }, P, (0, 4)).unwrap();
		l.request(Req::Format, P, (0, 0)).unwrap();
		let m = sent(&out);
		assert_eq!(m.iter().map(|m| m["method"].as_str().unwrap()).collect::<Vec<_>>(), ["textDocument/definition", "textDocument/hover", "textDocument/formatting"]);
		assert_eq!(m[0]["params"]["position"], json!({"line": 0, "character": 4}));
		let (d, h, f) = (m[0]["id"].clone(), m[1]["id"].clone(), m[2]["id"].clone());
		input.send(json!({"id": d, "result": [{"targetUri": "file:///w/b.rs", "targetRange": range(3, 0, 9, 0), "targetSelectionRange": range(4, 7, 4, 9)}]})).unwrap();
		input.send(json!({"id": h, "result": {"contents": [{"language": "rust", "value": "fn x()"}, "docs"]}})).unwrap();
		input.send(json!({"id": f, "result": [{"range": range(0, 0, 0, 3), "newText": "LET"}]})).unwrap();
		let ev = l.poll();
		let Event::Definition(locs) = &ev[0] else { panic!("definition") };
		assert_eq!((locs[0].line, locs[0].col), (4, 7));
		assert!(locs[0].path.ends_with("/w/b.rs"));
		assert!(matches!(&ev[1], Event::Hover { text, full: false } if text == "fn x()\n\ndocs"));
		let Event::Format { version, edits, .. } = &ev[2] else { panic!("format") };
		assert_eq!((*version, edits.len(), edits[0].text.as_str()), (1, 1, "LET"));
		// an error, an empty answer, and a server that is gone
		l.request(Req::Hover { full: true }, P, (0, 0)).unwrap();
		l.request(Req::Definition, P, (0, 0)).unwrap();
		let m = sent(&out);
		input.send(json!({"id": m[0]["id"], "error": {"code": -32601, "message": "no such\nmethod"}})).unwrap();
		input.send(json!({"id": m[1]["id"], "result": null})).unwrap();
		let ev = l.poll();
		assert!(matches!(&ev[0], Event::Message(m) if m == "E: fake: no such method"));
		assert!(matches!(&ev[1], Event::Message(m) if m == "no definition found"));
		drop(input);
		let ev = l.poll();
		assert!(matches!(&ev[0], Event::Died(m) if m.starts_with("fake stopped")));
		assert!(l.status(P).contains("stopped"));
		assert!(l.request(Req::Hover { full: false }, P, (0, 0)).is_err());
		l.sync(true, &mut [(P.to_owned(), &mut a)]);
		assert!(!a.tracking(), "nobody reads the edits of a dead server's files");
	}

	#[test]
	fn initialize_decides_how_edits_are_sent() {
		let mut l = lsp("lsp rs fakels\n");
		let (tx, out) = mpsc::channel::<Out>();
		let (input, rx) = mpsc::channel();
		let mut s = Server::new(None, tx, rx, "fake".to_owned());
		s.init(Path::new("/w"));
		l.slots[0] = Slot::Running(s);
		let mut a = Buffer::from_text("abc");
		l.sync(true, &mut [(P.to_owned(), &mut a)]);
		let m = sent(&out);
		assert_eq!(m.len(), 1);                          // only initialize: the file waits until it is answered
		assert_eq!(m[0]["method"], "initialize");
		assert_eq!(m[0]["params"]["capabilities"]["general"]["positionEncodings"], json!(["utf-16"]));
		assert!(!a.tracking() && l.status(P).contains("starting"));
		assert!(l.request(Req::Hover { full: false }, P, (0, 0)).is_err());
		input.send(json!({"id": m[0]["id"], "result": {"capabilities": {"textDocumentSync": {"change": 2, "save": {"includeText": true}}}}})).unwrap();
		l.poll();
		let m = sent(&out);
		assert_eq!(m[0]["method"], "initialized");
		l.sync(true, &mut [(P.to_owned(), &mut a)]);
		assert_eq!(sent(&out)[0]["method"], "textDocument/didOpen");
		l.saved(P, &a);
		assert_eq!(sent(&out)[0]["params"]["text"], "abc");
		assert!(l.status(P).contains("ready, this file is followed"));
		// a number instead of an object, and nothing at all
		let mut s = Server::new(None, mpsc::channel().0, mpsc::channel().1, "x".to_owned());
		for (caps, want) in [(json!({"textDocumentSync": 1}), 1), (json!({"textDocumentSync": 0}), 0), (json!({}), 1)] {
			let id = s.next_id;
			s.pending.insert(id, Pending::Init);
			handle(&mut s, &HashMap::new(), json!({"id": id, "result": {"capabilities": caps}}), &mut Vec::new());
			assert_eq!(s.sync, want);
		}
	}

	#[test]
	fn a_real_process_speaks_the_protocol() {
		// `cat` echoes what it is sent, which is a request: Jot must see it as a request of the server and answer it
		if cfg!(windows) { return; }
		let mut s = Server::spawn("cat", Path::new("/"), &[], None).unwrap();
		s.notify("x", json!({}));
		s.send(json!({"jsonrpc": "2.0", "id": 5, "method": "workspace/configuration", "params": {"items": [{}]}}));
		let got = s.rx.recv_timeout(Duration::from_secs(5)).unwrap();
		assert_eq!(got["method"], "x");
		let got = s.rx.recv_timeout(Duration::from_secs(5)).unwrap();
		assert_eq!(got["id"], 5);
		let t = Instant::now();
		s.stop();
		assert!(t.elapsed() < Duration::from_secs(2));   // cat leaves when its input ends
		// a command that does not exist ends at once: the UI hears of it
		let mut dead = Server::spawn("jot-no-such-server-xyz", Path::new("/"), &[], None).unwrap();
		assert!(matches!(dead.rx.recv_timeout(Duration::from_secs(5)), Err(mpsc::RecvTimeoutError::Disconnected)));
		assert!(dead.exit_note().contains("127"), "{}", dead.exit_note());
	}

	#[test]
	fn a_server_in_the_lsp_folder_is_found_by_its_name() {
		if cfg!(windows) { return; }
		use std::os::unix::fs::PermissionsExt;
		let cfg = std::env::temp_dir().join("jot_lsp_dir_test");
		let _ = std::fs::remove_dir_all(&cfg);
		let sub = cfg.join(LSP_DIR).join("fakepack");
		std::fs::create_dir_all(&sub).unwrap();
		let exe = sub.join("jot-test-server");
		std::fs::write(&exe, "#!/bin/sh\nexec cat\n").unwrap();
		std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
		std::fs::write(cfg.join(SERVERS_FILE), "lsp rs jot-test-server\n").unwrap();
		let mut l = Lsp::default();
		assert_eq!(l.load(&cfg), 1);
		let dirs = path_dirs(&l.dir);
		assert_eq!(dirs, vec![cfg.join(LSP_DIR), sub]);
		let mut s = Server::spawn(&l.cfgs[0].cmd, Path::new("/"), &dirs, None).unwrap();
		s.notify("x", json!({}));
		assert_eq!(s.rx.recv_timeout(Duration::from_secs(5)).unwrap()["method"], "x");   // it ran: cat echoed what it was sent
		s.stop();
		assert!(path_dirs(Path::new("")).is_empty());
	}

	#[test]
	fn starting_a_server_does_not_make_the_caller_wait() {
		if cfg!(windows) { return; }
		let dir = std::env::temp_dir().join("jot_start_test");
		std::fs::create_dir_all(&dir).unwrap();
		let p = format!("{}/a.rs", dir.to_string_lossy().replace('\\', "/"));
		let mut l = lsp("lsp rs sh -c 'sleep 0.3; exec cat'\n");         // takes a moment before it is a server
		let mut a = Buffer::from_text("abc");
		let t = Instant::now();
		l.sync(true, &mut [(p.clone(), &mut a)]);
		assert!(matches!(l.slots[0], Slot::Starting(_)) && l.status(&p).contains("starting"));
		assert!(!a.tracking());
		l.sync(true, &mut [(p.clone(), &mut a)]);           // frames go on meanwhile
		assert!(t.elapsed() < Duration::from_millis(250), "{:?}", t.elapsed());
		while matches!(l.slots[0], Slot::Starting(_)) && t.elapsed() < Duration::from_secs(10) {
			l.poll();
			std::thread::sleep(Duration::from_millis(10));
		}
		assert!(matches!(l.slots[0], Slot::Running(_)), "{}", l.status(&p));
		let mut l = lsp("lsp rs\n");
		assert!(l.cfgs.is_empty());
		l.cfgs = parse_servers("lsp rs exit 3\n");
		l.slots = vec![Slot::Off];
		l.sync(true, &mut [(p.clone(), &mut a)]);
		let t = Instant::now();
		let mut ev = Vec::new();
		while ev.is_empty() && t.elapsed() < Duration::from_secs(10) {
			ev = l.poll();
			std::thread::sleep(Duration::from_millis(10));
		}
		assert!(matches!(&ev[0], Event::Died(m) if m.starts_with("exit stopped")) || matches!(&ev[0], Event::Message(_)), "a server that ends at once is reported");
	}

	#[test]
	fn completion_answers_are_sorted_and_late_ones_are_told_apart() {
		let mut l = lsp("lsp rs fakels\n");
		let (out, input) = fake(&mut l, 0);
		let mut a = Buffer::from_text("fo");
		l.sync(true, &mut [(P.to_owned(), &mut a)]);
		sent(&out);
		l.request(Req::Completion { seq: 7 }, P, (0, 2)).unwrap();
		let m = sent(&out);
		assert_eq!(m[0]["method"], "textDocument/completion");
		assert_eq!(m[0]["params"]["position"], json!({"line": 0, "character": 2}));
		assert_eq!(m[0]["params"]["context"]["triggerKind"], 1);
		input.send(json!({"id": m[0]["id"], "result": {"isIncomplete": false, "items": [
			{"label": "zed()", "kind": 3, "sortText": "2"},
			{"label": "foo(…)", "kind": 3, "sortText": "1", "filterText": "foo", "textEdit": {"newText": "foo()", "range": {}}},
			{"label": "fob", "insertText": "fobbed", "kind": 6},
			{"nolabel": true}]}})).unwrap();
		let ev = l.poll();
		let Event::Completion { seq, items } = &ev[0] else { panic!("completion") };
		assert_eq!(*seq, 7);
		let got: Vec<(&str, &str, &str, u8)> = items.iter().map(|i| (i.label.as_str(), i.insert.as_str(), i.filter.as_str(), i.kind)).collect();
		assert_eq!(got, [("foo(…)", "foo()", "foo", 3), ("zed()", "zed()", "zed()", 3), ("fob", "fobbed", "fob", 6)]);   // by sortText, which defaults to the label
		// a bare array works too, and a server that says "content modified" is not an error to show
		l.request(Req::Completion { seq: 8 }, P, (0, 2)).unwrap();
		l.request(Req::Completion { seq: 9 }, P, (0, 2)).unwrap();
		let m = sent(&out);
		input.send(json!({"id": m[0]["id"], "error": {"code": -32801, "message": "content modified"}})).unwrap();
		input.send(json!({"id": m[1]["id"], "result": [{"label": "x"}]})).unwrap();
		let ev = l.poll();
		assert_eq!(ev.len(), 1);
		assert!(matches!(&ev[0], Event::Completion { seq: 9, items } if items.len() == 1));
	}

	#[test]
	fn a_server_that_stops_says_why_and_windows_lines_are_fixed() {
		assert_eq!(windows_line("C:/tools/jdtls/bin/jdtls.bat --x /y"), "\"C:\\tools\\jdtls\\bin\\jdtls.bat --x /y\"");
		assert_eq!(windows_line("python C:/a/b"), "\"python C:/a/b\"");
		assert_eq!(windows_line("\"C:/Program Files/x.bat\" -a"), "\"\"C:/Program Files/x.bat\" -a\"");
		if cfg!(windows) { return; }
		let dir = std::env::temp_dir().join("jot_stop_test");
		std::fs::create_dir_all(&dir).unwrap();
		let p = format!("{}/a.rs", dir.to_string_lossy().replace('\\', "/"));
		let mut l = lsp("lsp rs sh -c 'echo first >&2; echo Error: no JDK found >&2; exit 3'\n");
		let mut a = Buffer::from_text("abc");
		l.sync(true, &mut [(p.clone(), &mut a)]);
		let t = Instant::now();
		let mut ev = Vec::new();
		while !ev.iter().any(|e| matches!(e, Event::Died(_))) && t.elapsed() < Duration::from_secs(10) {
			ev.extend(l.poll());
			std::thread::sleep(Duration::from_millis(10));
		}
		let Some(Event::Died(m)) = ev.iter().find(|e| matches!(e, Event::Died(_))) else { panic!("it should be reported") };
		assert!(m.contains("exit status: 3") && m.ends_with(": Error: no JDK found"), "{m}");
	}

	#[test]
	fn a_relative_path_is_looked_for_in_the_lsp_folder() {
		let dir = std::env::temp_dir().join("jot_rel_test").join(LSP_DIR);
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(dir.join("c")).unwrap();
		std::fs::write(dir.join("c").join("srv"), "x").unwrap();
		let got = in_lsp_dir("c/srv --flag  x", &dir);
		assert_eq!(got, format!("\"{}\" --flag  x", dir.join("c").join("srv").to_string_lossy().replace('/', if cfg!(windows) { "\\" } else { "/" })));
		assert_eq!(in_lsp_dir("c/missing -a", &dir), "c/missing -a");          // not there: as it is
		assert_eq!(in_lsp_dir("srv -a", &dir), "srv -a");                      // no slash: the PATH does it
		assert_eq!(in_lsp_dir("\"c/srv\" -a", &dir), "\"c/srv\" -a");           // quoted: the user's own business
		assert_eq!(program_name("\"C:/Program Files/x/clangd.exe\" -a"), "clangd.exe");
		assert_eq!(program_name("c/clangd.exe --x"), "clangd.exe");
		assert_eq!(parse_servers("lsp c c/clangd.exe -a\n")[0].name(), "clangd.exe");
	}
}