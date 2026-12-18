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
mod tests;
