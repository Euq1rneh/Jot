// The files below a folder, for jot.files: without hidden ones and what .gitignore names, found by several threads.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};

use regex::{RegexSet, RegexSetBuilder};

// The rules of one folder. A path is asked of the deepest folder first, and there the last rule that fits decides.
struct Rules {
	above: Option<Arc<Rules>>,
	base: usize,                 // the length of the folder's path with its "/": the rules are about what comes after it
	set: RegexSet,
	kinds: Vec<(bool, bool)>,    // for each: it takes back what an earlier one ignores ("!"), it is only about folders
}

impl Rules {
	fn read(files: &[&Path], base: usize, above: Option<Arc<Rules>>) -> Option<Arc<Rules>> {
		let texts = files.iter().filter_map(|f| std::fs::read(f).ok()).map(|b| String::from_utf8_lossy(&b).into_owned());
		let rules: Vec<_> = texts.flat_map(|t| t.trim_start_matches('\u{feff}').lines().filter_map(rule).collect::<Vec<_>>()).collect();
		let build = |rules: &[(String, bool, bool)]| RegexSetBuilder::new(rules.iter().map(|r| &r.0)).case_insensitive(cfg!(windows)).build();
		let (rules, set) = match build(&rules) {
			Ok(set) => (rules, set),
			Err(_) => {
				// one of them is nonsense, like [z-a]: the others count
				let good: Vec<_> = rules.into_iter().filter(|r| regex::Regex::new(&r.0).is_ok()).collect();
				let set = build(&good).unwrap_or_else(|_| RegexSet::empty());
				(good, set)
			}
		};
		if set.is_empty() {
			return above;
		}
		Some(Arc::new(Self { above, base, set, kinds: rules.into_iter().map(|r| (r.1, r.2)).collect() }))
	}

	fn ignore(&self, path: &str, folder: bool) -> bool {
		let found = self.set.matches(&path[self.base..]);
		if let Some(i) = found.iter().filter(|&i| folder || !self.kinds[i].1).last() {
			return !self.kinds[i].0;
		}
		self.above.as_ref().is_some_and(|r| r.ignore(path, folder))
	}
}

// A line of .gitignore as a regex, whether it starts with "!" and whether it is only about folders.
fn rule(line: &str) -> Option<(String, bool, bool)> {
	let mut line = line.trim_end_matches('\r');
	while line.ends_with([' ', '\t']) && !line.ends_with("\\ ") {
		line = &line[..line.len() - 1];
	}
	if line.is_empty() || line.starts_with('#') {
		return None;
	}
	let back = line.starts_with('!');
	let line = &line[back as usize..];
	let folder = line.ends_with('/');
	let line = line.strip_suffix('/').unwrap_or(line);
	// with a "/" that is not the last character it counts from its folder, else it is a name anywhere below
	let anchored = line.contains('/');
	let p: Vec<char> = line.strip_prefix('/').unwrap_or(line).chars().collect();
	if p.is_empty() {
		return None;
	}
	let mut re = String::from(if anchored { "(?s)^" } else { "(?s)^(?:.*/)?" });
	let quoted = |c: char| regex::escape(c.encode_utf8(&mut [0; 4]));
	let mut i = 0;
	while i < p.len() {
		let starts = i == 0 || p[i - 1] == '/';
		match p[i] {
			'*' if starts && p[i..].starts_with(&['*', '*', '/']) => {
				re += "(?:.*/)?";
				i += 2;
			}
			'*' if starts && p[i..] == ['*', '*'] => {
				re += ".+";
				i += 1;
			}
			'*' => re += "[^/]*",
			'?' => re += "[^/]",
			'[' => {
				// "]" right after the start is one of the characters
				let first = i + 1 + p.get(i + 1).is_some_and(|c| "!^".contains(*c)) as usize;
				let Some(end) = (first + 1..p.len()).find(|&k| p[k] == ']' && p[k - 1] != '\\') else { return None };
				re += if first > i + 1 { "[^/" } else { "[" };
				for k in first..end {
					match p[k] {
						'-' | '\\' => re.push(p[k]),
						c => re += &quoted(c),
					}
				}
				re.push(']');
				i = end;
			}
			'\\' if i + 1 < p.len() => {
				i += 1;
				re += &quoted(p[i]);
			}
			c => re += &quoted(c),
		}
		i += 1;
	}
	Some((re + "$", back, folder))
}

