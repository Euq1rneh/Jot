// The lists of plugins (jot.files, jot.lines, jot.grep): many lines of text that are searched while you type. Two threads
// work for each: one collects the files, the other one keeps the lines and searches them. Lua gets only the few that it
// shows. The list of jot.grep has no lines of its own: what it finds in the files are its lines (grep.rs).
//
// Like a window, a list belongs to one call and is gone when that ends.

use std::cmp::Reverse;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::time::{Duration, Instant};

use super::fuzzy::{Pattern, Room};
use super::grep::{self, Hit};
use super::walk::walk;
use crate::Jot;
use crate::wake::Wake;

const PAUSE: Duration = Duration::from_millis(50);       // between two looks at a list that is still growing

enum Msg {
	Line(Box<str>),
	Query(u64, String),
	Complete,
}

// what the last search has found
#[derive(Default)]
struct Found {
	query: u64,                  // its number
	text: String,
	hits: Vec<u32>,              // places in `lines`, the best one first
	grep: Vec<Hit>,              // of jot.grep, in place of `hits`
	total: usize,                // lines, or files that jot.grep has searched
	complete: bool,              // there are no more lines to come
}

#[derive(Default)]
struct Shared {
	lines: RwLock<Vec<Box<str>>>,       // only gets longer
	found: Mutex<Found>,
	news: AtomicBool,            // the plugin has not been told of `found`
	asked: AtomicU64,            // the number of the newest query: a search for an older one gives up
	closed: AtomicBool,
}

pub struct List {
	pub id: u64,
	pub call: i64,
	tx: mpsc::Sender<Msg>,
	shared: Arc<Shared>,
}

impl Drop for List {
	fn drop(&mut self) {
		self.shared.closed.store(true, Relaxed);
	}
}

impl List {
	// `first`: the lines, if they are not files. It runs on the thread.
	fn new(call: i64, wake: Wake, files: bool, first: impl FnOnce() -> Vec<Box<str>> + Send + 'static) -> Self {
		let (tx, rx) = mpsc::channel();
		let shared = Arc::new(Shared::default());
		let s = shared.clone();
		std::thread::spawn(move || {
			let lines = first();
			*s.lines.write().unwrap() = lines;
			search(&s, rx, files, wake);
		});
		Self { id: crate::new_id(), call, tx, shared }
	}

	fn files(call: i64, wake: Wake, folder: PathBuf, hidden: bool, ignored: bool) -> Self {
		let list = Self::new(call, wake, true, Vec::new);
		let (tx, shared) = (list.tx.clone(), list.shared.clone());
		std::thread::spawn(move || {
			walk(&folder, hidden, ignored, &shared.closed, |file| {
				let _ = tx.send(Msg::Line(file.into()));
			});
			let _ = tx.send(Msg::Complete);
		});
		list
	}

	fn grep(call: i64, wake: Wake, folder: PathBuf, hidden: bool, ignored: bool, compile: impl Fn(&str) -> Option<regex::Regex> + Send + 'static) -> Self {
		let (tx, rx) = mpsc::channel();
		let shared = Arc::new(Shared::default());
		let s = shared.clone();
		std::thread::spawn(move || {
			let files = grep::files(&folder, hidden, ignored, &s.closed);
			while let Ok(first) = rx.recv() {
				// only the newest one counts
				let Some(Msg::Query(query, text)) = rx.try_iter().last().or(Some(first)) else { continue };
				let tell = |mut new: Vec<Hit>, total, complete| {
					let mut f = s.found.lock().unwrap();
					if f.query != query {
						*f = Found { query, ..Found::default() };
					}
					f.grep.append(&mut new);
					(f.total, f.complete) = (total, complete);
					drop(f);
					s.news.store(true, Relaxed);
					wake.now();
				};
				// a pattern that is not finished yet, like "(", finds nothing
				match compile(&text).filter(|_| !text.is_empty()) {
					Some(re) => grep::grep(&folder, &files, &re, || s.asked.load(Relaxed) != query || s.closed.load(Relaxed), tell),
					None => tell(Vec::new(), files.len(), true),
				}
			}
		});
		Self { id: crate::new_id(), call, tx, shared }
	}

	pub fn take_news(&self) -> bool {
		self.shared.news.swap(false, Relaxed)
	}

