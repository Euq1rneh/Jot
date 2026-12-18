// Syntax highlighting with tree-sitter. Language packs are folders in <config>/grammars/ and can be dropped in
// (or removed) while Jot runs; `set nosyntax` turns all of it off (the parse tree of a buffer is freed when it is next shown).
//
//   grammars/rust/manifest.jot     ext rs                      (one or more extensions or whole file names)
//   grammars/rust/rust.dll|.so     the compiled grammar        (`tree-sitter build -o rust.so`; any name, first one found)
//   grammars/rust/highlights.scm   the highlight query         (ships with every grammar, in queries/)
//
// manifest.jot, all optional except `ext`:  `ext rs rsx`   `lib parser.so`   `symbol tree_sitter_rust`
// The symbol defaults to tree_sitter_<folder name, '-' as '_'>. Lines are `key value...`, `#` starts a comment.
//
// Only text held in a rope is highlighted (a memory-mapped large file is not), and nothing over MAX_BYTES.
// Parsing never holds up typing: a text of up to SYNC_BYTES is parsed on the spot (a millisecond or two), a bigger one
// on a worker thread that also colors a window of bytes around the screen. Edits that come in meanwhile are applied
// to the colors and the tree as they are made, and replayed onto the worker's result, so what is on screen stays
// aligned with the text and only the newest bytes may be a moment late.
// ponytail: undo / redo / reload parse again from scratch (typing is incremental); on Windows a loaded grammar's
// dll is locked until Jot exits; no injections (a language inside another).

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId};
use libloading::{Library, Symbol};
use ropey::Rope;
use streaming_iterator::StreamingIterator;
use tree_sitter::{InputEdit, Language, Parser, Point, Query, QueryCursor, TextProvider, Tree};
use tree_sitter_language::LanguageFn;

pub const MAX_BYTES: usize = 16 << 20;     // bigger texts are not highlighted (a 10 MB file takes a few seconds to parse the first time, in the background)
const SYNC_BYTES: usize = 64 << 10;       // up to this many bytes are parsed on the spot, no thread
const MARGIN: usize = 64 << 10;           // bytes colored beyond the screen on each side, so scrolling does not need a query
pub const MAX_VISIBLE: usize = 1 << 20;        // bytes on screen worth coloring (a minified file is not)
const RESCAN: Duration = Duration::from_secs(2);
const MANIFEST: &str = "manifest.jot";
const QUERY: &str = "highlights.scm";
pub const LIB_EXT: &str = if cfg!(windows) { "dll" } else if cfg!(target_os = "macos") { "dylib" } else { "so" };

// The colors a theme gives. Capture names of a query ("function.method", "string.escape") use the color of the
// part before the first dot; ALIASES map the other usual first parts onto these.
pub const GROUPS: &[&str] = &["keyword", "string", "comment", "function", "type", "number", "constant", "operator", "punctuation", "variable", "property"];
const ALIASES: &[(&str, &str)] = &[
	("boolean", "constant"), ("float", "number"), ("character", "string"), ("escape", "string"), ("constructor", "type"),
	("module", "type"), ("namespace", "type"), ("macro", "function"), ("attribute", "property"), ("field", "property"),
	("tag", "keyword"), ("label", "constant"), ("parameter", "variable"), ("conditional", "keyword"), ("repeat", "keyword"),
	("include", "keyword"), ("exception", "keyword"), ("storage", "keyword"), ("delimiter", "punctuation"), ("bracket", "punctuation"),
];
pub type Palette = [Color32; GROUPS.len()];

pub fn default_palette() -> Palette {
	let rgb = Color32::from_rgb;
	[
		rgb(255, 121, 198), rgb(241, 250, 140), rgb(98, 114, 164), rgb(80, 250, 123), rgb(139, 233, 253), rgb(189, 147, 249),
		rgb(189, 147, 249), rgb(255, 121, 198), rgb(213, 193, 227), rgb(213, 193, 227), rgb(255, 184, 108),
	]
}

// 1-based index into GROUPS for a capture name, 0 = no color
fn group_of(capture: &str) -> u8 {
	let first = capture.split('.').next().unwrap_or("");
	let name = ALIASES.iter().find(|a| a.0 == first).map_or(first, |a| a.1);
	GROUPS.iter().position(|g| *g == name).map_or(0, |i| i as u8 + 1)
}

// ---------------------------------------------------------------- one language

pub struct Grammar {
	lang: Language,
	query: Query,
	groups: Vec<u8>,            // capture index -> group_of
	_lib: Option<Library>,      // last: it must outlive `lang` and `query`
}

impl Grammar {
	pub fn new(name: &str, lang: Language, query_src: &str, lib: Option<Library>) -> Result<Self, String> {
		Parser::new().set_language(&lang).map_err(|e| format!("{name}: {e} (build the grammar with the tree-sitter version Jot uses)"))?;
		let query = Query::new(&lang, query_src).map_err(|e| format!("{name}: {QUERY}: {e}"))?;
		let groups = query.capture_names().iter().map(|c| group_of(c)).collect();
		Ok(Self { lang, query, groups, _lib: lib })
	}
}

