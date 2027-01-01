// Language servers (LSP). A server is a program (rust-analyzer, clangd, pyright, ...) that Jot talks to over its
// stdin and stdout with JSON-RPC. It is told what the open files hold, and answers with diagnostics, definitions, ...
//
//   <config>/servers.lua returns a table with one entry per server (config.rs reads it):
//     { ext = "rs", cmd = "rust-analyzer" }
//     { ext = { "py", "pyi" }, cmd = "pyright-langserver --stdio" }    ("ext:languageId" when the id is not the usual one)
//     { ext = "lua", cmd = "lua-language-server --socket={port}" }     a `{port}` in the command: the server listens on a socket;
//                                                                      Jot picks a free port, starts it and connects
//     { ext = "gd", cmd = "tcp://127.0.0.1:6005" }                     connects to a server that is already running
//     { ext = "gd", cmd = "tcp://...", markers = { "project.godot" } } where this server's project root is
//
// A server starts when the first file it handles is shown, with the nearest folder above that file that has a
// .git, Cargo.toml, ... as its root. Only text held in a rope is followed: a memory-mapped large file never is.
//
// Everything is asynchronous, the UI thread never waits for a server (only at exit, at most STOP_WAIT):
//   - a reader thread parses the server's output and makes Events of the long answers (thousands of completions or
//     diagnostics), `poll` hands them to the UI
//   - a writer thread makes the JSON of the edits and owns the server's stdin, so a busy server cannot block a keystroke
//   - `sync` is called every frame with every buffer: it opens new files, sends the edits a Buffer recorded
//     (Buffer::track / take_changes, incremental sync), closes what is gone, and starts the server when it is needed
// Positions are converted by Buffer (chars <-> UTF-16 columns); Events carry the server's own numbers.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use ropey::Rope;
use serde_json::{json, Value};

use crate::buffer::{Buffer, Change};
use crate::wake::Wake;

pub const SERVERS_FILE: &str = "servers.lua";
pub const LOG_FILE: &str = "lsp.log";   // set lsplog: next to servers.lua
pub const LSP_DIR: &str = "lsp";       // in Jot's folder: the servers can live here (see path_dirs)
const LISTEN_WAIT: Duration = Duration::from_secs(15);   // how long a server that listens on a socket gets to start listening
const STOP_WAIT: Duration = Duration::from_millis(400);   // how long a server gets to exit by itself before it is killed
const MAX_ITEMS: usize = 100_000;                        // of one completion answer: Godot sends thousands (every class and function), the typed word narrows them (Completion in editor.rs)
const MAX_DIAGNOSTICS: usize = 5000;                     // more than this many of a file are not kept: a server with 50000 of them is not helped by more
const MAX_FRAME: usize = 256 << 20;                       // a message bigger than this is not a server
const ROOT_MARKERS: &[&str] = &[".git", "Cargo.toml", "package.json", "go.mod", "pyproject.toml", "pom.xml", "CMakeLists.txt", "compile_commands.json", "project.godot"];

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

// what a completion entry does to the text, in the positions of the text the server was asked about
pub struct CompEdit {
	pub at: (usize, usize),                // where the caret was
	pub range: Option<(usize, usize)>,     // the columns of that line that `insert` replaces; None: the word typed so far
	pub extra: Vec<RawEdit>,               // changes elsewhere, such as an import
}

// one entry of a completion answer
#[derive(Default)]
pub struct CompItem {
	pub label: String,       // what the list shows
	pub insert: String,      // what replaces the word typed so far
	pub filter: String,      // what the typed letters are compared with
	pub lower: String,       // ... in lowercase
	pub snippet: bool,       // insert is a snippet: $1, ${2:name}, $0 (see parse_snippet in editor.rs)
	pub edit: Option<Box<CompEdit>>,
	pub kind: char,          // f function, v variable, p field or property, c constant, t type, m module, k keyword...
}

// the letter the list shows before an entry, for a CompletionItemKind
fn comp_kind(kind: u64) -> char {
	match kind {
		2 | 3 | 4 => 'f',      // method, function, constructor
		5 | 10 => 'p',         // field, property
		6 => 'v',
		7 | 8 | 22 | 25 => 't',   // class, interface, struct, type parameter
		9 => 'm',
		13 | 20 => 'e',        // enum, enum member
		14 => 'k',
		15 => 's',
		21 => 'c',
		_ => '-',
	}
}

pub struct RawEdit {
	pub start: (usize, usize),
	pub end: (usize, usize),
	pub text: String,
}

// one step of what a rename or a code action does to the files
pub enum FileOp {
	// `version`: of the text that the positions are in; 0: the file was not followed; None: the server did not say
	Edit { path: String, version: Option<i64>, edits: Vec<RawEdit> },
	Create { path: String, may_exist: bool },
	Rename { from: String, to: String },          // a file or a folder
}

// What the server knew when it was asked: its index in `slots`, and the version of every file it follows. Positions in an
// answer are only good for these versions.
#[derive(Clone)]
pub struct Basis {
	slot: usize,
	versions: HashMap<String, i64>,      // by key(path)
}

// an entry of the list that :action shows
pub struct Action {
	pub title: String,
	pub kind: char,          // q quick fix, r refactoring, s for the whole file, - anything else
	json: Value,
}

pub enum Event {
	Diagnostics { path: String, list: Vec<RawDiag> },     // in the order of the text
	Definition(Vec<Loc>),
	Hover { text: String, full: bool },
	Format { path: String, version: i64, edits: Vec<RawEdit> },
	Completion { seq: u64, items: Vec<CompItem> },
	Actions { list: Vec<Action>, basis: Basis },
	// Change these files, then tell the server with `edited` (`then` says what). `ops` is an error when Jot cannot do all of it.
	Edit { title: String, ops: Result<Vec<FileOp>, String>, then: Then },
	Message(String),      // something to show (an error from a server, or its window/showMessage)
	Died(String),
}