	fn query(&self, text: &str) {
		let n = self.shared.asked.fetch_add(1, Relaxed) + 1;
		let _ = self.tx.send(Msg::Query(n, text.to_owned()));
	}

	// "count total ready complete"
	fn state(&self) -> String {
		let f = self.shared.found.lock().unwrap();
		let ready = f.query == self.shared.asked.load(Relaxed);
		format!("{} {} {} {}", f.hits.len() + f.grep.len(), f.total, ready as u8, (ready && f.complete) as u8)
	}

	// From the one with number `from` (from 1) up to and with `to`, each as "number\0from-to from-to\0place\0text\0". The second
	// part is where it matches, in bytes from 1. The third one is only there for jot.grep: line, column and the length of the path.
	fn items(&self, from: usize, to: usize) -> String {
		let f = self.shared.found.lock().unwrap();
		if !f.grep.is_empty() {
			let part = |(i, h): (usize, &Hit)| {
				let at: Vec<String> = h.at.iter().map(|(a, b)| format!("{a}-{b}")).collect();
				format!("{}\0{}\0{} {} {}\0{}\0", i + 1, at.join(" "), h.line, h.col, h.name, h.text)
			};
			return f.grep.iter().enumerate().take(to).skip(from.max(1) - 1).map(part).collect();
		}
		let lines = self.shared.lines.read().unwrap();
		let (pattern, mut room) = (parse(&f.text), Room::default());
		let mut out = String::new();
		for &i in f.hits.iter().take(to).skip(from.max(1) - 1) {
			let line = &lines[i as usize];
			let mut at = Vec::new();
			pattern.score(line, &mut room, Some(&mut at));
			at.sort_unstable();
			out += &format!("{}\0{}\0\0{line}\0", i + 1, ranges(line, &at));
		}
		out
	}
}

// paths have "/" here
fn parse(text: &str) -> Pattern {
	Pattern::new(&if cfg!(windows) { text.replace('\\', "/") } else { text.to_owned() })
}

// Characters, from 0 and in order, as "from-to" in bytes.
fn ranges(line: &str, at: &[usize]) -> String {
	let mut parts: Vec<(usize, usize)> = Vec::new();
	let mut at = at.iter().peekable();
	for (n, (byte, c)) in line.char_indices().enumerate() {
		let mut hit = false;
		while at.next_if(|a| **a == n).is_some() {
			hit = true;
		}
		let end = byte + c.len_utf8();
		match parts.last_mut() {
			Some(p) if hit && p.1 == byte => p.1 = end,
			_ if hit => parts.push((byte + 1, end)),
			_ => {}
		}
	}
	parts.iter().map(|(a, b)| format!("{a}-{b}")).collect::<Vec<_>>().join(" ")
}

// The thread of a list. While lines are still coming it searches all of them again now and then.
fn search(s: &Shared, rx: mpsc::Receiver<Msg>, files: bool, wake: Wake) {
	let (mut query, mut text, mut complete) = (0, String::new(), !files);
	let mut next = Instant::now() + PAUSE;
	let mut behind = false;              // there is something that `found` does not have
	loop {
		let first = if behind {
			match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
				Ok(m) => Some(m),
				Err(mpsc::RecvTimeoutError::Timeout) => None,
				Err(mpsc::RecvTimeoutError::Disconnected) => return,
			}
		} else {
			let Ok(m) = rx.recv() else { return };
			Some(m)
		};
		let (mut new, mut now) = (Vec::new(), first.is_none());
		for m in first.into_iter().chain(rx.try_iter().take(100_000)) {
			match m {
				Msg::Line(l) => new.push(l),
				Msg::Query(n, t) => (query, text, now) = (n, t, true),
				Msg::Complete => (complete, now) = (true, true),
			}
		}
		if s.closed.load(Relaxed) {
			return;
		}
		if !new.is_empty() {
			s.lines.write().unwrap().append(&mut new);
		}
		behind = true;
		if !now && Instant::now() < next {
			continue;
		}
		let start = Instant::now();
		let lines = s.lines.read().unwrap();
		let Some(hits) = find(&lines, &text, files, || s.asked.load(Relaxed) != query || s.closed.load(Relaxed)) else { continue };
		let total = lines.len();
		drop(lines);
		*s.found.lock().unwrap() = Found { query, text: text.clone(), hits, grep: Vec::new(), total, complete };
		s.news.store(true, Relaxed);
		wake.now();
		behind = false;
		next = Instant::now() + PAUSE.max(start.elapsed() * 2);
	}
}