// ---------------------------------------------------------------- the folder of language packs

struct Pack {
	exts: Vec<String>,
	lib: PathBuf,
	symbol: String,
	query: PathBuf,
}

#[derive(Default)]
pub struct Registry {
	dir: PathBuf,
	packs: HashMap<String, Pack>,                    // folder name -> pack
	stamps: HashMap<String, [Option<SystemTime>; 3]>, // folder name -> modified times of manifest, query and library
	by_ext: HashMap<String, String>,                 // extension or file name, lowercase -> folder name
	loaded: HashMap<String, Arc<Grammar>>,
	failed: HashMap<String, String>,                 // tried once and did not load; tried again when the pack changes
	checked: Option<Instant>,
	pub errors: Vec<String>,                         // new failures, for the caller to show
}

fn modified(p: &Path) -> Option<SystemTime> {
	std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn read_pack(dir: &Path, name: &str) -> Option<(Pack, [Option<SystemTime>; 3])> {
	let manifest = dir.join(MANIFEST);
	let text = std::fs::read_to_string(&manifest).ok()?;
	let (mut exts, mut lib, mut symbol) = (Vec::new(), None, format!("tree_sitter_{}", name.replace('-', "_")));
	for line in text.lines() {
		let line = line.split('#').next().unwrap_or("").trim();
		let (key, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
		match key {
			"ext" => exts.extend(rest.split_whitespace().map(|e| e.trim_start_matches('.').to_lowercase())),
			"lib" => lib = Some(dir.join(rest.trim())),
			"symbol" => symbol = rest.trim().to_owned(),
			_ => {}
		}
	}
	if exts.is_empty() {
		return None;
	}
	let lib = lib.or_else(|| {
		let mut libs: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == LIB_EXT)).collect();
		libs.sort();
		libs.into_iter().next()
	})?;
	let query = dir.join(QUERY);
	let stamp = [modified(&manifest), modified(&query), modified(&lib)];
	Some((Pack { exts, lib, symbol, query }, stamp))
}

fn load(name: &str, p: &Pack) -> Result<Grammar, String> {
	let src = std::fs::read_to_string(&p.query).map_err(|e| format!("{name}: cannot read {QUERY}: {e}"))?;
	// SAFETY: loading a library runs its code; it is a file the user put in their own config folder.
	unsafe {
		let lib = Library::new(&p.lib).map_err(|e| format!("{name}: cannot load {}: {e}", p.lib.display()))?;
		let lang = {
			let f: Symbol<unsafe extern "C" fn() -> *const ()> = lib.get(p.symbol.as_bytes()).map_err(|_| format!("{name}: {} has no symbol {} (set `symbol` in {MANIFEST})", p.lib.display(), p.symbol))?;
			Language::new(LanguageFn::from_raw(*f))
		};
		Grammar::new(name, lang, &src, Some(lib))
	}
}

impl Registry {
	// Looks at the folder again, at most every RESCAN (or at once when the folder is another one or `force`).
	// A pack that is new, changed or gone is reloaded when next needed; the others are left alone.
	pub fn refresh(&mut self, dir: &Path, force: bool) {
		if !force && self.dir == dir && self.checked.is_some_and(|t| t.elapsed() < RESCAN) {
			return;
		}
		self.checked = Some(Instant::now());
		if self.dir != dir {
			*self = Self { dir: dir.to_path_buf(), checked: self.checked, ..Self::default() };
		}
		let mut seen: HashMap<String, (Pack, [Option<SystemTime>; 3])> = HashMap::new();
		for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
			let name = e.file_name().to_string_lossy().into_owned();
			if let Some(found) = read_pack(&e.path(), &name) {
				seen.insert(name, found);
			}
		}
		let gone: Vec<String> = self.packs.keys().filter(|k| !seen.contains_key(*k)).cloned().collect();
		for name in gone {
			self.forget(&name);
		}
		for (name, (pack, stamp)) in seen {
			if self.stamps.get(&name) != Some(&stamp) {
				self.forget(&name);
				self.stamps.insert(name.clone(), stamp);
			}
			self.packs.insert(name, pack);
		}
		self.by_ext = self.packs.iter().flat_map(|(n, p)| p.exts.iter().map(move |e| (e.clone(), n.clone()))).collect();
	}

	fn forget(&mut self, name: &str) {
		self.packs.remove(name);
		self.stamps.remove(name);
		self.loaded.remove(name);
		self.failed.remove(name);
	}

	// the folder name of the pack for a file: its whole name first (Makefile), then its extension
	fn pack_name(&self, path: &str) -> Option<&String> {
		let file = Path::new(path).file_name()?.to_string_lossy().to_lowercase();
		self.by_ext.get(&file).or_else(|| self.by_ext.get(file.rsplit_once('.')?.1))
	}

	pub fn name_for(&self, path: &str) -> Option<String> {
		self.pack_name(path).cloned()
	}

	pub fn for_path(&mut self, path: &str) -> Option<Arc<Grammar>> {
		let name = self.pack_name(path)?.clone();
		if let Some(g) = self.loaded.get(&name) {
			return Some(g.clone());
		}
		if self.failed.contains_key(&name) {
			return None;
		}
		match load(&name, &self.packs[&name]) {
			Ok(g) => {
				let g = Arc::new(g);
				self.loaded.insert(name, g.clone());
				Some(g)
			}
			Err(e) => {
				self.errors.push(e.clone());
				self.failed.insert(name, e);
				None
			}
		}
	}

	// "rust(rs) python(py pyi)", and the packs that did not load
	pub fn describe(&self) -> String {
		let mut names: Vec<&String> = self.packs.keys().collect();
		names.sort();
		let list: Vec<String> = names.iter().map(|n| {
			let bad = if self.failed.contains_key(*n) { " FAILED" } else { "" };
			format!("{n}({}){bad}", self.packs[*n].exts.join(" "))
		}).collect();
		if list.is_empty() { "no language packs".to_owned() } else { list.join(" ") }
	}

	pub fn failure(&self, name: &str) -> Option<&String> {
		self.failed.get(name)
	}
}

