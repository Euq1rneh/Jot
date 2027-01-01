// Syntax highlighting with tree-sitter. Language packs are folders in <config>/grammars/ and can be dropped in
// (or removed) while Jot runs; `set nosyntax` turns all of it off (the parse tree of a buffer is freed when it is next shown).
//
//   grammars/rust/manifest.jot     ext rs                      (one or more extensions or whole file names)
//   grammars/rust/rust.dll|.so     the compiled grammar        (`tree-sitter build -o rust.so`; any name, first one found)
//   grammars/rust/highlights.scm   the highlight query         (ships with every grammar, in queries/)
//   grammars/rust/indents.scm      the indentation query       (optional; the files of nvim-treesitter, see syntax/indent.rs)
//
// manifest.jot, all optional except `ext`:  `ext rs rsx`   `lib parser.so`   `symbol tree_sitter_rust`
// The symbol defaults to tree_sitter_<folder name, '-' as '_'>. Lines are `key value...`, `#` starts a comment.
//
// Only text held in a rope is highlighted (a memory-mapped large file is not), and nothing over MAX_BYTES.
// The UI thread never parses, colors, looks at the folder or loads a grammar: threads do, for a text of any size, and
// wake the window when they are done. A worker colors a window of bytes around the screen. Edits that come in meanwhile
// are applied to the colors and the tree as they are made, and replayed onto the worker's result, so what is on screen
// stays aligned with the text and only the newest bytes may be a moment late.
//  a reload parses again from scratch (typing, undo and redo are incremental); on Windows a loaded grammar's
// dll is locked until Jot exits; no injections (a language inside another).

use std::collections::HashMap;
use std::ops::{ControlFlow, Range};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui::{Font, Rgba, TextRun};
use libloading::{Library, Symbol};
use ropey::Rope;
use streaming_iterator::StreamingIterator;
use tree_sitter::{InputEdit, Language, ParseOptions, ParseState, Parser, Point, Query, QueryCursor, TextProvider, Tree};
use tree_sitter_language::LanguageFn;

use crate::editor::Indent;
use crate::wake::Wake;

mod indent;
use indent::Indents;

pub const MAX_BYTES: usize = 16 << 20;     // bigger texts are not highlighted (a 10 MB file takes a few seconds to parse the first time, in the background)
const MARGIN: usize = 64 << 10;           // bytes colored beyond the screen on each side, so scrolling rarely has to wait for a query
pub const MAX_VISIBLE: usize = 1 << 20;        // bytes on screen worth coloring (a minified file is not)
const RESCAN: Duration = Duration::from_secs(2);
const MANIFEST: &str = "manifest.jot";
const QUERY: &str = "highlights.scm";
const INDENTS: &str = "indents.scm";
const KEY_TIME: Duration = Duration::from_millis(30);      // the longest a key press waits for a parse; then the line is indented like the one above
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
pub type Palette = [Rgba; GROUPS.len()];

pub fn default_palette() -> Palette {
	let rgb = crate::rgb;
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
	indents: Option<Indents>,   // from indents.scm
	warning: Option<String>,    // indents.scm cannot be used; the colors can
	_lib: Option<Library>,      // last: it must outlive `lang` and `query`
}

impl Grammar {
	pub fn new(name: &str, lang: Language, query_src: &str, lib: Option<Library>) -> Result<Self, String> {
		Parser::new().set_language(&lang).map_err(|e| format!("{name}: {e} (build the grammar with the tree-sitter version Jot uses)"))?;
		let query = Query::new(&lang, query_src).map_err(|e| format!("{name}: {QUERY}: {e}"))?;
		let groups = query.capture_names().iter().map(|c| group_of(c)).collect();
		Ok(Self { lang, query, groups, indents: None, warning: None, _lib: lib })
	}

	pub fn with_indents(mut self, name: &str, src: &str) -> Self {
		match Indents::new(&self.lang, src) {
			Ok(i) => self.indents = Some(i),
			Err(e) => self.warning = Some(format!("{name}: {INDENTS}: {e}")),
		}
		self
	}
}

// ---------------------------------------------------------------- the folder of language packs

#[derive(Clone)]
struct Pack {
	exts: Vec<String>,
	lib: PathBuf,
	symbol: String,
	query: PathBuf,
	indents: PathBuf,
}