struct Folder {
	path: String,                // with "/" at the end
	rules: Option<Arc<Rules>>,
}

// Calls `found` with each file, as a path from `folder` on with "/" in it, in no order. It ends early when `closed` is set.
pub fn walk(folder: &Path, hidden: bool, ignored: bool, closed: &AtomicBool, found: impl Fn(&str) + Sync) {
	let slashes = |p: &Path| {
		let p = p.to_string_lossy();
		let p = if cfg!(windows) { p.replace('\\', "/") } else { p.into_owned() };
		if p.ends_with('/') { p } else { p + "/" }
	};
	let root = slashes(folder);
	let mut rules = None;
	// the folders above, up to the one of the repository
	if !ignored && let Some(top) = folder.ancestors().position(|a| a.join(".git").exists()) {
		let above: Vec<&Path> = folder.ancestors().take(top + 1).collect();
		for (i, dir) in above.iter().enumerate().rev() {
			let own = [dir.join(".git/info/exclude"), dir.join(".gitignore"), dir.join(".ignore")];
			// those of `folder` itself are read with its names
			let files: Vec<&Path> = own.iter().map(|p| &**p).take(if i == 0 { 1 } else { 3 }).collect();
			rules = Rules::read(&files, slashes(dir).len(), rules);
		}
	}
	// the folders to look at, and how many threads are busy with one, which may find more
	let work = Mutex::new((vec![Folder { path: root.clone(), rules }], 0));
	let more = Condvar::new();
	let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).min(8);
	std::thread::scope(|s| {
		for _ in 0..threads {
			s.spawn(|| loop {
				let mut w = work.lock().unwrap();
				let dir = loop {
					if closed.load(Relaxed) || w.0.is_empty() && w.1 == 0 {
						more.notify_all();
						return;
					}
					if let Some(d) = w.0.pop() {
						w.1 += 1;
						break d;
					}
					w = more.wait(w).unwrap();
				};
				drop(w);
				let mut inside = look(dir, hidden, ignored, |file| found(&file[root.len()..]));
				let mut w = work.lock().unwrap();
				w.0.append(&mut inside);
				w.1 -= 1;
				more.notify_all();
			});
		}
	});
}

// one folder: tells of its files and gives its folders
fn look(dir: Folder, hidden: bool, ignored: bool, found: impl Fn(&str)) -> Vec<Folder> {
	let Ok(entries) = std::fs::read_dir(&dir.path) else { return Vec::new() };          // it may not be read
	let entries: Vec<_> = entries.flatten().filter_map(|e| Some((e.file_name().into_string().ok()?, e))).collect();
	let mut rules = dir.rules;
	if !ignored {
		let own: Vec<_> = [".gitignore", ".ignore"].iter().filter_map(|n| entries.iter().find(|e| e.0 == *n)).map(|e| e.1.path()).collect();
		if !own.is_empty() {
			rules = Rules::read(&own.iter().map(|p| &**p).collect::<Vec<_>>(), dir.path.len(), rules);
		}
	}
	let mut folders = Vec::new();
	for (name, entry) in entries {
		let Ok(kind) = entry.file_type() else { continue };
		if name == ".git" || !hidden && is_hidden(&name, &entry) {
			continue;
		}
		let path = format!("{}{name}", dir.path);
		if rules.as_ref().is_some_and(|r| r.ignore(&path, kind.is_dir())) {
			continue;
		}
		if kind.is_dir() {
			folders.push(Folder { path: path + "/", rules: rules.clone() });
		} else if kind.is_file() || kind.is_symlink() && entry.path().is_file() {        // a link to a folder could go in circles
			found(&path);
		}
	}
	folders
}