// ---------------------------------------------------------------- one document

// the colors of some bytes of the text: one group id per byte, from document byte `base` on (0 = default color)
#[derive(Default)]
pub struct Hl {
	pub base: usize,
	pub groups: Vec<u8>,
}

impl Hl {
	pub fn group_at(&self, byte: usize) -> u8 {
		byte.checked_sub(self.base).and_then(|k| self.groups.get(k)).copied().unwrap_or(0)
	}
}

// What a worker hands back: the parser it borrowed, the new tree and the colors of its window.
struct Done {
	parser: Parser,
	tree: Option<Tree>,
	hl: Hl,
	epoch: u64,
}

pub struct Syntax {
	parser: Option<Parser>,                  // None while a worker has it
	tree: Option<Tree>,                      // what the colors come from: edited as the text is, so it may be a parse behind
	hl: Hl,                                  // colors of a window of bytes, kept in step with the edits
	dirty: bool,                             // the text changed since the last parse started
	epoch: u64,                              // counts invalidations: a parse that started before one is thrown away
	running: Option<mpsc::Receiver<Done>>,
	behind: Vec<InputEdit>,                  // edits made since the running parse started
	broken: bool,                            // a worker died: no more highlighting for this text
	pub sync_max: usize,                     // texts up to this size are parsed on the spot
	g: Arc<Grammar>,                         // last: the parser and tree go before the library does
}

// where an edit starts and ends, before it is made
pub struct Pre {
	start: usize,
	old_end: usize,
	start_pos: Point,
	old_end_pos: Point,
}

fn point(r: &Rope, byte: usize) -> Point {
	let line = r.byte_to_line(byte);
	Point::new(line, byte - r.line_to_byte(line))
}

// chars a..b of the text, before the edit that replaces them
pub fn pre(r: &Rope, a: usize, b: usize) -> Pre {
	let (start, old_end) = (r.char_to_byte(a), r.char_to_byte(b));
	Pre { start, old_end, start_pos: point(r, start), old_end_pos: point(r, old_end) }
}

struct Chunks<'a>(&'a Rope);

impl<'a> TextProvider<&'a [u8]> for Chunks<'a> {
	type I = std::iter::Map<ropey::iter::Chunks<'a>, fn(&str) -> &[u8]>;
	fn text(&mut self, node: tree_sitter::Node) -> Self::I {
		self.0.byte_slice(node.byte_range()).chunks().map(str::as_bytes as fn(&str) -> &[u8])
	}
}

fn parse(p: &mut Parser, r: &Rope, old: Option<&Tree>) -> Option<Tree> {
	p.parse_with_options(&mut |byte, _| {
		if byte >= r.len_bytes() {
			return "";
		}
		let (chunk, start, _, _) = r.chunk_at_byte(byte);
		&chunk[byte - start..]
	}, old, None)
}

// One group id per byte of `range`. A capture of a later pattern of the query wins over an earlier one,
// like in the editors the query files were written for.
fn query_colors(g: &Grammar, tree: &Tree, r: &Rope, range: Range<usize>) -> Vec<u8> {
	let mut out = vec![0u8; range.len()];
	let mut cur = QueryCursor::new();
	cur.set_byte_range(range.clone());
	let mut found: Vec<(usize, usize, usize, u8)> = Vec::new();    // (pattern, start, end, group)
	let mut caps = cur.captures(&g.query, tree.root_node(), Chunks(r));
	while let Some((m, i)) = caps.next() {
		let c = m.captures()[*i];
		let group = g.groups[c.index as usize];
		if group != 0 {
			found.push((m.pattern_index, c.node.start_byte().max(range.start), c.node.end_byte().min(range.end), group));
		}
	}
	found.sort_by_key(|f| f.0);
	for (_, a, b, group) in found {
		if a < b {
			out[a - range.start..b - range.start].fill(group);
		}
	}
	out
}

