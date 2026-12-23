// The search of jot.grep: the lines of all files that match a pattern, as / finds them in one. The files are listed once
// and then read again for each pattern, by several threads. What they find is told in the order of the files, so a list
// that is still growing only gets longer at its end.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use memchr::{memchr, memchr_iter, memrchr};
use regex::Regex;

use super::walk::walk;
use crate::encoding::decode;

const MOST: usize = 10_000;              // lines: nobody reads more, and "e" is in every one
const LONG: usize = 1000;                // bytes of a line that are shown
const LARGE: u64 = 10 << 20;             // ponytail: larger files are left out, they would have to be read piece by piece
const PAUSE: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
	pub text: String,                // "src/main.rs:12: the line"
	pub name: usize,                 // how many bytes of it are the path
	pub line: usize,                 // from 1
	pub col: usize,                  // where the first match starts, in bytes from 1
	pub at: Vec<(usize, usize)>,     // the matches in `text`, in bytes from 1 up to and with the second
}

pub fn files(folder: &Path, hidden: bool, ignored: bool, closed: &AtomicBool) -> Vec<String> {
	let all = Mutex::new(Vec::new());
	walk(folder, hidden, ignored, closed, |f| all.lock().unwrap().push(f.to_owned()));
	let mut all = all.into_inner().unwrap();
	all.sort_unstable();
	all
}

// Calls `found` with new lines, how many files are done and whether that was all, now and then and once at the end.
// Not at the end when `stop` said so.
pub fn grep(folder: &Path, files: &[String], re: &Regex, stop: impl Fn() -> bool + Sync, mut found: impl FnMut(Vec<Hit>, usize, bool)) {
	let (next, enough) = (AtomicUsize::new(0), AtomicBool::new(false));
	let (tx, rx) = mpsc::channel();
	let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).min(8);
	std::thread::scope(|s| {
		for _ in 0..threads {
			let tx = tx.clone();
			let (next, enough, stop) = (&next, &enough, &stop);
			s.spawn(move || {
				let stop = || enough.load(Relaxed) || stop();
				while !stop() {
					let i = next.fetch_add(1, Relaxed);
					let Some(name) = files.get(i) else { return };
					let hits = read(&folder.join(name)).map(|t| lines(name, &t, re, &stop)).unwrap_or_default();
					if tx.send((i, hits)).is_err() {
						return;
					}
				}
			});
		}
		drop(tx);
		// those that came before the ones in front of them
		let mut early = BTreeMap::new();
		let (mut done, mut total, mut new, mut told) = (0, 0, Vec::new(), Instant::now());
		for (i, hits) in rx {
			early.insert(i, hits);
			while let Some(mut hits) = early.remove(&done) {
				done += 1;
				hits.truncate(MOST - total);
				total += hits.len();
				new.append(&mut hits);
			}
			if total == MOST {
				break;
			}
			// nothing found yet is not told: what was there before stays until there is something else
			if total > 0 && told.elapsed() >= PAUSE && !stop() {
				found(std::mem::take(&mut new), done, false);
				told = Instant::now();
			}
		}
		enough.store(true, Relaxed);
		if !stop() {
			found(new, done, true);
		}
	});
}

// None: not a text that Jot can open
fn read(path: &Path) -> Option<String> {
	if fs::metadata(path).ok()?.len() > LARGE {
		return None;
	}
	let bytes = fs::read(path).ok()?;
	let text = decode(bytes)?.0;
	if memchr(0, &text.as_bytes()[..text.len().min(8000)]).is_some() {
		return None;                     // as Git tells a binary file
	}
	// so that "$" is the end of a line there too
	Some(if text.contains('\r') { text.replace("\r\n", "\n") } else { text })
}