// None: `stop` said so
fn find(lines: &[Box<str>], text: &str, files: bool, stop: impl Fn() -> bool) -> Option<Vec<u32>> {
	let pattern = parse(text);
	let line = |i: u32| &lines[i as usize];
	if pattern.is_empty() {
		let mut all: Vec<u32> = (0..lines.len() as u32).collect();
		if files {
			all.sort_unstable_by_key(|&i| line(i));
		}
		return Some(all);
	}
	let (mut room, mut hits) = (Room::default(), Vec::new());
	for (i, l) in lines.iter().enumerate() {
		if i % 1024 == 0 && stop() {
			return None;
		}
		if let Some(score) = pattern.score(l, &mut room, None) {
			hits.push((Reverse(score), i as u32));
		}
	}
	// equally good: the shorter path, and lines in their own order
	hits.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| {
		if files { (line(a.1).len(), line(a.1)).cmp(&(line(b.1).len(), line(b.1))) } else { a.1.cmp(&b.1) }
	}));
	Some(hits.into_iter().map(|h| h.1).collect())
}

impl Jot {
	// `a` starts with the number of the call for "files", "grep" and "lines", or else of the list. The prelude has checked the rest.
	pub fn list_host(&mut self, what: &str, a: &str, b: &str) -> Result<String, String> {
		let (id, rest) = a.split_once('\0').unwrap_or((a, ""));
		let id: u64 = id.parse().unwrap_or(0);
		let lists = &mut self.plugins.windows.lists;
		if let Some(l) = lists.iter().find(|l| l.id == id) {
			match what {
				"query" => l.query(b),
				"state" => return Ok(l.state()),
				"items" => {
					let (from, to) = rest.split_once(' ').expect("the prelude sends two numbers");
					return Ok(l.items(from.parse().unwrap_or(1), to.parse().unwrap_or(0)));
				}
				other => unreachable!("prelude.lua asked for list {other}"),
			}
			return Ok(String::new());
		}
		let (call, wake) = (id as i64, self.wake.clone());
		let (list, folder) = match what {
			"files" | "grep" => {
				let folder = crate::simplify(&if b.is_empty() { PathBuf::from(&self.work_dir) } else { self.resolve(b) });
				if !folder.is_dir() {
					return Err(format!("there is no folder {}", folder.display()));
				}
				let shown = folder.to_string_lossy().trim_end_matches(['/', '\\']).to_owned() + "/";
				let (hidden, ignored) = (rest.contains('h'), rest.contains('i'));
				let (ignore_case, smart_case) = (self.ignore_case, self.smart_case);
				let list = if what == "files" {
					List::files(call, wake, folder, hidden, ignored)
				} else {
					List::grep(call, wake, folder, hidden, ignored, move |pat| crate::compile_pattern(pat, ignore_case, smart_case).ok())
				};
				(list, shown)
			}
			"lines" => {
				let text = b.replace('\0', " ");
				(List::new(call, wake, false, move || if text.is_empty() { Vec::new() } else { text.split('\n').map(Into::into).collect() }), String::new())
			}
			_ => return Err("this list is gone, the call that made it has ended".to_owned()),
		};
		list.query("");
		let answer = format!("{}\0{folder}", list.id);
		self.plugins.windows.lists.push(list);
		Ok(answer)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_best_match_comes_first() {
		let lines: Vec<Box<str>> = ["src/very/interesting/words.rs", "src/view/window.rs", "src/view.rs", "docs/View.md", "čaj/view.txt"].map(Into::into).into();
		let found = |text: &str| find(&lines, text, true, || false).unwrap().iter().map(|&i| &*lines[i as usize]).collect::<Vec<_>>();
		assert_eq!(found("view.rs")[0], "src/view.rs");
		assert_eq!(found("window view"), ["src/view/window.rs"]);
		assert_eq!(found("View"), ["docs/View.md"]);
		assert_eq!(found("view !src !docs"), ["čaj/view.txt"]);
		assert_eq!(found("")[0], "docs/View.md");
		assert!(find(&lines, "v", true, || true).is_none());
		assert_eq!(ranges("čaj/view", &[0, 1, 4, 5, 7]), "1-3 6-7 9-9");
	}
}