// Follow an edit of the text in colors made before it: the colors move with the bytes, and bytes typed take the
// color of the byte before them (typing inside a string stays a string). An edit that cuts across the edge of the
// window throws the colors away; they are made again.
fn splice_hl(hl: &mut Hl, e: &InputEdit) {
	let end = hl.base + hl.groups.len();
	if e.old_end_byte <= hl.base {
		hl.base = (hl.base as isize + e.new_end_byte as isize - e.old_end_byte as isize) as usize;
	} else if e.start_byte >= end {
	} else if e.start_byte >= hl.base && e.old_end_byte <= end {
		let (s, o) = (e.start_byte - hl.base, e.old_end_byte - hl.base);
		let fill = if s > 0 { hl.groups[s - 1] } else { 0 };
		hl.groups.splice(s..o, std::iter::repeat_n(fill, e.new_end_byte - e.start_byte));
	} else {
		hl.groups.clear();
	}
}

impl Syntax {
	pub fn new(g: Arc<Grammar>) -> Self {
		let mut parser = Parser::new();
		let _ = parser.set_language(&g.lang);       // Grammar::new already checked it
		Self {
			parser: Some(parser), tree: None, hl: Hl::default(), dirty: true, epoch: 0, running: None, behind: Vec::new(),
			broken: false, sync_max: SYNC_BYTES, g,
		}
	}

	pub fn is(&self, g: &Arc<Grammar>) -> bool {
		Arc::ptr_eq(&self.g, g)
	}

	// something is not up to date yet (a parse is wanted or running); the tests wait on it
	#[cfg(test)]
	pub fn busy(&self) -> bool {
		self.dirty || self.running.is_some()
	}

	pub fn hl(&self) -> &Hl {
		&self.hl
	}

	// the text was edited as `pre` says and now has `new_len` bytes there; `r` is the text after the edit
	pub fn edited(&mut self, r: &Rope, pre: Pre, new_len: usize) {
		let new_end = pre.start + new_len;
		let e = InputEdit {
			start_byte: pre.start, old_end_byte: pre.old_end, new_end_byte: new_end,
			start_position: pre.start_pos, old_end_position: pre.old_end_pos, new_end_position: point(r, new_end),
		};
		if let Some(t) = &mut self.tree {
			t.edit(&e);
		}
		splice_hl(&mut self.hl, &e);
		if self.running.is_some() {
			self.behind.push(e);
		}
		self.dirty = true;
	}

	// the text changed in a way that was not followed edit by edit: nothing is known about it until it is parsed again
	pub fn invalidate(&mut self) {
		self.tree = None;
		self.hl = Hl::default();
		self.behind.clear();
		self.epoch += 1;
		self.dirty = true;
	}

	// takes in what a worker has finished
	fn collect(&mut self) {
		let Some(rx) = &self.running else { return };
		match rx.try_recv() {
			Err(TryRecvError::Empty) => {}
			Err(TryRecvError::Disconnected) => {
				self.running = None;      // the worker died with the parser
				self.broken = true;
			}
			Ok(done) => {
				self.running = None;
				self.parser = Some(done.parser);
				if done.epoch == self.epoch {
					if let Some(mut tree) = done.tree {
						let mut hl = done.hl;
						for e in self.behind.drain(..) {      // what was typed while it worked
							tree.edit(&e);
							splice_hl(&mut hl, &e);
						}
						if let Some(old) = self.tree.replace(tree) {
							// freeing the old tree of a big text takes tens of ms: not on the UI thread (the library stays loaded until it is gone)
							let g = self.g.clone();
							std::thread::spawn(move || { drop(old); drop(g); });
						}
						self.hl = hl;
					}
				}
				self.behind.clear();
			}
		}
	}

	// A worker parses a snapshot of the text (a rope is cloned in a moment) from the tree as it is now, colors `window`, and wakes the window.
	fn launch(&mut self, r: &Rope, window: Range<usize>, ctx: &egui::Context) {
		let Some(mut parser) = self.parser.take() else { return };
		let (rope, old, g, ctx, epoch) = (r.clone(), self.tree.clone(), self.g.clone(), ctx.clone(), self.epoch);
		let (tx, rx) = mpsc::channel();
		self.running = Some(rx);
		self.behind.clear();
		self.dirty = false;
		std::thread::spawn(move || {
			let tree = parse(&mut parser, &rope, old.as_ref());
			let hl = match &tree {
				Some(t) => Hl { base: window.start, groups: query_colors(&g, t, &rope, window.clone()) },
				None => Hl::default(),
			};
			drop((rope, old));
			let _ = tx.send(Done { parser, tree, hl, epoch });
			ctx.request_repaint();
			drop(g);       // after the parser and the trees: the library is last
		});
	}