type Stamp = [Option<SystemTime>; 4];      // modified times of manifest, highlight query, library and indentation query

type Packs = HashMap<String, (Pack, Stamp)>;     // folder name -> pack and its modified times

#[derive(Default)]
pub struct Registry {
	dir: PathBuf,
	packs: HashMap<String, Pack>,                    // folder name -> pack
	stamps: HashMap<String, Stamp>,                 // folder name -> modified times
	by_ext: HashMap<String, String>,                 // extension or file name, lowercase -> folder name
	loaded: HashMap<String, Arc<Grammar>>,
	failed: HashMap<String, String>,                 // tried once and did not load; tried again when the pack changes
	loading: HashMap<String, Receiver<Result<Grammar, String>>>,     // being loaded on a thread
	scanning: Option<Receiver<Packs>>,               // a thread is looking at the folder
	checked: Option<Instant>,                        // when that was last done
	pub errors: Vec<String>,                         // new failures, for the caller to show
}

fn modified(p: &Path) -> Option<SystemTime> {
	std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn read_pack(dir: &Path, name: &str) -> Option<(Pack, Stamp)> {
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
	let (query, indents) = (dir.join(QUERY), dir.join(INDENTS));
	let stamp = [modified(&manifest), modified(&query), modified(&lib), modified(&indents)];
	Some((Pack { exts, lib, symbol, query, indents }, stamp))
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
		let g = Grammar::new(name, lang, &src, Some(lib))?;
		Ok(match std::fs::read_to_string(&p.indents) {
			Ok(src) => g.with_indents(name, &src),
			Err(_) => g,
		})
	}
}

fn read_packs(dir: &Path) -> Packs {
	std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| {
		let name = e.file_name().to_string_lossy().into_owned();
		read_pack(&e.path(), &name).map(|found| (name, found))
	}).collect()
}

// `f` on a thread of its own; the window is woken when the answer is there
fn on_thread<T: Send + 'static>(wake: &Wake, f: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
	let (tx, rx) = mpsc::channel();
	let wake = wake.clone();
	std::thread::spawn(move || {
		let _ = tx.send(f());
		wake.now();
	});
	rx
}

impl Registry {
	// Called every frame: takes in what the threads have finished, and has the folder looked at again, at most every
	// RESCAN (or at once when it is another folder). A pack that is new, changed or gone is reloaded when next needed; the
	// others are left alone.
	pub fn refresh(&mut self, dir: &Path, wake: &Wake) {
		self.collect();
		if self.dir != dir {
			*self = Self { dir: dir.to_path_buf(), ..Self::default() };
		}
		if self.scanning.is_none() && self.checked.is_none_or(|t| t.elapsed() >= RESCAN) {
			let dir = dir.to_path_buf();
			self.scanning = Some(on_thread(wake, move || read_packs(&dir)));
		}
	}

	// the same for :syntax, which has to say what is there now
	pub fn refresh_now(&mut self, dir: &Path) {
		if self.dir != dir {
			*self = Self { dir: dir.to_path_buf(), ..Self::default() };
		}
		self.scanning = None;
		self.found(read_packs(dir));
	}

	fn collect(&mut self) {
		match self.scanning.as_ref().map(|rx| rx.try_recv()) {
			Some(Ok(seen)) => self.found(seen),
			Some(Err(TryRecvError::Disconnected)) => (self.scanning, self.checked) = (None, Some(Instant::now())),
			_ => {}
		}
		let done: Vec<_> = self.loading.iter().filter_map(|(name, rx)| match rx.try_recv() {
			Ok(made) => Some((name.clone(), made)),
			Err(TryRecvError::Empty) => None,
			Err(TryRecvError::Disconnected) => Some((name.clone(), Err(format!("{name}: could not be loaded")))),
		}).collect();
		for (name, made) in done {
			self.loading.remove(&name);
			match made {
				Ok(g) => {
					self.errors.extend(g.warning.clone());
					self.loaded.insert(name, Arc::new(g));
				}
				Err(e) => {
					self.errors.push(e.clone());
					self.failed.insert(name, e);
				}
			}
		}
	}