// what the server is to hear once the files are changed
pub enum Then {
	Nothing,
	Run { slot: usize, command: Value },      // the second half of a code action
	Reply { slot: usize, id: Value },         // the server asked for the change itself (workspace/applyEdit)
}

pub enum Req {
	Definition,
	Hover { full: bool },
	Format { size: usize, spaces: bool },      // how wide one level is, and what it is made of
	Completion { seq: u64 },     // seq: the owner's number for it, so that an old answer can be told from the new one
	Rename(String),              // the new name
	Actions { end: (usize, usize) },      // for the text from the position to `end`
}

enum Pending {
	Init,
	Definition,
	Hover { full: bool },
	Format { path: String, version: i64 },
	Completion { seq: u64, at: (usize, usize) },     // at: the position it was asked for
	Rename { name: String, basis: Basis },
	Actions(Basis),
	Resolve(Basis),        // the rest of a code action that came without its edit
	Command,
}

type Asked = Arc<Mutex<HashMap<u64, Pending>>>;      // what was asked and not answered yet, by request id

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
	m.lock().unwrap_or_else(|e| e.into_inner())
}

// a problem as the server sent it (its first and last line, and the JSON): a request for code actions gives it back
type SentDiag = (usize, usize, String);

// what the reader thread hands to `poll`
enum Said {
	Event(Event),
	Diagnostics { path: String, version: Option<i64>, list: Vec<RawDiag>, raw: Vec<SentDiag> },
	Msg(Value),           // everything else, which is short
	Ended(String),        // the server is gone, with the last thing it said on stderr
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
	Edits { uri: String, version: i64, changes: Vec<Change> },     // didChange with what was typed
	LooseRust { path: String, detached: Arc<Mutex<Vec<String>>> },  // about to be opened: does it belong to a Cargo project?
	Save { uri: String, text: Rope },                         // didSave with the text
}