	// Called every frame with the bytes on screen: starts or collects parses, and makes sure the colors cover `want`.
	// Cheap when nothing changed. Returns the colors (they may be a parse behind).
	pub fn update(&mut self, r: &Rope, want: Range<usize>, ctx: &egui::Context) -> &Hl {
		self.collect();
		let len = r.len_bytes();
		if self.broken || len > MAX_BYTES || want.len() > MAX_VISIBLE {
			self.hl.groups.clear();
			self.dirty = false;                   // nothing to wait for; an edit or an invalidation makes it true again
			return &self.hl;
		}
		let window = want.start.saturating_sub(MARGIN)..(want.end + MARGIN).min(len);
		if self.dirty && self.running.is_none() {
			if len <= self.sync_max {
				if let Some(p) = &mut self.parser {
					if let Some(t) = parse(p, r, self.tree.as_ref()) {
						self.tree = Some(t);
					}
					self.dirty = false;
					self.behind.clear();
					self.hl = Hl::default();           // made again just below
				}
			} else {
				self.launch(r, window.clone(), ctx);
			}
		}
		let covered = want.start >= self.hl.base && want.end <= self.hl.base + self.hl.groups.len();
		if !covered {
			if let Some(t) = &self.tree {
				self.hl = Hl { base: window.start, groups: query_colors(&self.g, t, r, window) };
			}
		}
		&self.hl
	}
}

// ---------------------------------------------------------------- drawing