	fn found(&mut self, seen: Packs) {
		(self.scanning, self.checked) = (None, Some(Instant::now()));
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
		self.loading.remove(name);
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

	// None also while the grammar is still being loaded: the window is woken when it is there
	pub fn for_path(&mut self, path: &str, wake: &Wake) -> Option<Arc<Grammar>> {
		let name = self.pack_name(path)?.clone();
		if let Some(g) = self.loaded.get(&name) {
			return Some(g.clone());
		}
		if !self.failed.contains_key(&name) && !self.loading.contains_key(&name) {
			let (pack, of) = (self.packs[&name].clone(), name.clone());
			self.loading.insert(name, on_thread(wake, move || load(&of, &pack)));
		}
		None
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
	running: Option<Receiver<Done>>,
	behind: Vec<InputEdit>,                  // edits made since the running parse started
	broken: bool,                            // a worker died: no more highlighting for this text
	trash: Vec<Tree>,                        // trees that are no longer used: freeing one of a big text takes tens of ms, so the next worker does it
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

// the edit that `p` describes, which put `new_len` bytes there; `r` is the text after it
fn input_edit(r: &Rope, p: Pre, new_len: usize) -> InputEdit {
	let new_end = p.start + new_len;
	InputEdit {
		start_byte: p.start, old_end_byte: p.old_end, new_end_byte: new_end,
		start_position: p.start_pos, old_end_position: p.old_end_pos, new_end_position: point(r, new_end),
	}
}

struct Chunks<'a>(&'a Rope);

impl<'a> TextProvider<&'a [u8]> for Chunks<'a> {
	type I = std::iter::Map<ropey::iter::Chunks<'a>, fn(&str) -> &[u8]>;
	fn text(&mut self, node: tree_sitter::Node) -> Self::I {
		self.0.byte_slice(node.byte_range()).chunks().map(str::as_bytes as fn(&str) -> &[u8])
	}
}

// None when it is not done by `until`
fn parse(p: &mut Parser, r: &Rope, old: Option<&Tree>, until: Option<Instant>) -> Option<Tree> {
	let mut late = |_: &ParseState| if until.is_some_and(|t| Instant::now() > t) { ControlFlow::Break(()) } else { ControlFlow::Continue(()) };
	p.parse_with_options(&mut |byte, _| {
		if byte >= r.len_bytes() {
			return "";
		}
		let (chunk, start, _, _) = r.chunk_at_byte(byte);
		&chunk[byte - start..]
	}, old, Some(ParseOptions::new().progress_callback(&mut late)))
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
			broken: false, trash: Vec::new(), g,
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
		let e = input_edit(r, pre, new_len);
		if let Some(t) = &mut self.tree {
			t.edit(&e);
		}
		splice_hl(&mut self.hl, &e);
		if self.running.is_some() {
			self.behind.push(e);
		}
		self.dirty = true;
	}

	// The columns where `rows` are to start once an edit is made: `r`, `pre` and `new_len` as in `edited`, which is not
	// called yet. A None in the list: where the line above starts. None for all: there is no indents.scm, or no tree in time.
	pub fn indents(&self, r: &Rope, pre: Pre, new_len: usize, rows: Range<usize>, indent: Indent) -> Option<Vec<Option<usize>>> {
		let indents = self.g.indents.as_ref()?;
		let mut tree = self.tree.clone()?;
		tree.edit(&input_edit(r, pre, new_len));
		let tree = self.parse_now(r, &tree)?;
		Some(rows.map(|row| indents.column(&tree, r, row, indent)).collect())
	}

	// The column for `row`, which has only `word` so far, if the word closes something there. None: it does not.
	pub fn word_indent(&self, r: &Rope, row: usize, word: &str, indent: Indent) -> Option<usize> {
		let indents = self.g.indents.as_ref()?;
		if !indents.names(word) {
			return None;
		}
		indents.word_column(&self.parse_now(r, self.tree.as_ref()?)?, r, row, indent)
	}

	// the tree of `r`, from one that followed the edits; None when it takes too long for a key press
	fn parse_now(&self, r: &Rope, old: &Tree) -> Option<Tree> {
		let mut parser = Parser::new();
		parser.set_language(&self.g.lang).ok()?;
		parse(&mut parser, r, Some(old), Some(Instant::now() + KEY_TIME))
	}