fn lines(name: &str, text: &str, re: &Regex, stop: impl Fn() -> bool) -> Vec<Hit> {
	let bytes = text.as_bytes();
	let mut hits: Vec<Hit> = Vec::new();
	let (mut n, mut counted) = (1, 0);               // the number of the line at `counted`
	// of the line of the last hit: where it ends, where the part that is shown starts, here and in the text of the hit
	let (mut end, mut from, mut to) = (0, 0, 0);
	for m in re.find_iter(text) {
		if hits.is_empty() || m.start() > end {
			// the empty line after the last one is none
			if m.start() == text.len() && text.ends_with('\n') || hits.len() == MOST || stop() {
				break;
			}
			n += memchr_iter(b'\n', &bytes[counted..m.start()]).count();
			counted = m.start();
			let start = memrchr(b'\n', &bytes[..m.start()]).map_or(0, |i| i + 1);
			end = memchr(b'\n', &bytes[m.start()..]).map_or(text.len(), |i| m.start() + i);
			let shown = text[start..end].trim_start();
			from = end - shown.len();
			let shown = &shown[..(0..=LONG.min(shown.len())).rev().find(|&i| shown.is_char_boundary(i)).unwrap_or(0)];
			let mut line = format!("{name}:{n}: ");
			to = line.len();
			line += &shown.replace(|c: char| c.is_ascii_control(), " ");
			hits.push(Hit { text: line, name: name.len(), line: n, col: m.start() - start + 1, at: Vec::new() });
		}
		// a match can go on in the next lines, or be in a part that is not shown
		let hit = hits.last_mut().expect("it was made just now");
		let place = |i: usize| (to + i.saturating_sub(from)).min(hit.text.len());
		let (a, b) = (place(m.start()), place(m.end().min(end)));
		if a < b {
			hit.at.push((a + 1, b));
		}
	}
	hits
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn it_finds_lines_in_many_files() {
		let dir = std::env::temp_dir().join("jot_grep");
		let _ = fs::remove_dir_all(&dir);
		fs::create_dir_all(&dir).unwrap();
		let write = |name: &str, text: &[u8]| fs::write(dir.join(name), text).unwrap();
		write("a", "\u{feff}one two one\r\n\r\n\t\u{10d}aj one\ttwo\r\n".as_bytes());
		write("b", b"one\n\0");
		write("c", b"one \xff");                 // cp1252
		write("d", "one\n".repeat(MOST + 5).as_bytes());
		write("e", format!("{}one", "x".repeat(2000)).as_bytes());
		let all = files(&dir, false, false, &AtomicBool::new(false));
		let search = |pat: &str, files: &[String]| {
			let (mut hits, mut last) = (Vec::new(), None);
			grep(&dir, files, &Regex::new(pat).unwrap(), || false, |mut new, n, all| {
				hits.append(&mut new);
				last = Some((n, all));
			});
			(hits, last.unwrap())
		};
		let hit = |text: &str, line, col, at: &[(usize, usize)]| Hit { text: text.to_owned(), name: 1, line, col, at: at.to_vec() };
		assert_eq!(search("one", &all[..3]), (vec![hit("a:1: one two one", 1, 1, &[(6, 8), (14, 16)]), hit("a:3: \u{10d}aj one two", 3, 7, &[(11, 13)]), hit("c:1: one \u{ff}", 1, 1, &[(6, 8)])], (3, true)));
		assert_eq!(search("(?m)two$", &all[..1]).0, [hit("a:3: \u{10d}aj one two", 3, 11, &[(15, 17)])]);
		assert_eq!(search("(?m)^", &all[..1]).0.iter().map(|h| h.line).collect::<Vec<_>>(), [1, 2, 3]);
		assert_eq!(search("two\\s+", &all[..1]).0[0].at, [(10, 13)]);
		let (hits, (_, done)) = search("one", &all);
		assert_eq!((hits.len(), hits[0].name, done), (MOST, 1, true));
		let long = &search("one", &all[4..]).0[0];
		assert_eq!((long.col, long.text.len(), long.at.len()), (2001, 5 + LONG, 0));
		assert_eq!(search("nothing", &all), (vec![], (5, true)));
		grep(&dir, &all, &Regex::new("one").unwrap(), || true, |_, _, _| panic!("it was stopped"));
	}
}