// One row of text as colored runs, tabs drawn as `tab` spaces. `base` is the document byte where `text` starts.
// None when nothing in it has a color (the plain layout is cheaper then).
pub fn job(text: &str, base: usize, hl: &Hl, font: &FontId, default: Color32, pal: &Palette, tab: usize) -> Option<LayoutJob> {
	let group_at = |i: usize| hl.group_at(base + i);
	if text.is_empty() || !text.char_indices().any(|(i, _)| group_at(i) != 0) {
		return None;
	}
	fn flush(job: &mut LayoutJob, run: &mut String, g: u8, font: &FontId, default: Color32, pal: &Palette) {
		if !run.is_empty() {
			let color = if g == 0 { default } else { pal[g as usize - 1] };
			job.append(run, 0.0, TextFormat::simple(font.clone(), color));
			run.clear();
		}
	}
	let (mut job, mut run, mut cur) = (LayoutJob::default(), String::new(), 0u8);
	for (i, c) in text.char_indices() {
		let g = group_at(i);
		if g != cur {
			flush(&mut job, &mut run, cur, font, default, pal);
			cur = g;
		}
		if c == '\t' { run.extend(std::iter::repeat_n(' ', tab)) } else { run.push(c) }
	}
	flush(&mut job, &mut run, cur, font, default, pal);
	Some(job)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn rust() -> Arc<Grammar> {
		let lang: Language = tree_sitter_rust::LANGUAGE.into();
		Arc::new(Grammar::new("rust", lang, tree_sitter_rust::HIGHLIGHTS_QUERY, None).unwrap())
	}

	fn kw(g: u8) -> bool { g == group_of("keyword") }

	// `want` made current: the parse (inline or on a thread) is waited for
	fn settle(s: &mut Syntax, r: &Rope, want: Range<usize>) {
		let ctx = egui::Context::default();
		for _ in 0..20_000 {
			s.update(r, want.clone(), &ctx);
			if !s.busy() {
				return;
			}
			std::thread::sleep(Duration::from_millis(1));
		}
		panic!("the parse never finished");
	}

	fn colors_of(s: &Syntax, range: Range<usize>) -> Vec<u8> {
		range.map(|b| s.hl().group_at(b)).collect()
	}

	// what parsing the whole text from scratch gives
	fn fresh(r: &Rope) -> Vec<u8> {
		let mut s = Syntax::new(rust());
		s.sync_max = usize::MAX;
		settle(&mut s, r, 0..r.len_bytes());
		colors_of(&s, 0..r.len_bytes())
	}

	#[test]
	fn colors_follow_the_query() {
		let r = Rope::from_str("fn main() { let x = 1; } // hi\n");
		let mut s = Syntax::new(rust());
		settle(&mut s, &r, 0..r.len_bytes());
		let c = colors_of(&s, 0..r.len_bytes());
		assert!(kw(c[0]) && kw(c[1]) && c[2] == 0);                           // "fn"
		assert_eq!(c[3], group_of("function"));                              // "main"
		assert_eq!(c[r.len_bytes() - 3], group_of("comment"));               // inside "// hi"
		assert_eq!(colors_of(&s, 3..7), vec![group_of("function"); 4]);
	}

	fn random_edits(r: &mut Rope, s: &mut Syntax, seed: u64, steps: usize, mut after: impl FnMut(&mut Syntax, &Rope, usize)) {
		let mut seed = seed;
		let mut next = |n: usize| { seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); ((seed >> 33) as usize) % n };
		for step in 0..steps {
			let len = r.len_chars();
			let a = next(len + 1);
			let b = (a + next(6)).min(len);
			let t = ["x", "\n", "\"", "é", "", "/*", "*/", " fn ", "{", "}"][next(10)];
			let p = pre(r, a, b);
			r.remove(a..b);
			r.insert(a, t);
			s.edited(r, p, t.len());
			after(s, r, step);
		}
	}

	// Edits followed one by one must give what parsing the new text from scratch gives, whether the parse runs
	// on the spot or on a thread, and whether it is waited for after each edit or only at the end.
	#[test]
	fn incremental_equals_fresh() {
		for sync_max in [usize::MAX, 0] {
			let mut r = Rope::from_str("fn a() {\n    let s = \"é\"; // x\n}\nstruct T { f: u8 }\n");
			let mut s = Syntax::new(rust());
			s.sync_max = sync_max;
			settle(&mut s, &r, 0..r.len_bytes());
			random_edits(&mut r, &mut s, 5, 150, |s, r, step| {
				settle(s, r, 0..r.len_bytes());
				assert_eq!(colors_of(s, 0..r.len_bytes()), fresh(r), "sync_max {sync_max} step {step}");
			});
		}
	}

	// Many edits made while a parse is running (not waited for) are replayed onto its result.
	#[test]
	fn edits_made_during_a_parse_are_replayed() {
		let ctx = egui::Context::default();
		let mut r = Rope::from_str(&"fn a() { let s = \"x\"; } // c\nstruct T { f: u8 }\n".repeat(4000));
		let mut s = Syntax::new(rust());
		s.sync_max = 0;
		s.update(&r, 0..2000, &ctx);                 // the first parse starts on a thread
		assert!(s.busy());
		let mut calls = 0;
		random_edits(&mut r, &mut s, 9, 80, |s, r, _| {
			if calls % 7 == 0 { s.update(r, 0..2000, &ctx); }       // now and then a frame is drawn: collects, starts the next parse
			calls += 1;
		});
		settle(&mut s, &r, 0..2000);
		assert_eq!(colors_of(&s, 0..2000), fresh(&r)[0..2000]);
	}

	// an invalidation while a parse runs: its result is for text that is gone
	#[test]
	fn a_parse_that_started_before_an_invalidation_is_thrown_away() {
		let ctx = egui::Context::default();
		let mut r = Rope::from_str(&"fn a() { let s = 1; }\n".repeat(4000));
		let mut s = Syntax::new(rust());
		s.sync_max = 0;
		s.update(&r, 0..500, &ctx);
		r = Rope::from_str("struct T { f: u8 }\n");                     // undo made the text something else
		s.invalidate();
		settle(&mut s, &r, 0..r.len_bytes());
		assert_eq!(colors_of(&s, 0..r.len_bytes()), fresh(&r));
	}

	#[test]
	fn colors_follow_edits_before_the_parse_is_done() {
		let mut hl = Hl { base: 10, groups: vec![1, 2, 3, 4, 5] };           // bytes 10..15
		let edit = |start, old_end, new_end| InputEdit { start_byte: start, old_end_byte: old_end, new_end_byte: new_end,
			start_position: Point::new(0, 0), old_end_position: Point::new(0, 0), new_end_position: Point::new(0, 0) };
		splice_hl(&mut hl, &edit(2, 4, 3));                                   // before the window: it moves back by one
		assert_eq!((hl.base, hl.groups.clone()), (9, vec![1, 2, 3, 4, 5]));
		splice_hl(&mut hl, &edit(20, 21, 25));                                // after it: nothing
		assert_eq!((hl.base, hl.groups.len()), (9, 5));
		splice_hl(&mut hl, &edit(11, 11, 13));                                // typed inside: takes the color before it
		assert_eq!(hl.groups, vec![1, 2, 2, 2, 3, 4, 5]);
		splice_hl(&mut hl, &edit(10, 12, 10));                                // deleted inside
		assert_eq!(hl.groups, vec![1, 2, 3, 4, 5]);
		let n = hl.groups.len();
		splice_hl(&mut hl, &edit(5, 12, 5));                                  // cuts across the edge: thrown away
		assert!(hl.groups.is_empty() && n > 0);
	}

	#[test]
	fn runs_and_tabs() {
		let hl = Hl { base: 10, groups: vec![0, 0, 1, 1, 0] };
		let pal = default_palette();
		let font = FontId::monospace(14.0);
		assert!(job("abc", 100, &hl, &font, Color32::WHITE, &pal, 4).is_none());          // outside the colored bytes
		let j = job("\tkw x", 10, &hl, &font, Color32::WHITE, &pal, 4).unwrap();
		assert_eq!(j.text, "    kw x");
		assert_eq!(j.sections.len(), 3);                                                    // blank+tab, "kw", " x"
		assert_eq!(j.sections[1].format.color, pal[0]);
	}

	#[test]
	fn manifest_and_lookup() {
		let dir = std::env::temp_dir().join("jot_syntax_manifest");
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(dir.join("c-sharp")).unwrap();
		std::fs::write(dir.join("c-sharp").join(MANIFEST), "# a pack\next cs .csx   # two\next Makefile\n").unwrap();
		std::fs::write(dir.join("c-sharp").join(format!("x.{LIB_EXT}")), "").unwrap();
		std::fs::write(dir.join("c-sharp").join(QUERY), "").unwrap();
		std::fs::create_dir_all(dir.join("empty")).unwrap();                              // no manifest: not a pack
		let mut reg = Registry::default();
		reg.refresh(&dir, true);
		assert_eq!(reg.describe(), "c-sharp(cs csx makefile)");
		assert_eq!(reg.name_for("/a/b/Program.CS").as_deref(), Some("c-sharp"));
		assert_eq!(reg.name_for("/a/Makefile").as_deref(), Some("c-sharp"));
		assert_eq!(reg.name_for("/a/readme.txt"), None);
		assert_eq!(reg.packs["c-sharp"].symbol, "tree_sitter_c_sharp");
		assert!(reg.for_path("/a/x.cs").is_none());                                        // an empty file is no library: reported once
		assert_eq!(reg.errors.len(), 1);
		assert!(reg.for_path("/a/y.cs").is_none() && reg.errors.len() == 1);
		std::fs::remove_dir_all(dir.join("c-sharp")).unwrap();                             // taking a pack away
		reg.refresh(&dir, true);
		assert_eq!(reg.describe(), "no language packs");
	}

	// Manual: build tree-sitter-rust into a pack folder (see the end of the README) and
	//   JOT_RUST_PACK=/path/to/pack-folder cargo test dropped_pack
	// The folder holds manifest.jot, a shared library and highlights.scm.
	#[test]
	fn dropped_pack_is_found_loaded_colored_and_removed() {
		let Ok(src) = std::env::var("JOT_RUST_PACK") else { return };
		let cfg = std::env::temp_dir().join("jot_syntax_e2e");
		let _ = std::fs::remove_dir_all(&cfg);
		std::fs::create_dir_all(&cfg).unwrap();
		let mut reg = Registry::default();
		reg.refresh(&cfg, true);
		assert!(reg.for_path("/x/main.rs").is_none());                                      // nothing dropped in yet
		let dest = cfg.join("rust");
		std::fs::create_dir_all(&dest).unwrap();
		for f in std::fs::read_dir(&src).unwrap().flatten() {
			std::fs::copy(f.path(), dest.join(f.file_name())).unwrap();
		}
		reg.refresh(&cfg, true);                                                            // what the 2 second rescan does
		let g = reg.for_path("/x/main.rs").expect("the pack loads");
		assert!(reg.errors.is_empty(), "{:?}", reg.errors);
		let r = Rope::from_str("fn main() { let s = \"a\"; }\n");
		let mut s = Syntax::new(g);
		settle(&mut s, &r, 0..r.len_bytes());
		let c = colors_of(&s, 0..r.len_bytes());
		assert_eq!((c[0], c[3], c[20]), (group_of("keyword"), group_of("function"), group_of("string")));
		// a worker is still parsing when everything is dropped: the library must outlive it
		let big = Rope::from_str(&"fn a() { let s = 1; }\n".repeat(50_000));
		let mut s2 = Syntax::new(reg.for_path("/x/main.rs").unwrap());
		s2.sync_max = 0;
		s2.update(&big, 0..100, &egui::Context::default());
		assert!(s2.busy());
		drop(s2);
		std::fs::remove_dir_all(&dest).ok();                                                // taken away again
		reg.refresh(&cfg, true);
		assert!(reg.for_path("/x/main.rs").is_none());
		// a broken pack is reported once and does not stop the others
		std::fs::create_dir_all(cfg.join("broken")).unwrap();
		std::fs::write(cfg.join("broken").join(MANIFEST), "ext brk\n").unwrap();
		std::fs::write(cfg.join("broken").join(format!("b.{LIB_EXT}")), "not a library").unwrap();
		std::fs::write(cfg.join("broken").join(QUERY), "").unwrap();
		reg.refresh(&cfg, true);
		assert!(reg.for_path("/x/a.brk").is_none() && reg.errors.len() == 1);
		assert!(reg.errors[0].contains("cannot load"), "{}", reg.errors[0]);
	}

	// Manual: cargo test --release syntax_speed -- --ignored --nocapture
	// What typing costs on the UI thread (edited + update) and how long until the colors are right again.
	#[test]
	#[ignore]
	fn syntax_speed() {
		let src = "fn f(a: u32) -> String { let s = \"text\"; // comment\n    if a > 1 { return s.to_string(); } s }\n".repeat(std::env::var("N").ok().and_then(|n| n.parse().ok()).unwrap_or(120_000));
		let mut r = Rope::from_str(&src);
		println!("{} MB, {} lines", r.len_bytes() >> 20, r.len_lines());
		let ctx = egui::Context::default();
		let mut s = Syntax::new(rust());
		let mid = r.line_to_byte(r.len_lines() / 2);
		let want = mid..mid + 4000;
		let t = Instant::now();
		s.update(&r, want.clone(), &ctx);
		println!("first frame (starts the parse): {:?}", t.elapsed());
		settle(&mut s, &r, want.clone());
		println!("first colors ready after: {:?}", t.elapsed());
		let mut worst = Duration::ZERO;
		let t = Instant::now();
		for i in 0..50 {
			let at = r.byte_to_char(mid + 100 + i);
			let f = Instant::now();
			let p = pre(&r, at, at);
			r.insert(at, "x");
			s.edited(&r, p, 1);
			s.update(&r, want.clone(), &ctx);
			if f.elapsed() > worst { worst = f.elapsed(); println!("key {i}: {worst:?} (busy {})", s.busy()); }
			std::thread::sleep(Duration::from_millis(30));       // typing speed
		}
		println!("50 keystrokes: worst frame on the UI thread {worst:?}");
		settle(&mut s, &r, want.clone());
		println!("colors right again {:?} after the last key", t.elapsed() - Duration::from_millis(30 * 50));
		let t = Instant::now();
		s.invalidate();
		settle(&mut s, &r, want);
		println!("after undo (parse again, background): {:?}", t.elapsed());
	}

	// Manual: JOT_PACKS=/path/to/packs cargo test packs_color_their_language -- --nocapture
	#[test]
	fn packs_color_their_language() {
		let Ok(dir) = std::env::var("JOT_PACKS") else { return };
		let samples: &[(&str, &str, &str)] = &[
			("agda", "agda", "module Test where\n\ndata Nat : Set where\n  zero : Nat\n  suc : Nat -> Nat\n"),
			("bash", "sh", "#!/bin/bash\n# hi\nif [ -f x ]; then echo \"hi $USER\"; fi\n"),
			("c", "c", "#include <stdio.h>\nint main(void) { return 0; } // x\n"),
			("c-sharp", "cs", "using System;\nclass A { static void Main() { var s = \"x\"; } }\n"),
			("cpp", "cpp", "#include <vector>\nclass A { public: int f() const { return 1; } };\n"),
			("css", "css", "a { color: #fff; margin: 0 }\n"),
			("embedded-template", "erb", "<% if x %>hi<% end %>\n"),
			("go", "go", "package main\nfunc main() { x := 1 }\n"),
			("haskell", "hs", "module Main where\nmain :: IO ()\nmain = putStrLn \"hi\"\n"),
			("html", "html", "<html><body class=\"a\">hi</body></html>\n"),
			("java", "java", "class A { public static void main(String[] a) { int x = 1; } }\n"),
			("javascript", "js", "const f = (a) => { return `x${a}`; }; // c\nconst e = <div className=\"a\"/>;\n"),
			("json", "json", "{\"a\": [1, true, null]}\n"),
			("julia", "jl", "function f(x)\n  return x + 1\nend\n"),
			("ocaml", "ml", "let f x = x + 1 (* c *)\nlet () = print_string \"hi\"\n"),
			("php", "php", "<?php function f($a) { return $a; } ?>\n"),
			("python", "py", "def f(x):\n    return x  # c\n"),
			("ql", "ql", "from int i where i = 1 select i\n"),
			("ruby", "rb", "def f(x)\n  puts \"hi\"\nend\n"),
			("rust", "rs", "fn main() { let x = 1; }\n"),
			("scala", "scala", "object A { def f(x: Int) = x + 1 }\n"),
			("typescript", "ts", "interface A { x: number }\nconst a: A = { x: 1 };\n"),
			("tsx", "tsx", "const a = <div className=\"x\">{1}</div>;\n"),
		];
		let mut reg = Registry::default();
		reg.refresh(Path::new(&dir), true);
		let mut bad = Vec::new();
		for (name, ext, code) in samples {
			let Some(g) = reg.for_path(&format!("/x/a.{ext}")) else { bad.push(format!("{name}: {:?}", reg.errors)); continue };
			let r = Rope::from_str(code);
			let mut s = Syntax::new(g);
			settle(&mut s, &r, 0..r.len_bytes());
			let c = colors_of(&s, 0..r.len_bytes());
			let mut seen: Vec<&str> = (1..=GROUPS.len() as u8).filter(|g| c.contains(g)).map(|g| GROUPS[g as usize - 1]).collect();
			seen.dedup();
			println!("{name:18} {:3} of {:3} bytes colored: {}", c.iter().filter(|g| **g != 0).count(), c.len(), seen.join(" "));
			if c.iter().all(|g| *g == 0) { bad.push(format!("{name}: nothing colored")); }
		}
		assert!(bad.is_empty() && reg.errors.is_empty(), "{bad:?} {:?}", reg.errors);
	}
}