	// the text changed in a way that was not followed edit by edit: nothing is known about it until it is parsed again
	pub fn invalidate(&mut self) {
		self.trash.extend(self.tree.take());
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
						self.trash.extend(self.tree.replace(tree));
						self.hl = hl;
					}
				}
				self.behind.clear();
			}
		}
	}

	// A worker parses a snapshot of the text (a rope is cloned in a moment) from the tree as it is now, colors `window`, and
	// wakes the window. When the text has not changed since the last parse it only colors.
	fn launch(&mut self, r: &Rope, window: Range<usize>, ctx: &Wake) {
		let Some(mut parser) = self.parser.take() else { return };
		let (rope, old, g, ctx, epoch) = (r.clone(), self.tree.clone(), self.g.clone(), ctx.clone(), self.epoch);
		let (tx, rx) = mpsc::channel();
		self.running = Some(rx);
		self.behind.clear();
		let (dirty, trash) = (std::mem::replace(&mut self.dirty, false), std::mem::take(&mut self.trash));
		std::thread::spawn(move || {
			let tree = if dirty { parse(&mut parser, &rope, old.as_ref(), None) } else { old.clone() };
			let hl = match &tree {
				Some(t) => Hl { base: window.start, groups: query_colors(&g, t, &rope, window.clone()) },
				None => Hl::default(),
			};
			drop((rope, old));
			let _ = tx.send(Done { parser, tree, hl, epoch });
			ctx.now();
			drop(trash);
			drop(g);       // after the parser and the trees: the library is last
		});
	}

	// Called every frame with the bytes on screen: takes in what a worker has finished, and starts one when the text
	// changed or the colors around `want` run out. What is on screen may be a parse behind.
	pub fn update(&mut self, r: &Rope, want: Range<usize>, ctx: &Wake) {
		self.collect();
		let len = r.len_bytes();
		if self.broken || len > MAX_BYTES || want.len() > MAX_VISIBLE {
			self.hl.groups.clear();
			return;
		}
		let window = want.start.saturating_sub(MARGIN)..(want.end + MARGIN).min(len);
		// before the screen gets to the end of them, so that scrolling finds its colors ready
		let (from, to) = (self.hl.base, self.hl.base + self.hl.groups.len());
		let short = (from > 0 && want.start < from + MARGIN / 2) || (to < len && want.end + MARGIN / 2 > to);
		if self.running.is_none() && (self.dirty || (short && self.tree.is_some())) {
			self.launch(r, window, ctx);
		}
	}
}

impl Drop for Syntax {
	// a closed file: its tree is freed on another thread too (the library stays loaded until it is gone)
	fn drop(&mut self) {
		self.trash.extend(self.tree.take());
		if !self.trash.is_empty() {
			let (trash, g) = (std::mem::take(&mut self.trash), self.g.clone());
			std::thread::spawn(move || { drop(trash); drop(g); });
		}
	}
}

// ---------------------------------------------------------------- drawing

// `len` bytes of text in one color
pub fn run(font: &Font, len: usize, color: Rgba) -> TextRun {
	TextRun { len, font: font.clone(), color: color.into(), background_color: None, underline: None, strikethrough: None }
}

// One row of text as colored runs. `base` is the document byte where `text` starts.
// None when nothing in it has a color (the plain layout is cheaper then).
pub fn job(text: &str, base: usize, hl: &Hl, font: &Font, default: Rgba, pal: &Palette) -> Option<(String, Vec<TextRun>)> {
	let group_at = |i: usize| hl.group_at(base + i);
	if text.is_empty() || !text.char_indices().any(|(i, _)| group_at(i) != 0) {
		return None;
	}
	let (mut runs, mut cur) = (Vec::<TextRun>::new(), None);
	for (i, c) in text.char_indices() {
		let g = group_at(i);
		if cur != Some(g) {
			cur = Some(g);
			runs.push(run(font, 0, if g == 0 { default } else { pal[g as usize - 1] }));
		}
		runs.last_mut().expect("pushed above").len += c.len_utf8();
	}
	Some((text.to_owned(), runs))
}

#[cfg(test)]
mod tests;