impl Out {
	// None: there is nothing to send after all
	pub fn body(self) -> Option<String> {
		let note = |method: &str, params: Value| json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string();
		Some(match self {
			Out::Body(b) => b,
			Out::Edits { uri, version, changes } => {
				let content: Vec<Value> = changes.iter().map(change_json).collect();
				note("textDocument/didChange", json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": content}))
			}
			Out::LooseRust { path, detached } => {
				if !rust_alone(&path) {
					return None;
				}
				// rust-analyzer only analyses such a file when it is named in its detachedFiles setting
				let mut all = locked(&detached);
				if !all.contains(&path) {
					all.push(path);
				}
				note("workspace/didChangeConfiguration", json!({"settings": {"rust-analyzer": {"detachedFiles": *all}}}))
			}
			Out::Open { uri, lang, version, text } => note("textDocument/didOpen", json!({"textDocument": {"uri": uri, "languageId": lang, "version": version, "text": text.to_string()}})),
			Out::Whole { uri, version, text } => note("textDocument/didChange", json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": [{"text": text.to_string()}]})),
			Out::Save { uri, text } => note("textDocument/didSave", json!({"textDocument": {"uri": uri}, "text": text.to_string()})),
		})
	}
}

// the last lines a server wrote to its stderr: what it says when it stops
#[derive(Default)]
struct Tail {
	lines: Mutex<Vec<String>>,
	done: AtomicBool,        // stderr ended
}

impl Tail {
	// the last thing it said (it gets a moment to finish saying it)
	fn last_words(&self) -> String {
		let t = Instant::now();
		while !self.done.load(Ordering::Acquire) && t.elapsed() < Duration::from_millis(150) {
			std::thread::sleep(Duration::from_millis(10));
		}
		let lines = self.lines.lock().unwrap_or_else(|e| e.into_inner());
		lines.last().map(|l| format!(": {l}")).unwrap_or_default()
	}
}

// the last messages that went to and came from a server, shortened: what :lsp log shows
// With `set lsplog` every line is also appended to a file (`file`: its path and the server's name).
#[derive(Default)]
struct Log {
	lines: Mutex<Vec<String>>,
	file: Mutex<Option<(PathBuf, String)>>,
}

impl Log {
	const KEEP: usize = 80;
	const WIDTH: usize = 1500;       // characters of a message that are kept

	fn add(&self, way: &str, text: &str) {
		let mut line: String = text.chars().take(Self::WIDTH).collect();
		if text.chars().count() > Self::WIDTH {
			line.push('…');
		}
		if let Some((path, name)) = &*self.file.lock().unwrap_or_else(|e| e.into_inner()) {
			let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
			let day = now.as_secs() % 86400;
			let stamp = format!("{:02}:{:02}:{:02}.{:03}", day / 3600, day / 60 % 60, day % 60, now.subsec_millis());     // UTC
			if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
				let _ = writeln!(f, "{stamp} {name} {way} {line}");
			}
		}
		let mut l = self.lines.lock().unwrap_or_else(|e| e.into_inner());
		l.push(format!("{way} {line}"));
		if l.len() > Self::KEEP {
			l.remove(0);
		}
	}

	fn set_file(&self, to: Option<(PathBuf, String)>) {
		*self.file.lock().unwrap_or_else(|e| e.into_inner()) = to;
	}

	// a long message (the text of a file) is named by its method and file, and its size
	fn brief(body: &str) -> String {
		if body.len() <= Self::WIDTH {
			return body.to_owned();
		}
		let after = |key: &str| body.split_once(key).map(|(_, r)| r.split('"').next().unwrap_or("").to_owned());
		let Some(method) = after("\"method\":\"") else { return body.to_owned() };      // an answer: its beginning is shown (add cuts it)
		format!("{method} {} ({} bytes)", after("\"uri\":\"").unwrap_or_default(), body.len())
	}

	// an answer with a long list in it says how long
	fn add_value(&self, way: &str, v: &Value) {
		let list = if v["result"].is_array() { &v["result"] } else { &v["result"]["items"] };
		match list.as_array() {
			Some(a) if a.len() > 3 => self.add(way, &format!("{{\"id\": {}, \"result\": a list of {} items, the first: {}}}", v["id"], a.len(), a[0])),
			_ => self.add(way, &Self::brief(&v.to_string())),
		}
	}
}

fn free_port() -> io::Result<u16> {
	Ok(TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

// connects, trying again while the server (`child`, when Jot started it) is still starting up
fn connect(addr: impl ToSocketAddrs, mut child: Option<&mut Child>, tail: &Tail, wait: Duration) -> io::Result<TcpStream> {
	let addrs: Vec<_> = addr.to_socket_addrs()?.collect();
	let t = Instant::now();
	loop {
		for a in &addrs {
			if let Ok(s) = TcpStream::connect_timeout(a, Duration::from_millis(500)) {
				let _ = s.set_nodelay(true);
				return Ok(s);
			}
		}
		let gone = child.as_mut().and_then(|c| c.try_wait().ok().flatten());
		if gone.is_some() || t.elapsed() >= wait {
			let why = gone.map_or_else(|| "nothing is listening there".to_owned(), |st| format!("stopped ({st}) before it listened"));
			return Err(io::Error::other(format!("{why}{}", tail.last_words())));
		}
		std::thread::sleep(Duration::from_millis(50));
	}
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
	rx: Receiver<Said>,                // what the reader thread got
	next_id: u64,
	ready: bool,                       // initialize was answered
	sync: u8,                          // textDocumentSync: 0 none, 1 whole text, 2 incremental
	save: bool,                        // wants didSave
	save_text: bool,                   // ... with the text in it
	root: String,                      // uri
	caps: Value,                       // what the server can do (its answer to initialize)
	pending: Asked,
	name: String,                      // first word of the command, for messages
	stopped: bool,
	log: Arc<Log>,                     // the last messages in both directions, for :lsp log
	detached: Arc<Mutex<Vec<String>>>, // rust files that belong to no Cargo project: rust-analyzer is told to take them on their own
}

impl Server {
	// `extra`: folders searched for the command before the system's PATH
	// Three ways to reach a server: its stdin and stdout (the usual one); a socket it listens on, when the command has a
	// `{port}` in it (Jot starts it, then connects); `tcp://host:port` as the command (Jot only connects).
	fn spawn(cmd: &str, root: &Path, extra: &[PathBuf], ctx: Option<Wake>) -> io::Result<Self> {
		let cmd = cmd.trim();
		let tail = Arc::new(Tail::default());
		if let Some(addr) = cmd.strip_prefix("tcp://") {
			let sock = connect(addr, None, &tail, Duration::from_secs(2))?;
			return Self::wire(None, tail, sock, ctx, cmd.to_owned());
		}
		let port = if cmd.contains("{port}") { Some(free_port()?) } else { None };
		let cmd = &port.map_or_else(|| cmd.to_owned(), |p| cmd.replace("{port}", &p.to_string()));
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
		let pipe = if port.is_some() { Stdio::null } else { Stdio::piped };      // a socket server has no use for them
		c.current_dir(root).stdin(pipe()).stdout(pipe()).stderr(Stdio::piped());
		let mut child = c.spawn()?;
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
		let name = program_name(cmd);
		if let Some(p) = port {
			return match connect(("127.0.0.1", p), Some(&mut child), &tail, LISTEN_WAIT) {
				Ok(sock) => Self::wire(Some(child), tail, sock, ctx, name),
				Err(e) => {
					let _ = child.kill();
					let _ = child.wait();
					Err(e)
				}
			};
		}
		let (stdin, stdout) = (child.stdin.take().expect("stdin was piped"), child.stdout.take().expect("stdout was piped"));
		Self::start_threads(Some(child), tail, stdout, stdin, None, ctx, name)
	}

	fn wire(child: Option<Child>, tail: Arc<Tail>, sock: TcpStream, ctx: Option<Wake>, name: String) -> io::Result<Self> {
		let (r, end) = (sock.try_clone()?, sock.try_clone()?);
		Self::start_threads(child, tail, r, sock, Some(end), ctx, name)
	}

	// `end`: a socket is closed when the writer is done, so the reader (and the server) see the end of it
	fn start_threads(child: Option<Child>, tail: Arc<Tail>, r: impl Read + Send + 'static, mut w: impl Write + Send + 'static,
		end: Option<TcpStream>, ctx: Option<Wake>, name: String) -> io::Result<Self> {
		let log = Arc::new(Log::default());
		let (tx, wrx) = mpsc::channel::<Out>();
		let wlog = log.clone();
		std::thread::spawn(move || {
			for out in wrx {
				let Some(body) = out.body() else { continue };
				wlog.add("->", &Log::brief(&body));
				if w.write_all(frame(&body).as_bytes()).and_then(|_| w.flush()).is_err() {
					break;
				}
			}
			if let Some(s) = end {
				let _ = s.shutdown(Shutdown::Both);
			}
		});
		let (rtx, rx) = mpsc::channel();
		let rlog = log.clone();
		let pending = Asked::default();
		let asked = pending.clone();
		std::thread::spawn(move || {
			let wake = || {
				if let Some(c) = &ctx {
					c.now();
				}
			};
			read_frames(BufReader::new(r), |v| {
				rlog.add_value("<-", &v);
				let ok = rtx.send(digest(v, &asked)).is_ok();
				wake();
				ok
			});
			let _ = rtx.send(Said::Ended(tail.last_words()));
			wake();                      // so the UI notices that the server is gone
		});
		let mut s = Self::new(child, tx, rx, name);
		s.pending = pending;
		s.log = log;
		Ok(s)
	}

	fn new(child: Option<Child>, tx: Sender<Out>, rx: Receiver<Said>, name: String) -> Self {
		Self {
			child, tx: Some(tx), rx, next_id: 1, ready: false, sync: 2, save: false, save_text: false,
			root: String::new(), caps: Value::Null, pending: Asked::default(), name, stopped: false, log: Arc::default(), detached: Arc::default(),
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
		locked(&self.pending).insert(id, p);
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
				"workspace": {"configuration": true, "workspaceFolders": true, "applyEdit": true,
					"workspaceEdit": {"documentChanges": true, "resourceOperations": ["create", "rename"], "failureHandling": "abort"}},
				"window": {"showMessage": {}},
				"textDocument": {
					"synchronization": {"didSave": true},
					"publishDiagnostics": {"versionSupport": true},
					"hover": {"contentFormat": ["plaintext", "markdown"]},
					"definition": {"linkSupport": true},
					"formatting": {},
					"completion": {"completionItem": {"snippetSupport": true}},
					"rename": {},
					"codeAction": {
						"codeActionLiteralSupport": {"codeActionKind": {"valueSet": ["", "quickfix", "refactor", "refactor.extract", "refactor.inline", "refactor.rewrite", "source", "source.organizeImports", "source.fixAll"]}},
						"isPreferredSupport": true,
						"dataSupport": true,
						"resolveSupport": {"properties": ["edit"]},
					},
				},
			},
		});
		self.request("initialize", params, Pending::Init);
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

// ---------------------------------------------------------------- the servers of servers.lua

struct Cfg {
	exts: Vec<(String, String)>,       // (extension or whole file name, language id), lowercase
	cmd: String,
	markers: Vec<String>,              // files or folders that mark a project's root; empty: ROOT_MARKERS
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

// a server as the configuration names it: exts are "rs" or "ts:typescript" (with the language id)
#[derive(Debug)]
pub struct ServerDef {
	pub exts: Vec<String>,
	pub cmd: String,
	pub markers: Vec<String>,
}

impl From<ServerDef> for Cfg {
	fn from(s: ServerDef) -> Self {
		let exts = s.exts.iter().map(|e| {
			let e = e.trim_start_matches('.').to_lowercase();
			match e.split_once(':') {
				Some((x, lang)) => (x.to_owned(), lang.to_owned()),
				None => (e.clone(), default_lang(&e)),
			}
		}).collect();
		Cfg { exts, cmd: s.cmd, markers: s.markers }
	}
}

// A line of the old servers.jot (config/migrate.rs, and the tests): `lsp rs,rsx rust-analyzer`,
// `lsp gd markers=project.godot,.git tcp://127.0.0.1:6005`, `lsp ts:typescript,tsx:typescriptreact typescript-language-server --stdio`
pub fn parse_server(line: &str) -> Option<ServerDef> {
	let (key, rest) = line.trim().split_once(char::is_whitespace)?;
	if key != "lsp" {
		return None;
	}
	let (exts, mut cmd) = rest.trim().split_once(char::is_whitespace)?;
	let mut markers = Vec::new();
	while let Some(m) = cmd.trim_start().strip_prefix("markers=") {
		let (list, after) = m.split_once(char::is_whitespace).unwrap_or((m, ""));
		markers.extend(list.split(',').filter(|m| !m.is_empty()).map(str::to_owned));
		cmd = after;
	}
	let exts: Vec<String> = exts.split(',').filter(|e| !e.is_empty()).map(str::to_owned).collect();
	let cmd = cmd.trim();
	(!exts.is_empty() && !cmd.is_empty()).then(|| ServerDef { exts, cmd: cmd.to_owned(), markers })
}

#[cfg(test)]
fn parse_servers(text: &str) -> Vec<Cfg> {
	text.lines().filter_map(|l| parse_server(l.split('#').next()?)).map(Cfg::from).collect()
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
	problems: Vec<SentDiag>,
}

#[derive(Default)]
pub struct Lsp {
	cfgs: Vec<Cfg>,
	slots: Vec<Slot>,                  // one per cfg
	docs: HashMap<String, Doc>,        // by key(path)
	queued: Vec<Event>,                // for the next poll
	ctx: Option<Wake>,        // so the reader threads can wake the window
	dir: PathBuf,                      // <config>/lsp
	log_file: Option<PathBuf>,         // set lsplog: where the messages to and from the servers are written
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

// the nearest folder at or above the file's that holds one of the server's `markers`; else one that holds one of the
// ROOT_MARKERS; else the file's folder
fn root_of(path: &str, markers: &[String]) -> PathBuf {
	let dir = Path::new(path).parent().unwrap_or(Path::new("."));
	let near = |has: &dyn Fn(&Path) -> bool| dir.ancestors().find(|d| has(d)).map(Path::to_path_buf);
	near(&|d| markers.iter().any(|m| d.join(m).exists()))
		.or_else(|| near(&|d| ROOT_MARKERS.iter().any(|m| d.join(m).exists())))
		.unwrap_or_else(|| dir.to_path_buf())
}

// a rust file with no Cargo.toml (or rust-project.json) in its folder or above it
fn rust_alone(path: &str) -> bool {
	let dir = Path::new(path).parent().unwrap_or(Path::new("."));
	!dir.ancestors().any(|d| d.join("Cargo.toml").exists() || d.join("rust-project.json").exists())
}

fn change_json(c: &Change) -> Value {
	json!({
		"range": {"start": {"line": c.start.0, "character": c.start.1}, "end": {"line": c.end.0, "character": c.end.1}},
		"text": c.text,
	})
}

impl Lsp {
	pub fn set_ctx(&mut self, ctx: &Wake) {
		if self.ctx.is_none() {
			self.ctx = Some(ctx.clone());
		}
	}

	// Use these servers from now on; running ones are stopped. Returns how many there are.
	pub fn load(&mut self, config_dir: &Path, servers: Vec<ServerDef>) -> usize {
		self.stop_all();
		self.dir = config_dir.join(LSP_DIR);
		self.cfgs = servers.into_iter().map(Cfg::from).collect();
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
		let (cmd, dir, path, ctx) = (self.cfgs[slot].cmd.clone(), self.dir.clone(), path.to_owned(), self.ctx.clone());
		let markers = self.cfgs[slot].markers.clone();
		let log_file = self.log_file.clone();
		let (tx, rx) = mpsc::channel();
		std::thread::spawn(move || {
			let root = root_of(&path, &markers);
			let made = Server::spawn(&in_lsp_dir(&cmd, &dir), &root, &path_dirs(&dir), ctx.clone()).map(|mut s| {
				s.log.set_file(log_file.map(|p| (p, s.name.clone())));      // before the first message
				s.init(&root);
				s
			});
			let _ = tx.send(made.map_err(|e| e.to_string()));
			if let Some(c) = ctx {
				c.now();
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
		for (path, buf) in files.iter_mut() {
			self.sync_file(path, buf);
		}
		let open: HashSet<String> = files.iter().map(|(path, _)| key(path)).collect();
		let gone: Vec<String> = self.docs.keys().filter(|k| !open.contains(*k)).cloned().collect();
		for k in gone {
			self.close_doc(&k);
		}
	}

	fn sync_file(&mut self, path: &str, buf: &mut Buffer) {
		let k = key(path);
		let Some((slot, lang)) = self.cfg_for(path) else { return };
		if buf.rope().is_none() {          // a large file is never followed
			self.close_doc(&k);
			return;
		}
		if matches!(self.slots[slot], Slot::Off) {
			self.start(slot, path);
		}
		let Slot::Running(s) = &mut self.slots[slot] else {
			if buf.tracking() {
				buf.track(false);          // nobody reads what it records
			}
			return;
		};
		let uri = uri_of(path);
		if !s.ready || uri.is_empty() {
			return;
		}
		let d = self.docs.entry(k).or_insert_with(|| Doc { slot, uri, version: 0, open: false, problems: Vec::new() });
		d.slot = slot;
		if d.open && !buf.tracking() {     // the buffer was replaced under this name (:e)
			s.notify("textDocument/didClose", json!({"textDocument": {"uri": d.uri}}));
			d.open = false;
		}
		if !d.open && lang == "rust" && !locked(&s.detached).iter().any(|p| p == path) {
			s.send_out(Out::LooseRust { path: path.to_owned(), detached: s.detached.clone() });
		}
		if !d.open {
			d.version += 1;
			buf.track(true);               // together with the text it starts from
			s.send_out(Out::Open { uri: d.uri.clone(), lang, version: d.version, text: buf.rope().cloned().unwrap_or_default() });
			d.open = true;
			return;
		}
		let changes = buf.take_changes();
		if changes.is_empty() || s.sync == 0 {
			return;
		}
		d.version += 1;
		if s.sync == 1 {                   // a server that wants the whole text
			s.send_out(Out::Whole { uri: d.uri.clone(), version: d.version, text: buf.rope().cloned().unwrap_or_default() });
		} else {
			s.send_out(Out::Edits { uri: d.uri.clone(), version: d.version, changes });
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
				None => "no language server for this file (see servers.lua)".to_owned(),
				Some(_) => "this file is not followed by its language server yet (:lsp shows why)".to_owned(),
			});
		};
		let Some(Slot::Running(s)) = self.slots.get_mut(d.slot) else { return Err("the language server is not running (:lsp restart)".to_owned()) };
		if !s.ready {
			return Err("the language server is still starting".to_owned());
		}
		if let Some((can, what)) = match req {
			Req::Rename(_) => Some(("renameProvider", "rename")),
			Req::Actions { .. } => Some(("codeActionProvider", "suggest code actions")),
			_ => None,
		} && matches!(s.caps[can], Value::Null | Value::Bool(false)) {
			return Err(format!("{} cannot {what}", s.name));
		}
		let basis = || Basis { slot: d.slot, versions: self.docs.iter().filter(|(_, o)| o.open && o.slot == d.slot).map(|(k, o)| (k.clone(), o.version)).collect() };
		let td = json!({"uri": d.uri});
		let at = json!({"textDocument": td, "position": {"line": pos.0, "character": pos.1}});
		match req {
			Req::Completion { seq } => {
				let mut p = at;
				p["context"] = json!({"triggerKind": 1});
				s.request("textDocument/completion", p, Pending::Completion { seq, at: pos });
			}
			Req::Definition => s.request("textDocument/definition", at, Pending::Definition),
			Req::Hover { full } => s.request("textDocument/hover", at, Pending::Hover { full }),
			Req::Format { size, spaces } => {
				let p = json!({"textDocument": td, "options": {"tabSize": size, "insertSpaces": spaces}});
				s.request("textDocument/formatting", p, Pending::Format { path: path.to_owned(), version: d.version });
			}
			Req::Rename(name) => {
				let mut p = at;
				p["newName"] = json!(name);
				s.request("textDocument/rename", p, Pending::Rename { name, basis: basis() });
			}
			Req::Actions { end } => {
				let near: Vec<Value> = d.problems.iter().filter(|(from, to, _)| *from <= end.0 && *to >= pos.0).filter_map(|p| serde_json::from_str(&p.2).ok()).collect();
				let p = json!({"textDocument": td, "range": {"start": at["position"], "end": {"line": end.0, "character": end.1}}, "context": {"diagnostics": near, "triggerKind": 1}});
				s.request("textDocument/codeAction", p, Pending::Actions(basis()));
			}
		}
		Ok(())
	}

	// Do what a code action says. One that came without its edit is completed by the server first.
	pub fn act(&mut self, action: Action, basis: Basis) {
		let Some(Slot::Running(s)) = self.slots.get_mut(basis.slot) else { return };
		let a = action.json;
		if a["edit"].is_null() && !a["command"].is_string() && s.caps["codeActionProvider"]["resolveProvider"] == true {
			return s.request("codeAction/resolve", a, Pending::Resolve(basis));
		}
		self.queued.push(action_event(&a, &basis));
	}

	// The files of an Event::Edit are changed (call `sync` first, so that the server has the edits), or `failed` says why not.
	pub fn edited(&mut self, then: Then, failed: Option<&str>) {
		match then {
			Then::Nothing => {}
			Then::Run { slot, command } => {
				if let (None, Some(Slot::Running(s))) = (failed, self.slots.get_mut(slot)) {
					s.request("workspace/executeCommand", json!({"command": command["command"], "arguments": command["arguments"].as_array().cloned().unwrap_or_default()}), Pending::Command);
				}
			}
			Then::Reply { slot, id } => {
				if let Some(Slot::Running(s)) = self.slots.get(slot) {
					s.reply(id, failed.map_or_else(|| json!({"applied": true}), |why| json!({"applied": false, "failureReason": why})));
				}
			}
		}
	}

	// one line about the server of a file, for :lsp
	pub fn status(&self, path: &str) -> String {
		let Some((slot, _)) = self.cfg_for(path) else { return "no language server for this file (servers.lua)".to_owned() };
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

	// `set lsplog` / `set nolsplog`: the file starts empty each time it is turned on; servers that run follow at once
	pub fn set_log_file(&mut self, to: Option<PathBuf>) {
		if let Some(p) = &to {
			let _ = std::fs::write(p, "");
		}
		for slot in &self.slots {
			if let Slot::Running(s) = slot {
				s.log.set_file(to.clone().map(|p| (p, s.name.clone())));
			}
		}
		self.log_file = to;
	}

	// the last messages between Jot and the server of a file, for :lsp log
	pub fn log(&self, path: &str) -> Option<String> {
		let (slot, _) = self.cfg_for(path)?;
		let Slot::Running(s) = &self.slots[slot] else { return None };
		let l = s.log.lines.lock().unwrap_or_else(|e| e.into_inner());
		Some(l.join("\n"))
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
				let mut gone = None;
				loop {
					match s.rx.try_recv() {
						Ok(Said::Event(e)) => out.push(e),
						// diagnostics for a text that has been edited since are old news: the server is about to send new ones
						Ok(Said::Diagnostics { path, version: Some(v), .. }) if docs.get(&key(&path)).is_none_or(|d| d.version != v) => {}
						Ok(Said::Diagnostics { path, list, raw, .. }) => {
							if let Some(d) = docs.get_mut(&key(&path)) {
								d.problems = raw;
							}
							out.push(Event::Diagnostics { path, list });
						}
						Ok(Said::Msg(m)) => handle(s, i, m, &mut out),
						Err(TryRecvError::Empty) => break,
						Ok(Said::Ended(words)) => gone = Some(words),
						Err(TryRecvError::Disconnected) => {
							gone.get_or_insert_default();
							break;
						}
					}
				}
				if let Some(words) = gone {
					let note = s.exit_note();
					died = Some((format!("{} stopped{note}", s.name), words));
				}
			}
			if let Some((why, words)) = died {
				*slot = Slot::Failed(format!("{why}{words}"));
				for d in docs.values_mut().filter(|d| d.slot == i) {
					d.open = false;
				}
				out.push(Event::Died(format!("{why}, :lsp restart starts it again{words}")));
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

// CompletionItem[] or {items}: sorted the way the server asked for, at most MAX_ITEMS of them (not cut before the typed
// word has chosen: a server may leave the filtering to the client)
fn completions(v: &Value, at: (usize, usize)) -> Vec<CompItem> {
	let list = if v.is_array() { v } else { &v["items"] };
	let mut items: Vec<(String, CompItem)> = list.as_array().into_iter().flatten().filter_map(|i| {
		let label = i["label"].as_str()?.to_owned();
		let text = |v: &Value| v.as_str().map(str::to_owned);
		let insert = text(&i["textEdit"]["newText"]).or_else(|| text(&i["insertText"])).unwrap_or_else(|| label.clone());
		let filter = text(&i["filterText"]).unwrap_or_else(|| label.clone());
		let sort = text(&i["sortText"]).unwrap_or_else(|| label.clone());
		let lower = filter.to_lowercase();
		Some((sort, CompItem { label, insert, filter, lower, edit: comp_edit(i, at), kind: comp_kind(i["kind"].as_u64().unwrap_or(0)), snippet: i["insertTextFormat"].as_u64() == Some(2) }))
	}).collect();
	items.sort_by(|a, b| a.0.cmp(&b.0));
	items.into_iter().take(MAX_ITEMS).map(|(_, i)| i).collect()
}

fn comp_edit(item: &Value, at: (usize, usize)) -> Option<Box<CompEdit>> {
	// around the caret and on its line, as the protocol wants it
	let range = text_edit(&item["textEdit"]).map(|e| (e.start, e.end)).filter(|(a, b)| a.0 == at.0 && b.0 == at.0 && a.1 <= at.1 && at.1 <= b.1);
	let extra: Vec<RawEdit> = item["additionalTextEdits"].as_array().into_iter().flatten().filter_map(text_edit).collect();
	(range.is_some() || !extra.is_empty()).then(|| Box::new(CompEdit { at, range: range.map(|(a, b)| (a.1, b.1)), extra }))
}

fn text_edit(e: &Value) -> Option<RawEdit> {
	Some(RawEdit { start: pos(&e["range"]["start"])?, end: pos(&e["range"]["end"])?, text: e["newText"].as_str()?.to_owned() })
}

// A WorkspaceEdit, as steps in the order they are to be done. An error if there is anything in it that Jot does not
// understand: half of a rename is worse than none.
fn file_ops(v: &Value, basis: Option<&Basis>) -> Result<Vec<FileOp>, String> {
	let bad = || "the server sent a change that Jot does not understand".to_owned();
	let path = |uri: &Value| uri.as_str().and_then(path_of).ok_or_else(bad);
	let edit = |uri: &Value, version: &Value, edits: &Value| {
		let path = path(uri)?;
		let version = version.as_i64().or_else(|| basis.map(|b| b.versions.get(&key(&path)).copied().unwrap_or(0)));
		let edits = edits.as_array().ok_or_else(bad)?.iter().map(|e| text_edit(e).ok_or_else(bad)).collect::<Result<_, _>>()?;
		Ok(FileOp::Edit { path, version, edits })
	};
	if let Some(steps) = v["documentChanges"].as_array() {
		return steps.iter().map(|c| match c["kind"].as_str() {
			None => edit(&c["textDocument"]["uri"], &c["textDocument"]["version"], &c["edits"]),
			Some("create") => Ok(FileOp::Create { path: path(&c["uri"])?, may_exist: c["options"]["ignoreIfExists"] == true }),
			Some("rename") => Ok(FileOp::Rename { from: path(&c["oldUri"])?, to: path(&c["newUri"])? }),
			Some(other) => Err(format!("the server wants to {other} a file, which Jot does not do")),
		}).collect();
	}
	v["changes"].as_object().into_iter().flatten().map(|(uri, edits)| edit(&json!(uri), &Value::Null, edits)).collect()
}

// a code action: a change to files, then a command for the server (either may be missing); or only a command (its name is a text)
fn action_event(a: &Value, basis: &Basis) -> Event {
	let command = if a["command"].is_string() { a } else { &a["command"] };
	let then = if command.is_object() { Then::Run { slot: basis.slot, command: command.clone() } } else { Then::Nothing };
	Event::Edit { title: one_line(a["title"].as_str().unwrap_or("")), ops: file_ops(&a["edit"], Some(basis)), then }
}

// the problems of one file
fn diagnostics(p: &Value) -> Said {
	let Some(path) = p["uri"].as_str().and_then(path_of) else { return Said::Msg(Value::Null) };
	let mut raw = Vec::new();
	let mut list: Vec<RawDiag> = p["diagnostics"].as_array().into_iter().flatten().filter_map(|d| {
		let (line, col0) = pos(&d["range"]["start"])?;
		let (end_line, col1) = pos(&d["range"]["end"])?;
		if raw.len() < MAX_DIAGNOSTICS {
			raw.push((line, end_line, d.to_string()));
		}
		Some(RawDiag { line, col0, end_line, col1, severity: d["severity"].as_u64().unwrap_or(1).clamp(1, 4) as u8, message: d["message"].as_str().unwrap_or("").to_owned() })
	}).collect();
	list.sort_by_key(|d| (d.line, d.col0));
	list.truncate(MAX_DIAGNOSTICS);
	Said::Diagnostics { path, version: p["version"].as_i64(), list, raw }
}

// Runs on the reader thread: what can be long is made into what the UI needs here, and the JSON is freed here too.
fn digest(msg: Value, asked: &Asked) -> Said {
	if msg["method"] == "textDocument/publishDiagnostics" {
		return diagnostics(&msg["params"]);
	}
	if msg.get("method").is_some() || msg.get("error").is_some() {
		return Said::Msg(msg);
	}
	let asked = {
		let mut asked = locked(asked);
		let id = msg["id"].as_u64().filter(|id| !matches!(asked.get(id), Some(Pending::Init)));
		id.and_then(|id| asked.remove(&id))
	};
	let r = &msg["result"];
	Said::Event(match asked {
		None | Some(Pending::Init) => return Said::Msg(msg),
		Some(Pending::Definition) => {
			let locs = locations(r);
			if locs.is_empty() { Event::Message("no definition found".to_owned()) } else { Event::Definition(locs) }
		}
		Some(Pending::Hover { full }) => {
			let text = hover_text(&r["contents"]);
			if text.trim().is_empty() { Event::Message("no hover information".to_owned()) } else { Event::Hover { text, full } }
		}
		Some(Pending::Completion { seq, at }) => Event::Completion { seq, items: completions(r, at) },
		Some(Pending::Format { path, version }) => {
			let edits = r.as_array().into_iter().flatten().filter_map(text_edit).collect();
			Event::Format { path, version, edits }
		}
		Some(Pending::Rename { name, basis }) => {
			let ops = file_ops(r, Some(&basis));
			if ops.as_ref().is_ok_and(Vec::is_empty) { Event::Message("nothing to rename here".to_owned()) } else { Event::Edit { title: format!("renamed to {name}"), ops, then: Then::Nothing } }
		}
		Some(Pending::Actions(basis)) => {
			let list: Vec<Action> = r.as_array().into_iter().flatten().filter(|a| a["disabled"].is_null()).filter_map(|a| {
				let kind = match a["kind"].as_str().unwrap_or("").split('.').next() {
					Some("quickfix") => 'q',
					Some("refactor") => 'r',
					Some("source") => 's',
					_ => '-',
				};
				Some(Action { title: one_line(a["title"].as_str()?), kind, json: a.clone() })
			}).collect();
			if list.is_empty() { Event::Message("no code actions here".to_owned()) } else { Event::Actions { list, basis } }
		}
		Some(Pending::Resolve(basis)) => action_event(r, &basis),
		Some(Pending::Command) => return Said::Msg(Value::Null),      // what it did came as workspace/applyEdit
	})
}

fn handle(s: &mut Server, slot: usize, msg: Value, out: &mut Vec<Event>) {
	let method = msg.get("method").and_then(Value::as_str);
	match (method, msg.get("id")) {
		// the server asks Jot something: it must be answered, or it waits for ever
		(Some("workspace/applyEdit"), Some(id)) => {
			let p = &msg["params"];
			out.push(Event::Edit { title: one_line(p["label"].as_str().unwrap_or("")), ops: file_ops(&p["edit"], None), then: Then::Reply { slot, id: id.clone() } });
		}
		(Some(m), Some(id)) => {
			let result = match m {
				"workspace/configuration" => Value::Array(msg["params"]["items"].as_array().map_or(vec![], |items| items.iter().map(|i| {
					let detached = locked(&s.detached);
					if i["section"] == "rust-analyzer" && !detached.is_empty() { json!({"detachedFiles": *detached}) } else { Value::Null }
				}).collect())),
				"workspace/workspaceFolders" => json!([{"uri": s.root, "name": "root"}]),
				_ => Value::Null,      // client/registerCapability, window/workDoneProgress/create, ...
			};
			s.reply(id.clone(), result);
		}
		(Some(m), None) => match m {
			"window/showMessage" if msg["params"]["type"].as_u64().is_some_and(|t| t <= 2) => {
				out.push(Event::Message(format!("{}: {}", s.name, one_line(msg["params"]["message"].as_str().unwrap_or("")))));
			}
			_ => {}
		},
		(None, Some(id)) => {
			let Some(p) = id.as_u64().and_then(|i| locked(&s.pending).remove(&i)) else { return };
			if let Some(e) = msg.get("error") {
				if matches!(e["code"].as_i64(), Some(-32801 | -32800)) {
					if matches!(p, Pending::Rename { .. } | Pending::Actions(_) | Pending::Resolve(_)) {
						out.push(Event::Message("the text changed while the server worked on it, try again".to_owned()));
					}
					return;      // the text changed under the request (or it was cancelled): typing does that all the time
				}
				out.push(Event::Message(format!("E: {}: {}", s.name, one_line(e["message"].as_str().unwrap_or("error")))));
				return;
			}
			if matches!(p, Pending::Init) {
				s.caps = msg["result"]["capabilities"].clone();
				let ts = &s.caps["textDocumentSync"];
				s.sync = ts.as_u64().or_else(|| ts["change"].as_u64()).unwrap_or(1) as u8;
				s.save = !ts["save"].is_null() && ts["save"] != Value::Bool(false);
				s.save_text = ts["save"]["includeText"].as_bool().unwrap_or(false);
				s.ready = true;
				s.notify("initialized", json!({}));
			}
		}
		(None, None) => {}
	}
}

// for the tests: a server that is a pair of channels (what Jot sent, what the server says)
#[cfg(test)]
pub struct Fake {
	tx: Sender<Said>,
	asked: Asked,
}

#[cfg(test)]
impl Fake {
	// as the reader thread does it
	pub fn send(&self, v: Value) -> Result<(), ()> {
		self.tx.send(digest(v, &self.asked)).map_err(|_| ())
	}
}

#[cfg(test)]
impl Server {
	fn fake() -> (Self, Receiver<Out>, Fake) {
		let (tx, out) = mpsc::channel();
		let (rtx, rx) = mpsc::channel();
		let mut s = Server::new(None, tx, rx, "fake".to_owned());
		s.caps = json!({"renameProvider": true, "codeActionProvider": {"resolveProvider": true}});
		let asked = s.pending.clone();
		(s, out, Fake { tx: rtx, asked })
	}
}

#[cfg(test)]
impl Lsp {
	pub fn attach_fake(&mut self, servers: &str) -> (Receiver<Out>, Fake) {
		self.cfgs = parse_servers(servers);
		self.slots = self.cfgs.iter().map(|_| Slot::Off).collect();
		let (mut s, out, input) = Server::fake();
		s.ready = true;
		s.root = "file:///tmp".to_owned();
		self.slots[0] = Slot::Running(s);
		(out, input)
	}
}

#[cfg(test)]
mod tests;