fn is_hidden(name: &str, _entry: &std::fs::DirEntry) -> bool {
	#[cfg(windows)]
	if _entry.metadata().is_ok_and(|m| std::os::windows::fs::MetadataExt::file_attributes(&m) & 2 != 0) {
		return true;
	}
	name.starts_with('.')
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::process::Command;

	// what `git ls-files` says, which is right by definition
	#[test]
	fn it_ignores_what_git_ignores() {
		let dir = std::env::temp_dir().join("jot_walk");
		let _ = std::fs::remove_dir_all(&dir);
		let git = |args: &[&str]| Command::new("git").arg("-C").arg(&dir).args(["-c", "core.excludesFile="]).args(args).output();
		let write = |name: &str, text: &str| {
			let p = dir.join(name);
			std::fs::create_dir_all(p.parent().unwrap()).unwrap();
			std::fs::write(p, text).unwrap();
		};
		write(".gitignore", "# note\n*.log\n!keep.log\n/top.txt\nbuild/\ndoc/*.md\na/**/z.txt\n**/deep/x\nall/**\nq?.c\n[a-c]1.d\n[!a]2.d\n[z-a]\n[]x]3.d\n\\#hash\n\\!bang\nspace.e  \nčaj*\nlib\n!sub/lib\nend\\ \nx{1,2}.f\r\n*.[oa]\nout/*\n!out/yes\n");
		write("sub/.gitignore", "!special.log\n*.tmp\n/here\n!/build/\n");
		for f in ["a.log", "keep.log", "top.txt", "sub/top.txt", "build/x", "sub/build/x", "x/build", "doc/a.md", "doc/b/a.md", "sub/doc/a.md",
			"a/z.txt", "a/b/z.txt", "a/b/c/z.txt", "b/a/z.txt", "deep/x", "m/n/deep/x", "deep/y", "all/x", "all/y/z", "q1.c", "q12.c", "q.c", "a1.d", "d1.d", "a2.d", "b2.d",
			"]3.d", "x3.d", "y3.d", "#hash", "!bang", "space.e", "čaj.txt", "lib/x", "sub/lib/x", "end ", "x1.f", "x{1,2}.f", "m.o", "m.a", "m.oa", "out/no", "out/yes", "out/no2/yes",
			"sub/special.log", "sub/b.log", "sub/c.tmp", "c.tmp", "sub/here", "sub/n/here", "A.LOG"] {
			if cfg!(windows) && f.ends_with(' ') {
				continue;                // there are no such names
			}
			write(f, "");
		}
		if !git(&["init", "-q"]).is_ok_and(|o| o.status.success()) {
			return;
		}
		write(".git/info/exclude", "d1.d\n");
		let all = |folder: &Path| {
			let names = Mutex::new(Vec::new());
			walk(folder, true, false, &AtomicBool::new(false), |f| names.lock().unwrap().push(f.to_owned()));
			let mut names = names.into_inner().unwrap();
			names.sort();
			names
		};
		let of_git = |args: &[&str]| {
			let out = git(&[&["ls-files", "-z", "--others", "--exclude-standard"], args].concat()).unwrap().stdout;
			let mut names: Vec<String> = String::from_utf8(out).unwrap().split_terminator('\0').map(str::to_owned).collect();
			names.sort();
			names
		};
		assert_eq!(all(&dir), of_git(&[]));
		let sub: Vec<String> = of_git(&["sub"]).iter().map(|f| f["sub/".len()..].to_owned()).collect();
		assert_eq!(all(&dir.join("sub")), sub);          // the rules above it count too
	}
}
