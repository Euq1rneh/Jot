// The text editing area. It replaces egui::TextEdit, which needs the whole text as one String and
// lays all of it out on every change. Here the text lives in a `Buffer` (a rope), and each frame
// only the lines that are on screen are laid out and painted.
//
// Long lines either scroll horizontally, or (when wrapping is on) are broken into several drawn rows.
// Wrapping is done here, not by egui: the font is monospace, so a line's rows follow from counting
// columns. That makes the height of every line known without laying any of them out. A large
// (memory-mapped) file never wraps.

use std::sync::Arc;

use egui::text::CCursor;
use egui::{Align, Color32, FontId, Galley, Id, Key, Modifiers, Pos2, Rect, Sense, Vec2, pos2, vec2};
use regex::Regex;

use crate::buffer::{Buffer, EditKind};
use crate::syntax::{self, Grammar, Palette, Syntax};

const MATCH_LIMIT: usize = 50_000;   // how many chars to scan for a bracket's partner
const TAB_WIDTH: usize = 4;           // a tab is drawn as this many spaces
const TOP_PAD: f32 = 5.0;             // space above the first line and below the last
const LONG_LINE: usize = 4000;        // longer lines are only laid out around the visible part
const LONG_MARGIN: usize = 200;       // extra columns laid out on each side of the visible part
const MAX_HIGHLIGHTS: usize = 2000;   // most search matches painted per frame
const WRAP_MATCH_MAX: usize = 100_000;   // longer wrapped lines are searched row by row for the highlight (a match across a break is not painted)
const WRAP_RIGHT_PAD: f32 = 15.0;     // room kept free at the right of wrapped text (scroll bar, a glyph that is wider than it should be)

pub struct EditorStyle {
	pub background: Color32,
	pub font: Color32,
	pub caret: Color32,
	pub selection: Color32,
	pub search: Color32,
	pub block_caret: bool,
	pub line_numbers: bool,
	pub font_px: f32,
	pub wrap: bool,                // break long lines into rows (ignored for large files)
	pub pairs: Vec<(char, char)>,  // typing the first char also types the second (empty = auto-pairing off)
}

// something a language server found wrong (or worth saying) about a range of one line, in chars
pub struct Diag {
	pub line: usize,
	pub from: usize,
	pub to: usize,        // usize::MAX: to the end of the line (the range goes on to a later line); == from: a point
	pub severity: u8,     // 1 error, 2 warning, 3 information, 4 hint
	pub message: String,
}

const DIAG_DELAY: f64 = 0.5;     // seconds the caret rests on a problem before its message box shows
const DIAG_LINES: usize = 12;      // lines of the message box
const COMP_MIN: usize = 2;       // letters typed in a word before the list is asked for (. and :: ask at once)
const COMP_ROWS: usize = 10;     // rows of the list
const COMP_WIDTH: usize = 60;    // widest row, in chars

// one line of the completion list
pub struct CompItem {
	pub label: String,       // what the list shows
	pub insert: String,      // what replaces the word
	pub filter: String,      // what the typed letters are compared with
	pub snippet: bool,       // insert is a snippet: $1, ${2:name}, $0 (see parse_snippet)
	pub kind: char,          // f function, v variable, p field or property, c constant, t type, m module, k keyword...
}

struct Completion {
	items: Vec<CompItem>,
	lower: Vec<String>,      // the filters in lowercase
	shown: Vec<usize>,       // the items that match what is typed, in order
	sel: usize,              // which of `shown` is selected
	start: usize,            // where the word being completed starts
}

// A snippet as language servers write them: $1, ${2:name}, ${3|a,b|}, $0 (the end), \$ for a dollar. Returns the text
// with every placeholder replaced by its default, the placeholders as (number, start, end) in chars in the order they
// are visited (1, 2, ...), and where $0 is. Variables ($TM_FILENAME) become empty; a placeholder inside a default is
// kept as plain text; two placeholders with the same number are two stops, not mirrors.
fn parse_snippet(src: &str) -> (String, Vec<(usize, usize)>, Option<usize>) {
	fn go(c: &[char], i: &mut usize, out: &mut String, n: &mut usize, stops: &mut Vec<(u32, usize, usize)>, fin: &mut Option<usize>, until_brace: bool) {
		let mut depth = 0;
		while *i < c.len() {
			let ch = c[*i];
			match ch {
				'\\' if *i + 1 < c.len() && matches!(c[*i + 1], '$' | '}' | '\\' | '|' | ',') => {
					out.push(c[*i + 1]);
					*n += 1;
					*i += 2;
				}
				'}' if until_brace && depth == 0 => return,
				'$' => {
					*i += 1;
					let braced = c.get(*i) == Some(&'{');
					if braced {
						*i += 1;
					}
					let digits: String = c[*i..].iter().take_while(|d| d.is_ascii_digit()).collect();
					if !digits.is_empty() {
						*i += digits.len();
						let num: u32 = digits.parse().unwrap_or(0);
						let start = *n;
						if braced {
							match c.get(*i) {
								Some(':') => {
									*i += 1;
									go(c, i, out, n, &mut Vec::new(), &mut None, true);        // the default, as plain text
								}
								Some('|') => {
									*i += 1;
									let mut first = true;
									while *i < c.len() && c[*i] != '|' {
										if c[*i] == ',' { first = false; } else if first { out.push(c[*i]); *n += 1; }
										*i += 1;
									}
									*i += 1;                                                // the closing |
								}
								_ => {}
							}
							if c.get(*i) == Some(&'}') {
								*i += 1;
							}
						}
						if num == 0 { *fin = Some(start); } else { stops.push((num, start, *n)); }
					} else {
						// a variable: skip its name (and its default when braced)
						while *i < c.len() && (c[*i].is_alphanumeric() || c[*i] == '_') {
							*i += 1;
						}
						if braced {
							let mut d = 0;
							while *i < c.len() && !(c[*i] == '}' && d == 0) {
								if c[*i] == '{' { d += 1; } else if c[*i] == '}' { d -= 1; }
								*i += 1;
							}
							*i += 1;
						}
					}
				}
				_ => {
					if ch == '{' { depth += 1; } else if ch == '}' { depth -= 1; }
					out.push(ch);
					*n += 1;
					*i += 1;
				}
			}
		}
	}
	let c: Vec<char> = src.chars().collect();
	let (mut out, mut n, mut i, mut stops, mut fin) = (String::new(), 0, 0, Vec::new(), None);
	go(&c, &mut i, &mut out, &mut n, &mut stops, &mut fin, false);
	stops.sort_by_key(|s| s.0);                      // stable: the same number stays in text order
	(out, stops.into_iter().map(|(_, a, b)| (a, b)).collect(), fin)
}

// the placeholders of an inserted snippet, while Tab walks through them
struct Snippet {
	stops: Vec<(usize, usize)>,   // char ranges, in the order Tab visits them
	cur: usize,
	fin: usize,                   // where the caret ends up after the last one ($0, or the end)
}

// `text` cut into lines of at most `cols` chars, at blanks where possible
fn wrap_words(text: &str, cols: usize, out: &mut Vec<String>) {
	let mut line = String::new();
	let mut n = 0;
	for word in text.split(' ') {
		let len = word.chars().count();
		if n > 0 && n + 1 + len > cols {
			out.push(std::mem::take(&mut line));
			n = 0;
		}
		if n > 0 {
			line.push(' ');
			n += 1;
		}
		let mut w = word;
		while w.chars().count() > cols {                  // a word longer than a line is cut
			let at = w.char_indices().nth(cols).map_or(w.len(), |(i, _)| i);
			if n > 0 {
				out.push(std::mem::take(&mut line));
				n = 0;
			}
			out.push(w[..at].to_owned());
			w = &w[at..];
		}
		line.push_str(w);
		n += w.chars().count();
	}
	out.push(line);
}

fn is_word(c: char) -> bool {
	c.is_alphanumeric() || c == '_'
}

pub struct Editor {
	pub buf: Buffer,
	pub caret: usize,              // char index
	pub anchor: usize,             // the other end of the selection (== caret when nothing is selected)
	pub extra: Vec<(usize, usize)>, // the other cursors as (caret, anchor); empty = one cursor. Never on a large file
	want_disp: Option<usize>,      // column Up/Down try to stay in (tabs expanded)
	reveal: Option<Option<Align>>, // scroll the caret into view next frame (Some(None) = minimal scroll)
	pub readonly: bool,             // the text cannot be edited (the output buffer of `:!`); append still works
	last_pass: u64,                 // the pass this editor was last drawn in: a gap means it was parked meanwhile
	pub restore_scroll: bool,       // put the window back where it was (a buffer that was parked)
	pub scroll: Vec2,                // where the window is scrolled to, kept for that
	reset_scroll: bool,            // scroll back to the top-left next frame (after :e)
	page_rows: usize,              // rows per PageUp/PageDown, measured from the last frame
	max_disp_cols: usize,          // widest line seen so far, sets the horizontal scroll range
	changed: bool,                 // the text was edited since show() last returned
	pairs: Vec<(char, char)>,      // auto-pairing, copied from the style each frame
	pub autoindent: bool,          // Enter copies the indentation of the line it breaks
	pub relative_range: Option<usize>, // relative numbers only within this many lines of the caret (None = all)
	pub cursorline: Option<Color32>, // paint the caret's line (all its rows) with this color
	comp: Option<Completion>,       // the completion list, while it is open
	snippet: Option<Snippet>,       // placeholders still to visit (Tab / Shift+Tab), after a completion with parameters
	pub comp_request: Option<bool>, // the editor wants a list (true: asked for with Ctrl+Space); the owner takes it and asks the server
	pub popup_colors: [Color32; 3], // completion list: background, selected row, text
	pub diag_float: bool,           // show the message of the problem under the caret in a box (after DIAG_DELAY)
	still_since: f64,               // when the caret or the text last changed (egui time)
	still_pos: (usize, usize),      // the caret and anchor at that time
	hover_idx: Option<usize>,       // the character of a problem under the mouse, and since when
	hover_since: f64,
	pub diagnostics: Vec<Diag>,     // from the language server, sorted by position; drawn as a line under the range
	pub diag_colors: Option<[Color32; 4]>, // error, warning, information, hint; None = not drawn
	pub match_color: Option<Color32>,  // paint the bracket at the caret and its partner with this color
	pub match_pairs: Vec<(char, char)>, // the brackets that match (opener != closer); empty = none
	pub relative: Option<bool>,    // gutter shows distances from the caret line; Some(true) = the caret line keeps its real number
	pub syntax_palette: Option<Palette>, // colors for syntax highlighting; None = off
	syntax: Option<Syntax>,        // the parse tree of the text, while a grammar is set for it
	wrap_on: bool,                 // wrapping is in effect (st.wrap, and not a large file), as of the last frame
	wrap_cols: usize,              // columns per row when wrapping, as of the last frame
	wrap: WrapRows,
}

// How many rows each line takes when wrapping, and the rows before each line (one entry longer).
// Rebuilt from the text when the width changes or the text is replaced; kept in step by splicing
// when the Editor itself edits.
// ponytail: a rebuild walks the whole text, see wrap_mid_file for the cost on a file just under the
// 64 MB large-file limit; a lazily filled cache if undo or resizing on such a file feels slow.
struct WrapRows {
	cols: usize,
	valid: bool,
	rows: Vec<u32>,
	prefix: Vec<usize>,
}

impl WrapRows {
	fn rebuild_prefix(&mut self) {
		self.prefix.clear();
		self.prefix.push(0);
		let mut sum = 0;
		for &r in &self.rows {
			sum += r as usize;
			self.prefix.push(sum);
		}
	}
}

// one drawn row on screen
struct VRow {
	vrow: usize,    // index among all drawn rows
	line: usize,
	sub: usize,     // which row of the line (0 = the first)
	last: bool,     // the last row of the line
	row: Row,
}

// (first column, length) in chars of every non-empty match in `text`; columns are counted from `base`
fn match_spans(re: &Regex, text: &str, base: usize) -> Vec<(usize, usize)> {
	let (mut ci, mut last_b, mut out) = (0, 0, Vec::new());
	for m in re.find_iter(text) {
		let start = ci + text[last_b..m.start()].chars().count();
		let len = text[m.start()..m.end()].chars().count();
		ci = start + len;
		last_b = m.end();
		if len > 0 {
			out.push((base + start, len));
		}
	}
	out
}

// Calls `row_start(col)` with the first column (in chars) of every row a line is broken into; the
// first is always 0. A row breaks after its last space or tab when it can, in the middle of a word
// when one word is wider than the row. A tab counts TAB_WIDTH columns.
fn wrap_rows(text: &str, cols: usize, mut row_start: impl FnMut(usize)) {
	row_start(0);
	if text.len() * TAB_WIDTH <= cols {
		return;                    // even all tabs would fit
	}
	// `space`: the column after the last blank of this row (0 = none); `since`: the width of what follows it
	let (mut start, mut width, mut space, mut since) = (0, 0, 0, 0);
	for (i, c) in text.chars().enumerate() {
		let blank = c == ' ' || c == '\t';
		let w = if c == '\t' { TAB_WIDTH } else { 1 };
		while width + w > cols && i > start {
			let brk = if space > start { space } else { i };
			row_start(brk);
			start = brk;
			width = if brk == i { 0 } else { since };    // what follows the blank starts the new row
			since = width;
			space = 0;
		}
		width += w;
		since += w;
		if blank {
			space = i + 1;
			since = 0;
		}
	}
}

struct View {
	font: FontId,
	color: Color32,
	char_w: f32,
	row_h: f32,
	text_x: f32,    // x of column 0, relative to the content origin (the gutter is left of it)
	hx0: f32,       // visible horizontal range, relative to the content origin
	hx1: f32,
}

// One laid out line (for a very long line: the part of it around the visible columns).
struct Row {
	galley: Arc<Galley>,
	text: String,       // the chars the galley was made from, tabs NOT expanded
	first_col: usize,
	last_col: usize,
	x: f32,             // x of the galley relative to the content origin
}

// ---- tabs are stored as one char but drawn as TAB_WIDTH spaces

fn expand_tabs(s: &str) -> String {
	if s.contains('\t') { s.replace('\t', &" ".repeat(TAB_WIDTH)) } else { s.to_owned() }
}

// drawn columns taken by the first `col` chars of `s`
// The number drawn in the gutter for `line` (from 0): its real number, or with `relative` its distance
// from the caret line (hybrid: the caret line itself keeps its real number, otherwise it shows 0).
// With `range`, lines further than that from the caret show their real number (hybrid) or nothing.
fn gutter_label(line: usize, caret_line: usize, relative: Option<bool>, range: Option<usize>) -> Option<usize> {
	match relative {
		None => Some(line + 1),
		Some(hybrid) if line == caret_line => Some(if hybrid { line + 1 } else { 0 }),
		Some(hybrid) => {
			let d = line.abs_diff(caret_line);
			if range.is_none_or(|r| d <= r) { Some(d) } else if hybrid { Some(line + 1) } else { None }
		}
	}
}

// Indent every line by one tab (blank lines stay blank), or take one tab / up to 4 spaces off each.
fn shift_text(text: &str, dedent: bool) -> String {
	text.split('\n').map(|l| {
		if dedent {
			l.strip_prefix('\t').unwrap_or_else(|| {
				let n = l.bytes().take(4).take_while(|&b| b == b' ').count();
				&l[n..]
			}).to_owned()
		} else if l.is_empty() || l == "\r" {
			l.to_owned()
		} else {
			format!("\t{l}")
		}
	}).collect::<Vec<_>>().join("\n")
}

// (caret, anchor, is the main cursor): sorted by position, cursors that touch or overlap become one (the main one wins)
fn merge_cursors(mut v: Vec<(usize, usize, bool)>) -> Vec<(usize, usize, bool)> {
	v.sort_by_key(|c| (c.0.min(c.1), c.0.max(c.1)));
	let mut out: Vec<(usize, usize, bool)> = Vec::new();
	for c in v {
		if let Some(l) = out.last_mut() {
			let (hi, lo2) = (l.0.max(l.1), c.0.min(c.1));
			if lo2 < hi || (lo2 == hi && (l.0 == l.1 || c.0 == c.1)) {
				if c.2 {
					*l = c;
				}
				continue;
			}
		}
		out.push(c);
	}
	out
}

fn disp_col(s: &str, col: usize) -> usize {
	s.chars().take(col).map(|c| if c == '\t' { TAB_WIDTH } else { 1 }).sum()
}

// the char column nearest to a drawn column
fn col_from_disp(s: &str, disp: usize) -> usize {
	let mut acc = 0;
	for (i, c) in s.chars().enumerate() {
		let w = if c == '\t' { TAB_WIDTH } else { 1 };
		if disp < acc + w {
			return if disp - acc < w - (disp - acc) { i } else { i + 1 };
		}
		acc += w;
	}
	s.chars().count()
}

impl Row {
	// x of a column relative to the content origin
	fn x_of(&self, col: usize, v: &View) -> f32 {
		if col >= self.first_col && col <= self.last_col {
			let d = disp_col(&self.text, col - self.first_col);
			self.x + self.galley.pos_from_cursor(CCursor::new(d)).min.x
		} else {
			self.x + (col as f32 - self.first_col as f32) * v.char_w     // outside the laid out part of a long line: estimate
		}
	}
}

impl Default for Editor {
	fn default() -> Self {
		Self::new()
	}
}

impl Editor {
	pub fn new() -> Self {
		Self {
			buf: Buffer::new(),
			caret: 0,
			anchor: 0,
			extra: Vec::new(),
			want_disp: None,
			reveal: None,
			reset_scroll: false,
			restore_scroll: false,
			last_pass: 0,
			readonly: false,
			scroll: Vec2::ZERO,
			page_rows: 20,
			max_disp_cols: 0,
			changed: false,
			pairs: Vec::new(),
			autoindent: false,
			relative: None,
			cursorline: None,
			comp: None,
			snippet: None,
			comp_request: None,
			popup_colors: [Color32::from_rgb(68, 71, 90), Color32::from_rgb(98, 114, 164), Color32::from_rgb(248, 248, 242)],
			diag_float: false,
			still_since: 0.0,
			still_pos: (0, 0),
			hover_idx: None,
			hover_since: 0.0,
			diagnostics: Vec::new(),
			diag_colors: None,
			match_color: None,
			match_pairs: Vec::new(),
			relative_range: None,
			syntax_palette: None,
			syntax: None,
			wrap_on: false,
			wrap_cols: 80,
			wrap: WrapRows { cols: 0, valid: false, rows: Vec::new(), prefix: vec![0] },
		}
	}

	// Replace the document (after :e). Caret, selection, undo history and scroll start over.
	pub fn load(&mut self, buf: Buffer) {
		self.max_disp_cols = buf.longest_line();
		self.buf = buf;
		self.caret = 0;
		self.anchor = 0;
		self.extra.clear();
		self.want_disp = None;
		self.reveal = None;
		self.reset_scroll = true;
		self.scroll = Vec2::ZERO;
		self.wrap.valid = false;
		self.snippet = None;
		self.invalidate_syntax();
	}

	// Move the caret to a char index and scroll it to the middle of the window (search results).
	pub fn jump_to(&mut self, idx: usize) {
		let idx = self.buf.normalize(idx);
		self.caret = idx;
		self.anchor = idx;
		self.extra.clear();
		self.want_disp = None;
		self.buf.break_group();
		self.reveal = Some(Some(Align::Center));
	}

	// The grammar that colors this text (None: none). The parse tree is kept while the same grammar stays set.
	pub fn set_grammar(&mut self, g: Option<Arc<Grammar>>) {
		match g {
			Some(g) if self.syntax.as_ref().is_some_and(|s| s.is(&g)) => {}
			Some(g) => self.syntax = Some(Syntax::new(g)),
			None => self.syntax = None,
		}
	}

	fn invalidate_syntax(&mut self) {
		if let Some(s) = &mut self.syntax {
			s.invalidate();
		}
	}

	// Colors for the rows `first..last`, for layout_vrow. Parsing and the query run on a thread for a big text; this
	// only starts or collects that, and the colors it has may be a parse behind.
	fn update_highlight(&mut self, first: usize, last: usize, ctx: &egui::Context) {
		if self.syntax_palette.is_none() || first >= last {
			return;
		}
		let (l0, l1) = (self.row_to_line(first).0, self.row_to_line(last - 1).0);
		let (Some(s), Some(r)) = (&mut self.syntax, self.buf.rope()) else { return };
		let (a, b) = (r.line_to_byte(l0.min(r.len_lines())), r.line_to_byte((l1 + 1).min(r.len_lines())));
		s.update(r, a..b, ctx);
	}

	// (line, column) of the caret, both from 1
	pub fn line_col_1based(&self) -> (i32, i32) {
		let (l, c) = self.buf.line_col(self.caret);
		(l as i32 + 1, c as i32 + 1)
	}

	fn selection(&self) -> Option<(usize, usize)> {
		if self.anchor == self.caret { None } else { Some((self.anchor.min(self.caret), self.anchor.max(self.caret))) }
	}

	// ---------------------------------------------------------------- editing

	fn replace_range(&mut self, a: usize, b: usize, text: &str, kind: EditKind) {
		if self.buf.read_only() || self.readonly {
			return;
		}
		let after = a + self.buf.units(text);
		self.snippet_edited(a, b, after - a);
		let (la, lb) = (self.buf.line_col(a).0, self.buf.line_col(b).0);   // the lines this replaces
		let pre = self.syntax.as_ref().and_then(|_| self.buf.rope()).map(|r| syntax::pre(r, a, b));
		self.buf.edit(a, b - a, text, self.caret, after, kind);
		if let (Some(s), Some(p), Some(r)) = (&mut self.syntax, pre, self.buf.rope()) {
			s.edited(r, p, text.len());
		}
		if self.wrap_on && self.wrap.valid && lb < self.wrap.rows.len() {
			// only the lines that were touched have a new number of rows
			let (cols, buf) = (self.wrap.cols, &self.buf);
			let counts: Vec<u32> = (la..=buf.line_col(after).0).map(|l| Self::count_rows(buf, l, cols)).collect();
			self.wrap.rows.splice(la..=lb, counts);
			self.wrap.rebuild_prefix();
		} else {
			self.wrap.valid = false;
		}
		self.caret = after;
		self.anchor = after;
		self.want_disp = None;
		self.reveal = Some(None);
		self.changed = true;
	}

	fn delete_selection(&mut self) -> bool {
		match self.selection() {
			Some((a, b)) => {
				self.replace_range(a, b, "", EditKind::Other);
				true
			}
			None => false,
		}
	}

	// Text typed on the keyboard. A single char may be auto-paired.
	fn type_typed(&mut self, text: &str) {
		let mut it = text.chars();
		if let (Some(c), None) = (it.next(), it.next()) {
			if self.autopair(c) {
				return;
			}
		}
		self.type_text(text);
	}

	// Auto-pairing of one typed char; true when it did the typing itself.
	//   - a closer (or quote) typed right before the same char steps over it
	//   - an opener inserts both chars, caret between, when the next char is blank, a closer or the end
	//   - a quote (opener == closer) does not pair right after a letter or digit: don't, it's
	//   - an opener typed over a selection wraps the selection
	// ponytail: no memory of which closers were auto-inserted, so a closer typed before an existing
	// identical one always steps over it.
	fn autopair(&mut self, c: char) -> bool {
		if self.pairs.is_empty() || self.buf.read_only() {
			return false;
		}
		let opener = self.pairs.iter().find(|p| p.0 == c).copied();
		if let Some((a, b)) = self.selection() {
			let Some((o, cl)) = opener else { return false; };
			if b - a > 1_000_000 {
				return false;      // not worth building that string
			}
			let inner = self.buf.slice_string(a, b);
			self.replace_range(a, b, &format!("{o}{inner}{cl}"), EditKind::Other);
			self.anchor = a + self.buf.units(&o.to_string());
			self.caret = self.anchor + self.buf.units(&inner);     // the selection stays on the wrapped text
			return true;
		}
		let (next, prev) = (self.buf.char_at(self.caret), self.buf.char_before(self.caret));
		if next == Some(c) && self.pairs.iter().any(|p| p.1 == c) {
			self.move_to(self.buf.next_idx(self.caret), false);
			return true;
		}
		let Some((o, cl)) = opener else { return false; };
		let before_ok = o != cl || prev.is_none_or(|p| !(p.is_alphanumeric() || p == '_'));
		let after_ok = next.is_none_or(|n| n.is_whitespace() || self.pairs.iter().any(|p| p.1 == n));
		if !(before_ok && after_ok) {
			return false;
		}
		let at = self.caret;
		self.replace_range(at, at, &format!("{o}{cl}"), EditKind::Other);
		self.caret = at + self.buf.units(&o.to_string());
		self.anchor = self.caret;
		true
	}

	fn type_text(&mut self, text: &str) {
		match self.selection() {
			Some((a, b)) => self.replace_range(a, b, text, EditKind::Other),
			None => {
				let at = self.caret;
				self.replace_range(at, at, text, EditKind::Typing);
			}
		}
	}

	fn insert_newline(&mut self) {
		let mut text = self.buf.newline().to_owned();
		let (a, b) = self.selection().unwrap_or((self.caret, self.caret));
		if self.autoindent {
			// the blanks at the start of the line, as far as the caret (Enter inside the indent keeps only what is left of it)
			let mut i = self.buf.line_to_char(self.buf.line_col(a).0);
			while i < a {
				match self.buf.char_at(i) {
					Some(c @ (' ' | '\t')) => text.push(c),
					_ => break,
				}
				i = self.buf.next_idx(i);
			}
		}
		self.replace_range(a, b, &text, EditKind::Other);
	}

	// Tab over several lines indents them all, Shift+Tab dedents the selected lines (or the caret's line).
	// ponytail: one tab per level, whatever the file uses; selections over 1 MB are ignored.
	fn shift_lines(&mut self, dedent: bool) {
		let (a, b) = self.selection().unwrap_or((self.caret, self.caret));
		let (la, mut lb) = (self.buf.line_col(a).0, self.buf.line_col(b).0);
		if b > a && self.buf.line_col(b).1 == 0 {
			lb -= 1;                     // a selection that ends at the start of a line leaves that line alone
		}
		let (start, end) = (self.buf.line_to_char(la), self.buf.line_end(lb));
		if end - start > 1_000_000 {
			return;
		}
		let old = self.buf.slice_string(start, end);
		let new = shift_text(&old, dedent);
		if new == old {
			return;
		}
		let had_selection = a != b;
		self.replace_range(start, end, &new, EditKind::Other);
		if had_selection {
			self.anchor = start;                     // the lines stay selected
		} else {
			self.caret = a.saturating_sub(self.buf.units(&old) - self.buf.units(&new)).max(start);
			self.anchor = self.caret;
		}
	}

	// Run `f` over the caret's line (or the whole text) and put its result back as one undo step.
	// `f` gives the new text and how many substitutions it made; 0 changes nothing. None: not editable now.
	pub fn edit_lines(&mut self, whole: bool, f: impl FnOnce(&str) -> (String, usize)) -> Option<usize> {
		if self.buf.read_only() || self.readonly {
			return None;
		}
		self.extra.clear();
		let (start, end) = if whole {
			(0, self.buf.len_chars())
		} else {
			let l = self.buf.line_col(self.caret).0;
			(self.buf.line_to_char(l), self.buf.line_end(l))
		};
		let (new, n) = f(&self.buf.slice_string(start, end));
		if n > 0 {
			let at = self.caret;
			self.replace_range(start, end, &new, EditKind::Other);
			self.jump_to(at.min(self.buf.len_chars()));      // jump_to normalizes it
		}
		Some(n)
	}

	// The bracket under the caret (or just before it) and its partner, as (bracket, partner).
	// ponytail: only pairs whose two chars differ (a quote cannot tell opening from closing), only the same
	// pair type is counted for nesting, and the scan gives up after MATCH_LIMIT chars (so a far or missing
	// partner costs a bounded scan on every frame the highlight is on).
	fn bracket_match(&self) -> Option<(usize, usize)> {
		if self.match_pairs.is_empty() {
			return None;
		}
		let here = self.buf.char_at(self.caret).map(|c| (self.caret, c));
		let before = self.buf.char_before(self.caret).map(|c| (self.buf.prev_idx(self.caret), c));
		for (i, c) in [here, before].into_iter().flatten() {
			let Some(&(o, cl)) = self.match_pairs.iter().find(|p| p.0 == c || p.1 == c) else { continue };
			let forward = c == o;
			let (up, down) = if forward { (o, cl) } else { (cl, o) };   // the char that nests deeper, the one that closes
			let (mut depth, mut p) = (1usize, i);
			for _ in 0..MATCH_LIMIT {
				let ch = if forward {
					p = self.buf.next_idx(p);
					self.buf.char_at(p)
				} else {
					let ch = self.buf.char_before(p);
					p = self.buf.prev_idx(p);
					ch
				};
				let Some(ch) = ch else { break };
				if ch == up {
					depth += 1;
				} else if ch == down {
					depth -= 1;
					if depth == 0 {
						return Some((i, p));
					}
				}
			}
		}
		None
	}
	
	// Ctrl+M / `:match`: the caret goes to the partner of the bracket it is on. False when there is none.
	pub fn jump_to_partner(&mut self) -> bool {
		let Some((_, partner)) = self.bracket_match() else { return false };
		self.move_to(partner, false);
		true
	}
	
	// `:+n` / `:-n`: n lines down / up from the caret's line
	pub fn goto_relative(&mut self, delta: isize) {
		let cur = self.buf.line_col(self.caret).0 as isize;
		self.goto_line(cur.saturating_add(delta).max(0) as usize + 1);
	}

	// `:<n>`: the caret goes to the start of line n (from 1, past the end = the last line)
	pub fn goto_line(&mut self, n: usize) {
		let line = n.saturating_sub(1).min(self.buf.len_lines().saturating_sub(1));
		self.jump_to(self.buf.line_to_char(line));
	}

	// Add text at the very end, no undo step and no dirty flag (the output buffer of `:!`). The window follows
	// the end of the text while the caret is on it, like `tail -f`.
	pub fn append(&mut self, text: &str) {
		let n = self.buf.len_chars();
		let follow = self.caret >= n;
		self.buf.append(text);
		self.wrap.valid = false;
		self.invalidate_syntax();
		if follow {
			self.caret = self.buf.len_chars();
			self.anchor = self.caret;
			self.reveal = Some(None);
		}
	}

	// `:r !cmd`: put text in at the caret, as one undo step (line endings become the file's)
	pub fn insert(&mut self, text: &str) {
		self.paste(text);
	}

	fn paste(&mut self, text: &str) {
		// every line ending in the pasted text becomes the one this file uses
		let text = text.replace("\r\n", "\n").replace('\r', "\n");
		let text = if self.buf.newline() == "\r\n" { text.replace('\n', "\r\n") } else { text };
		let (a, b) = self.selection().unwrap_or((self.caret, self.caret));
		self.replace_range(a, b, &text, EditKind::Other);
	}

	fn backspace(&mut self, word: bool) {
		if self.delete_selection() || self.caret == 0 {
			return;
		}
		// between an empty pair, "(|)": both go
		let (prev, next) = (self.buf.char_before(self.caret), self.buf.char_at(self.caret));
		if !word && self.pairs.iter().any(|&(o, c)| prev == Some(o) && next == Some(c)) {
			self.replace_range(self.buf.prev_idx(self.caret), self.buf.next_idx(self.caret), "", EditKind::Other);
			return;
		}
		// a word delete stays on its line (blanks and all); at the start of a line it only takes the line break
		let line = self.buf.line_col(self.caret).0;
		let start = self.buf.line_to_char(line);
		let word = word && self.caret > start;
		let from = if word { self.buf.word_left(self.caret).max(start) } else { self.buf.prev_idx(self.caret) };
		let kind = if word { EditKind::Other } else { EditKind::Backspace };
		self.replace_range(from, self.caret, "", kind);
	}

	fn delete_forward(&mut self, word: bool) {
		if self.delete_selection() || self.caret >= self.buf.len_chars() {
			return;
		}
		// the same for Ctrl+Delete: it stops at the end of the line, and there it only takes the line break
		let line = self.buf.line_col(self.caret).0;
		let end = self.buf.line_end(line);
		let word = word && self.caret < end;
		let to = if word { self.buf.word_right(self.caret).min(end) } else { self.buf.next_idx(self.caret) };
		let kind = if word { EditKind::Other } else { EditKind::Delete };
		self.replace_range(self.caret, to, "", kind);
	}

	// the selected text; with several cursors, every selection in text order, one per line
	fn selected_text(&self) -> Option<String> {
		let mut sels: Vec<(usize, usize)> = self.extra.iter().chain(std::iter::once(&(self.caret, self.anchor)))
			.map(|&(c, a)| (c.min(a), c.max(a))).filter(|(a, b)| a != b).collect();
		sels.sort();
		// ponytail: no copying more than ~100 MB (Ctrl+A, Ctrl+C on a huge file would build a giant String)
		if sels.is_empty() || sels.iter().map(|(a, b)| b - a).sum::<usize>() > 100_000_000 {
			return None;
		}
		Some(sels.iter().map(|&(a, b)| self.buf.slice_string(a, b)).collect::<Vec<_>>().join("\n"))
	}

	// ---------------------------------------------------------------- completion

	// where the word before the caret starts
	pub fn word_start(&self) -> usize {
		let line_start = self.buf.line_to_char(self.buf.line_col(self.caret).0);
		let before = self.buf.slice_string(line_start, self.caret);
		self.caret - before.chars().rev().take_while(|c| is_word(*c)).count()
	}

	// what has been typed of the word that starts at `start` (None: the caret is not in that word any more)
	fn comp_prefix(&self, start: usize) -> Option<String> {
		(start <= self.caret).then(|| self.buf.slice_string(start, self.caret)).filter(|t| t.chars().all(is_word))
	}

	// Open the list for the word that starts at `start`; false when nothing in it matches what is typed.
	pub fn open_completion(&mut self, items: Vec<CompItem>, start: usize) -> bool {
		self.comp = Some(Completion { lower: items.iter().map(|i| i.filter.to_lowercase()).collect(), items, shown: Vec::new(), sel: 0, start });
		self.comp_refresh();
		self.comp.is_some()
	}

	pub fn close_completion(&mut self) -> bool {
		self.comp.take().is_some()
	}

	// the typing went on (or the caret moved): keep the items that still match, or close the list
	fn comp_refresh(&mut self) {
		let Some(start) = self.comp.as_ref().map(|c| c.start) else { return };
		let usable = self.extra.is_empty() && self.caret == self.anchor && self.buf.rope().is_some();
		let Some(prefix) = usable.then(|| self.comp_prefix(start)).flatten() else {
			self.comp = None;
			return;
		};
		let low = prefix.to_lowercase();
		if let Some(c) = &mut self.comp {
			c.shown = (0..c.items.len()).filter(|&i| c.lower[i].starts_with(&low) && c.items[i].filter != prefix).collect();   // an exact match has nothing left to add
			c.sel = 0;
			if c.shown.is_empty() {
				self.comp = None;
			}
		}
	}

	fn comp_accept(&mut self) {
		let Some(c) = self.comp.take() else { return };
		let Some(&i) = c.shown.get(c.sel) else { return };
		if c.start > self.caret {
			return;
		}
		let (caret, item) = (self.caret, &c.items[i]);
		if !item.snippet {
			return self.replace_range(c.start, caret, &item.insert.clone(), EditKind::Other);
		}
		let (text, stops, fin) = parse_snippet(&item.insert);
		self.snippet = None;
		self.replace_range(c.start, caret, &text, EditKind::Other);
		let fin = c.start + fin.unwrap_or(text.chars().count());
		if stops.is_empty() {
			self.move_to(fin, false);
		} else {
			self.snippet = Some(Snippet { stops: stops.into_iter().map(|(a, b)| (c.start + a, c.start + b)).collect(), cur: 0, fin });
			self.snippet_select(0);
		}
	}

	// the placeholder `i` is selected: what is typed replaces it
	fn snippet_select(&mut self, i: usize) {
		let Some(s) = &mut self.snippet else { return };
		s.cur = i;
		let (a, b) = s.stops[i];
		self.anchor = a;
		self.caret = b;
		self.want_disp = None;
		self.reveal = Some(None);
		self.buf.break_group();
	}

	// Tab (forward) or Shift+Tab: the next or previous placeholder; after the last one the caret goes to the end of the
	// snippet. False when there is nothing to do, so the key does what it always does.
	fn snippet_tab(&mut self, forward: bool) -> bool {
		let Some(s) = &self.snippet else { return false };
		let lo = s.stops.iter().map(|r| r.0).min().unwrap_or(0).min(s.fin);
		let hi = s.stops.iter().map(|r| r.1).max().unwrap_or(0).max(s.fin);
		if !self.extra.is_empty() || self.caret < lo || self.caret > hi {
			self.snippet = None;                // the caret left the snippet
			return false;
		}
		let (cur, n, fin) = (s.cur, s.stops.len(), s.fin);
		if !forward {
			if cur > 0 {
				self.snippet_select(cur - 1);
			}
		} else if cur + 1 < n {
			self.snippet_select(cur + 1);
		} else {
			self.snippet = None;
			self.move_to(fin, false);
		}
		true
	}

	// an edit [a, b) that becomes `new` chars: the placeholders after it move, the current one grows or shrinks, and an
	// edit anywhere else ends the snippet
	fn snippet_edited(&mut self, a: usize, b: usize, new: usize) {
		let Some(s) = &mut self.snippet else { return };
		let (cs, ce) = s.stops[s.cur];
		if a < cs || b > ce {
			self.snippet = None;
			return;
		}
		let delta = new as isize - (b - a) as isize;
		let shift = |p: usize| (p as isize + delta) as usize;
		for (i, r) in s.stops.iter_mut().enumerate() {
			if i == s.cur {
				r.1 = shift(r.1);
			} else if r.0 >= ce {                  // after the current one in the text (Tab order is another thing)
				*r = (shift(r.0), shift(r.1));
			}
		}
		if s.fin >= b {
			s.fin = shift(s.fin);
		}
	}

	// Esc: the placeholders are given up (the text stays)
	pub fn end_snippet(&mut self) -> bool {
		self.snippet.take().is_some()
	}

	// text was typed: refilter an open list, or decide that a list should be asked for
	fn comp_text(&mut self, t: &str) {
		if self.comp.is_some() {
			return self.comp_refresh();
		}
		if !self.extra.is_empty() || self.caret != self.anchor || self.readonly || self.buf.read_only() || self.buf.rope().is_none() {
			return;
		}
		let mut it = t.chars();
		let (Some(c), None) = (it.next(), it.next()) else { return };
		let ask = match c {
			'.' => true,
			':' => self.buf.slice_string(self.caret.saturating_sub(2), self.caret) == "::",
			c if is_word(c) => self.caret - self.word_start() == COMP_MIN,
			_ => false,
		};
		if ask {
			self.comp_request = Some(false);
		}
	}

	// the list, under the caret (above it when there is no room); `at` is where the caret is on the screen
	fn paint_completion(&self, ui: &egui::Ui, at: Pos2, font: &FontId, char_w: f32, row_h: f32) {
		let Some(c) = &self.comp else { return };
		let rows = c.shown.len().min(COMP_ROWS);
		let first = (c.sel + 1).saturating_sub(rows);
		let labels: Vec<String> = (first..first + rows).map(|k| {
			let it = &c.items[c.shown[k]];
			format!("{} {}", it.kind, it.label).chars().take(COMP_WIDTH).collect()
		}).collect();
		let (w, h) = (labels.iter().map(|l| l.chars().count()).max().unwrap_or(1) as f32 * char_w + 12.0, rows as f32 * row_h + 4.0);
		let area = ui.max_rect();
		let typed = (self.caret - c.start) as f32;
		let x = (at.x - typed * char_w).min(area.max.x - w).max(area.min.x);
		let below = at.y + row_h + 2.0;
		let y = if below + h <= area.max.y { below } else { (at.y - h - 2.0).max(area.min.y) };
		let [bg, selected, text] = self.popup_colors;
		let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("jot_completion")));
		let rect = Rect::from_min_size(pos2(x, y), vec2(w, h));
		painter.rect_filled(rect.expand(1.0), 3.0, text.gamma_multiply(0.5));
		painter.rect_filled(rect, 3.0, bg);
		for (r, label) in labels.into_iter().enumerate() {
			let top = y + 2.0 + r as f32 * row_h;
			if first + r == c.sel {
				painter.rect_filled(Rect::from_min_size(pos2(x + 1.0, top), vec2(w - 2.0, row_h)), 2.0, selected);
			}
			painter.text(pos2(x + 6.0, top), egui::Align2::LEFT_TOP, label, font.clone(), text);
		}
	}

	// ---------------------------------------------------------------- problems

	// the problems whose range holds the caret (its ends included), the most severe first
	fn diags_at_caret(&self) -> Vec<&Diag> {
		self.diags_at(self.caret, true)
	}

	// the problems whose range holds the character at idx (the end of the range too when `ends`)
	fn diags_at(&self, idx: usize, ends: bool) -> Vec<&Diag> {
		let (line, col) = self.buf.line_col(idx);
		let first = self.diagnostics.partition_point(|d| d.line < line);
		let mut v: Vec<&Diag> = self.diagnostics[first..].iter().take_while(|d| d.line == line).filter(|d| d.from <= col && (col < d.to || (ends && col == d.to))).collect();
		v.sort_by_key(|d| d.severity);
		v
	}

	// The message of the problem under the caret, wrapped, in a box under the caret line (above it when there is no
	// room). It shows once the caret has rested for a moment, so it never flickers while typing.
	fn paint_diag_float(&self, ui: &egui::Ui, here: Vec<&Diag>, since: f64, at: Pos2, font: &FontId, char_w: f32, row_h: f32) {
		let Some(colors) = self.diag_colors.filter(|_| self.diag_float && self.comp.is_none()) else { return };
		if here.is_empty() {
			return;
		}
		let wait = DIAG_DELAY - (ui.input(|i| i.time) - since);
		if wait > 0.0 {
			ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(wait));
			return;
		}
		let area = ui.max_rect();
		let cols = ((area.width() / char_w) as usize).saturating_sub(6).clamp(20, 90);
		let mut lines: Vec<String> = Vec::new();
		for (k, d) in here.iter().enumerate() {
			if k > 0 {
				lines.push(String::new());
			}
			for para in d.message.lines() {
				wrap_words(para.trim_end(), cols, &mut lines);
			}
		}
		if lines.len() > DIAG_LINES {
			lines.truncate(DIAG_LINES);
			lines.push("…".to_owned());
		}
		let w = lines.iter().map(|l| l.chars().count()).max().unwrap_or(1) as f32 * char_w + 16.0;
		let h = lines.len() as f32 * row_h + 4.0;
		let x = at.x.min(area.max.x - w).max(area.min.x);
		let below = at.y + row_h + 2.0;
		let y = if below + h <= area.max.y { below } else { (at.y - h - 2.0).max(area.min.y) };
		let [bg, _, text] = self.popup_colors;
		let bar = colors[(here[0].severity as usize).clamp(1, 4) - 1];
		let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("jot_diag_float")));
		let rect = Rect::from_min_size(pos2(x, y), vec2(w, h));
		painter.rect_filled(rect.expand(1.0), 3.0, bar);
		painter.rect_filled(Rect::from_min_max(pos2(x + 3.0, y), rect.max), 3.0, bg);
		for (r, l) in lines.into_iter().enumerate() {
			painter.text(pos2(x + 9.0, y + 2.0 + r as f32 * row_h), egui::Align2::LEFT_TOP, l, font.clone(), text);
		}
	}

	// ---------------------------------------------------------------- language server

	// Replace several ranges at once (what a formatter answers with): the positions are all in the text as it is now,
	// and the whole is one undo step. Overlapping ranges and edits that change nothing are skipped.
	// The caret keeps its place in the text (at the start of an edit that covered it).
	pub fn apply_edits(&mut self, mut edits: Vec<(usize, usize, String)>) -> bool {
		if self.readonly || self.buf.read_only() {
			return false;
		}
		edits.sort_by_key(|e| (e.0, e.1));
		let (mut end, len) = (0, self.buf.len_chars());
		edits.retain(|(a, b, t)| {
			let keep = *a >= end && b >= a && *b <= len && self.buf.slice_string(*a, *b) != *t;
			if keep {
				end = *b;
			}
			keep
		});
		if edits.is_empty() {
			return false;
		}
		let mut caret = self.caret as isize;
		let mut delta = 0isize;
		for (a, b, t) in &edits {
			if *b <= self.caret {
				delta += self.buf.units(t) as isize - (*b - *a) as isize;
			} else {
				if *a < self.caret {
					caret = *a as isize;      // the edit covered the caret: it goes to its start
				}
				break;
			}
		}
		let caret = (caret + delta).max(0) as usize;
		self.buf.begin_step();
		for (a, b, t) in edits.iter().rev() {
			self.replace_range(*a, *b, t, EditKind::Other);      // the last first: the ones before it do not move
		}
		self.buf.end_step();
		self.extra.clear();
		self.caret = self.buf.normalize(caret);
		self.anchor = self.caret;
		true
	}

	// the most severe diagnostic at the caret (else of its line)
	pub fn diag_here(&self) -> Option<&Diag> {
		let (line, col) = self.buf.line_col(self.caret);
		let first = self.diagnostics.partition_point(|d| d.line < line);
		let mine = || self.diagnostics[first..].iter().take_while(|d| d.line == line);
		mine().filter(|d| d.from <= col && col < d.to.max(d.from + 1)).min_by_key(|d| d.severity).or_else(|| mine().min_by_key(|d| d.severity))
	}

	// (errors, warnings)
	pub fn diag_counts(&self) -> (usize, usize) {
		let n = |s: u8| self.diagnostics.iter().filter(|d| d.severity == s).count();
		(n(1), n(2))
	}

	// the caret goes to the next (or previous) diagnostic, wrapping around; returns its text
	pub fn goto_diagnostic(&mut self, forward: bool) -> Option<String> {
		let here = self.buf.line_col(self.caret);
		let at = |d: &Diag| (d.line, d.from);
		let d = if forward {
			self.diagnostics.iter().find(|d| at(d) > here).or(self.diagnostics.first())
		} else {
			self.diagnostics.iter().rev().find(|d| at(d) < here).or(self.diagnostics.last())
		}?;
		let (idx, text) = (self.buf.idx_at(d.line, d.from), format!("{}:{} {}", d.line + 1, d.from + 1, d.message));
		self.jump_to(idx);
		Some(text)
	}

	// ---------------------------------------------------------------- several cursors

	// Run `f` for every cursor, the last one in the text first so an edit never moves a cursor still to run.
	// Everything it edits is one undo step. Cursors that end up on the same text become one.
	fn each(&mut self, mut f: impl FnMut(&mut Self)) {
		if self.extra.is_empty() {
			return f(self);
		}
		let mut all: Vec<(usize, usize, bool)> = self.extra.iter().map(|&(c, a)| (c, a, false)).collect();
		all.push((self.caret, self.anchor, true));
		let mut all = merge_cursors(all);
		self.buf.begin_step();
		for i in (0..all.len()).rev() {
			(self.caret, self.anchor) = (all[i].0, all[i].1);
			self.want_disp = None;      // ponytail: Up/Down do not remember the column with several cursors
			let len = self.buf.len_chars() as isize;
			f(self);
			let d = self.buf.len_chars() as isize - len;
			(all[i].0, all[i].1) = (self.caret, self.anchor);
			for c in &mut all[i + 1..] {
				c.0 = (c.0 as isize + d) as usize;
				c.1 = (c.1 as isize + d) as usize;
			}
		}
		self.buf.end_step();
		let all = merge_cursors(all);
		self.extra = all.iter().filter(|c| !c.2).map(|c| (c.0, c.1)).collect();
		let main = all.iter().find(|c| c.2).expect("the main cursor is never dropped");
		(self.caret, self.anchor) = (main.0, main.1);
	}

	// Ctrl+D: select the word at the caret; again: add a cursor on the next place the selected text occurs
	fn add_next_occurrence(&mut self) {
		if self.buf.large() {
			return;
		}
		let Some((a, b)) = self.selection() else {
			let (a, b) = self.buf.word_range(self.caret);
			if a < b {
				(self.anchor, self.caret) = (a, b);
				self.reveal = Some(None);
			}
			return;
		};
		if b - a > 10_000 {
			return;
		}
		let Ok(re) = Regex::new(&regex::escape(&self.buf.slice_string(a, b))) else { return };
		let from = self.extra.iter().map(|&(c, a)| c.max(a)).chain([self.caret.max(self.anchor)]).max().unwrap_or(0);
		let Some((s, e, _)) = self.buf.find(&re, from, true) else { return };
		if self.extra.iter().chain(&[(self.caret, self.anchor)]).any(|&(c, a)| c.min(a) == s) {
			return;      // every occurrence has a cursor already
		}
		self.extra.push((self.caret, self.anchor));
		(self.anchor, self.caret) = (s, e);
		self.want_disp = None;
		self.reveal = Some(None);
	}

	// Ctrl+Alt+Up / Down, or Alt+click: a new cursor, which becomes the main one. A click on a cursor removes it.
	fn add_cursor(&mut self, at: usize) {
		if self.buf.large() {
			return;
		}
		if let Some(i) = self.extra.iter().position(|&(c, a)| c == at && a == at) {
			self.extra.remove(i);
			return;
		}
		if at == self.caret && self.anchor == self.caret {
			return;
		}
		self.extra.push((self.caret, self.anchor));
		(self.caret, self.anchor) = (at, at);
		self.want_disp = None;
		self.reveal = Some(None);
	}

	// ponytail: lines are logical lines, so with wrapping on this is not the row above / below
	fn add_line_cursor(&mut self, down: bool) {
		let (line, col) = self.buf.line_col(self.caret);
		let want = disp_col(&self.buf.line_text(line), col);
		let target = if down { line + 1 } else { line.wrapping_sub(1) };
		if target >= self.buf.len_lines() {
			return;
		}
		let at = self.buf.idx_at(target, col_from_disp(&self.buf.line_text(target), want));
		self.add_cursor(at);
	}

	fn undo(&mut self) {
		if self.readonly {
			return;
		}
		if let Some(c) = self.buf.undo() {
			self.set_caret_after_history(c);
		}
	}

	fn redo(&mut self) {
		if self.readonly {
			return;
		}
		if let Some(c) = self.buf.redo() {
			self.set_caret_after_history(c);
		}
	}

	fn set_caret_after_history(&mut self, c: usize) {
		let c = self.buf.normalize(c);
		self.caret = c;
		self.anchor = c;
		self.want_disp = None;
		self.reveal = Some(None);
		self.changed = true;
		self.wrap.valid = false;      // the text changed in a way that was not tracked line by line
		self.invalidate_syntax();
	}

	// ---------------------------------------------------------------- moving

	fn move_to(&mut self, idx: usize, extend: bool) {
		let idx = self.buf.normalize(idx);
		self.caret = idx;
		if !extend {
			self.anchor = idx;
		}
		self.want_disp = None;
		self.buf.break_group();
		self.reveal = Some(None);
	}

	// Up / Down / PageUp / PageDown. Remembers the column across short lines.
	fn move_vertical(&mut self, delta: isize, extend: bool) {
		if self.wrap_on {
			return self.move_visual(delta, extend);
		}
		let (line, col) = self.buf.line_col(self.caret);
		let want = self.want_disp.unwrap_or_else(|| disp_col(&self.buf.line_text(line), col));
		let target = line as isize + delta;
		let new = if target < 0 {
			0
		} else if target as usize >= self.buf.len_lines() {
			self.buf.len_chars()
		} else {
			let t = target as usize;
			let col = col_from_disp(&self.buf.line_text(t), want);
			self.buf.idx_at(t, col)
		};
		self.move_to(new, extend);
		self.want_disp = Some(want);
	}

	// Up / Down / PageUp / PageDown by drawn rows (wrapping on). `want_disp` is then the column inside the row.
	fn move_visual(&mut self, delta: isize, extend: bool) {
		let (mut line, col) = self.buf.line_col(self.caret);
		let mut breaks = self.line_breaks(line);
		let mut sub = breaks.partition_point(|&s| s <= col).saturating_sub(1);
		let want = self.want_disp.unwrap_or_else(|| {
			let text = self.buf.line_text(line);
			disp_col(&text, col) - disp_col(&text, breaks[sub])
		});
		for _ in 0..delta.unsigned_abs() {
			if delta < 0 {
				if sub > 0 {
					sub -= 1;
				} else if line > 0 {
					line -= 1;
					breaks = self.line_breaks(line);
					sub = breaks.len() - 1;
				} else {
					return self.move_to(0, extend);
				}
			} else if sub + 1 < breaks.len() {
				sub += 1;
			} else if line + 1 < self.buf.len_lines() {
				line += 1;
				breaks = self.line_breaks(line);
				sub = 0;
			} else {
				return self.move_to(self.buf.len_chars(), extend);
			}
		}
		let (first, end) = (breaks[sub], breaks.get(sub + 1).copied());
		let row_text = self.buf.line_slice(line, first, end.unwrap_or(usize::MAX));
		let mut c = first + col_from_disp(&row_text, want);
		if let Some(e) = end {
			c = c.min(e.saturating_sub(1).max(first));   // never onto the next row
		}
		self.move_to(self.buf.idx_at(line, c), extend);
		self.want_disp = Some(want);
	}

	// Home / End: the start / end of the drawn row the caret is on; pressed again at that spot, the start / end
	// of the whole line (without wrap the two are the same).
	// ponytail: End stops before a row's last char, like Up/Down do, so the caret is not drawn on the next row;
	// on a row that ends in a blank that is the end of the visible text.
	fn row_edge(&self, line: usize, end: bool) -> usize {
		let col = self.buf.line_col(self.caret).1;
		let breaks = self.line_breaks(line);
		let sub = breaks.partition_point(|&s| s <= col).saturating_sub(1);
		let row = if !end {
			self.buf.idx_at(line, breaks[sub])
		} else {
			match breaks.get(sub + 1) {
				Some(&next) => self.buf.idx_at(line, next.saturating_sub(1).max(breaks[sub])),
				None => self.buf.line_end(line),
			}
		};
		if row != self.caret {
			return row;
		}
		if end { self.buf.line_end(line) } else { self.buf.line_to_char(line) }
	}

	fn handle_key(&mut self, key: Key, m: Modifiers) {
		let cmd = m.command && !m.alt;
		match key {
			Key::Space if m.ctrl && !m.alt && !m.shift => {
				self.comp_request = Some(true);
				return;
			}
			Key::D if cmd => return self.add_next_occurrence(),
			Key::ArrowUp | Key::ArrowDown if m.ctrl && m.alt => return self.add_line_cursor(key == Key::ArrowDown),
			Key::A | Key::Z | Key::Y | Key::M if cmd => {   // these act on the text as a whole
				self.extra.clear();
				self.snippet = None;
			}
			_ => {}
		}
		self.each(|e| e.key_one(key, m));
	}

	fn key_one(&mut self, key: Key, m: Modifiers) {
		let shift = m.shift;
		let word = m.ctrl || m.alt;        // Ctrl+arrows (Alt+arrows on a Mac)
		let cmd = m.command && !m.alt;     // shortcuts; Ctrl+Alt is AltGr on some keyboards
		let (line, _) = self.buf.line_col(self.caret);
		let rows = self.page_rows as isize;

		match key {
			Key::ArrowLeft => match self.selection() {
				Some((a, _)) if !shift && !word => self.move_to(a, false),
				_ => {
					let to = if word { self.buf.word_left(self.caret) } else { self.buf.prev_idx(self.caret) };
					self.move_to(to, shift);
				}
			},
			Key::ArrowRight => match self.selection() {
				Some((_, b)) if !shift && !word => self.move_to(b, false),
				_ => {
					let to = if word { self.buf.word_right(self.caret) } else { self.buf.next_idx(self.caret) };
					self.move_to(to, shift);
				}
			},
			Key::ArrowUp => self.move_vertical(-1, shift),
			Key::ArrowDown => self.move_vertical(1, shift),
			Key::PageUp => self.move_vertical(-rows, shift),
			Key::PageDown => self.move_vertical(rows, shift),
			Key::Home => {
				let to = if m.ctrl || m.mac_cmd { 0 } else { self.row_edge(line, false) };
				self.move_to(to, shift);
			}
			Key::End => {
				let to = if m.ctrl || m.mac_cmd { self.buf.len_chars() } else { self.row_edge(line, true) };
				self.move_to(to, shift);
			}
			Key::Backspace => self.backspace(word),
			Key::Delete => self.delete_forward(word),
			Key::Enter => self.insert_newline(),
			Key::Tab if shift && !cmd => self.shift_lines(true),
			Key::Tab if !cmd => match self.selection() {
				Some((a, b)) if self.buf.line_col(a).0 != self.buf.line_col(b).0 => self.shift_lines(false),
				_ => self.type_text("\t"),
			},
			Key::A if cmd => {
				self.anchor = 0;
				self.caret = self.buf.len_chars();
				self.want_disp = None;
				self.buf.break_group();
			}
			Key::M if cmd => { self.jump_to_partner(); }
			Key::Z if cmd && shift => self.redo(),
			Key::Z if cmd => self.undo(),
			Key::Y if cmd => self.redo(),
			_ => {}
		}
	}

	// Copy and cut hand their text back through `copied`, so this needs no egui context.
	fn handle_event(&mut self, ev: &egui::Event, copied: &mut Option<String>) {
		// the completion list takes Up, Down, Enter and Tab while it is open
		if self.comp.is_some() {
			if let egui::Event::Key { key, pressed: true, modifiers, .. } = ev {
				if modifiers.is_none() {
					match key {
						Key::ArrowUp | Key::ArrowDown => {
							if let Some(c) = &mut self.comp {
								let n = c.shown.len();
								c.sel = if *key == Key::ArrowDown { (c.sel + 1) % n } else { (c.sel + n - 1) % n };
							}
							return;
						}
						Key::Enter | Key::Tab => return self.comp_accept(),
						_ => {}
					}
				}
			}
		}
		if self.comp.is_none() && self.snippet.is_some() {
			if let egui::Event::Key { key: Key::Tab, pressed: true, modifiers, .. } = ev {
				if (modifiers.is_none() || *modifiers == Modifiers::SHIFT) && self.snippet_tab(!modifiers.shift) {
					return;
				}
			}
		}
		self.handle_event_plain(ev, copied);
		match ev {
			egui::Event::Text(t) => self.comp_text(t),
			egui::Event::Key { pressed: true, .. } | egui::Event::Paste(_) | egui::Event::Cut => self.comp_refresh(),
			_ => {}
		}
	}

	fn handle_event_plain(&mut self, ev: &egui::Event, copied: &mut Option<String>) {
		match ev {
			egui::Event::Text(t) => {
				let t: String = t.chars().filter(|c| !c.is_control()).collect();
				if !t.is_empty() {
					self.each(|e| e.type_typed(&t));
				}
			}
			egui::Event::Paste(s) => {
				// as many lines as cursors (what Copy gives): one line each, else the whole text at every cursor
				let lines: Vec<&str> = s.lines().collect();
				if !self.extra.is_empty() && lines.len() == self.extra.len() + 1 {
					let mut it = lines.into_iter().rev();
					self.each(|e| e.paste(it.next().unwrap_or("")));
				} else {
					self.each(|e| e.paste(s));
				}
			}
			egui::Event::Copy => {
				if let Some(s) = self.selected_text() {
					*copied = Some(s);
				}
			}
			egui::Event::Cut => {
				if let Some(s) = self.selected_text() {
					*copied = Some(s);
					self.each(|e| { e.delete_selection(); });
				}
			}
			egui::Event::Key { key, pressed: true, modifiers, .. } => self.handle_key(*key, *modifiers),
			_ => {}
		}
	}

	// ---------------------------------------------------------------- layout

	// the first column of every drawn row of a line ([0] when not wrapping)
	fn line_breaks(&self, line: usize) -> Vec<usize> {
		if !self.wrap_on {
			return vec![0];
		}
		let mut v = Vec::new();
		wrap_rows(&self.buf.line_text(line), self.wrap_cols, |c| v.push(c));
		v
	}

	// how many rows are drawn in all
	fn total_rows(&self) -> usize {
		if self.wrap_on { *self.wrap.prefix.last().unwrap_or(&1) } else { self.buf.len_lines() }
	}

	// (line, row within the line) of a drawn row
	fn row_to_line(&self, row: usize) -> (usize, usize) {
		if !self.wrap_on {
			return (row, 0);
		}
		let p = &self.wrap.prefix;
		let line = p.partition_point(|&s| s <= row).saturating_sub(1).min(p.len().saturating_sub(2));
		(line, row - p[line].min(row))
	}

	// the drawn row where a line starts
	fn line_to_row(&self, line: usize) -> usize {
		if self.wrap_on { self.wrap.prefix[line.min(self.wrap.prefix.len() - 1)] } else { line }
	}

	// One drawn row of a line (`breaks` is line_breaks(line)). A very long line that is not wrapped
	// only gets the part around the visible columns.
	fn layout_vrow(&self, ui: &egui::Ui, line: usize, sub: usize, breaks: &[usize], v: &View) -> Row {
		let len = self.buf.line_len(line);
		let (first_col, last_col) = if self.wrap_on {
			(breaks[sub].min(len), breaks.get(sub + 1).copied().unwrap_or(len).min(len))
		} else if len > LONG_LINE {
			let first = ((v.hx0 - v.text_x) / v.char_w).floor().max(0.0) as usize;
			let first = first.saturating_sub(LONG_MARGIN).min(len);
			let cols = ((v.hx1 - v.hx0) / v.char_w).ceil().max(0.0) as usize + 2 * LONG_MARGIN;
			(first, (first + cols).min(len))
		} else {
			(0, len)
		};
		let text = self.buf.line_slice(line, first_col, last_col);
		let colored = self.syntax_job(line, first_col, len, &text, v);
		let galley = match colored {
			Some(job) => ui.painter().layout_job(job),
			None => ui.painter().layout_no_wrap(expand_tabs(&text), v.font.clone(), v.color),
		};
		let x = if self.wrap_on { v.text_x } else { v.text_x + first_col as f32 * v.char_w };   // a long line is assumed tab-free before the visible part
		Row { galley, text, first_col, last_col, x }
	}

	// the colored runs of a laid out row, when syntax highlighting has colors for it
	fn syntax_job(&self, line: usize, first_col: usize, len: usize, text: &str, v: &View) -> Option<egui::text::LayoutJob> {
		let pal = self.syntax_palette.as_ref()?;
		let hl = self.syntax.as_ref()?.hl();
		if hl.groups.is_empty() || len > LONG_LINE {
			return None;
		}
		let base = self.buf.rope()?.line_to_byte(line) + if first_col > 0 { self.buf.line_slice(line, 0, first_col).len() } else { 0 };
		syntax::job(text, base, hl, &v.font, v.color, pal, TAB_WIDTH)
	}

	// char index under a screen position
	// `content_y`: the y of the position inside the content, in f64 (f32 is too coarse for millions of lines)
	fn hit(&self, ui: &egui::Ui, pos: Pos2, origin: Pos2, content_y: f64, v: &View) -> usize {
		let y = content_y - TOP_PAD as f64;
		let vrow = if y <= 0.0 { 0 } else { ((y / v.row_h as f64) as usize).min(self.total_rows() - 1) };
		let (line, sub) = self.row_to_line(vrow);
		let breaks = self.line_breaks(line);
		let sub = sub.min(breaks.len() - 1);
		let row = self.layout_vrow(ui, line, sub, &breaks, v);
		let disp = row.galley.cursor_from_pos(vec2(pos.x - origin.x - row.x, 0.0)).index.0;
		let mut col = row.first_col + col_from_disp(&row.text, disp);
		if sub + 1 < breaks.len() {
			col = col.min(row.last_col.saturating_sub(1).max(row.first_col));   // a click right of a wrapped row stays on that row
		}
		self.buf.normalize(self.buf.idx_at(line, col))
	}

	// ---------------------------------------------------------------- wrapping

	fn count_rows(buf: &Buffer, line: usize, cols: usize) -> u32 {
		let mut n = 0;
		wrap_rows(&buf.line_text(line), cols, |_| n += 1);
		n
	}

	// count the rows of every line again (the text was replaced, or the window changed width)
	fn rebuild_rows(&mut self, cols: usize) {
		self.wrap.rows = self.buf.lines_from(0).map(|(_, text)| {
			let mut n = 0;
			wrap_rows(&text, cols, |_| n += 1);
			n
		}).collect();
		self.wrap.cols = cols;
		self.wrap.valid = true;
		self.wrap.rebuild_prefix();
	}

	// ---------------------------------------------------------------- the widget

	// Draws the editor and handles its input. Returns true when the text was edited.
	// `focus`: take keyboard focus now (the app just switched back from the command bar).
	pub fn show(&mut self, ui: &mut egui::Ui, id: Id, st: &EditorStyle, highlight: Option<&Regex>, focus: bool) -> bool {
		let font = FontId::monospace(st.font_px);
		let weak = ui.visuals().weak_text_color();

		// measure a real glyph: the font may have been replaced with `set font`
		let m = ui.painter().layout_no_wrap("M".to_owned(), font.clone(), st.font).size();
		let (char_w, row_h) = (m.x.max(1.0), m.y.max(1.0));

		self.pairs.clone_from(&st.pairs);

		// a large file never wraps
		let wrap_on = st.wrap && !self.buf.large();
		if wrap_on != self.wrap_on {
			self.wrap_on = wrap_on;
			self.wrap.valid = false;
			self.want_disp = None;
			self.reveal = Some(Some(Align::Center));    // the same text is somewhere else now
		}

		if focus {
			ui.memory_mut(|mem| mem.request_focus(id));
		}
		let has_focus = ui.memory(|mem| mem.has_focus(id));

		if has_focus {
			ui.memory_mut(|mem| mem.set_focus_lock_filter(id, egui::EventFilter {
				tab: true,
				horizontal_arrows: true,
				vertical_arrows: true,
				..Default::default()
			}));
			// ponytail: on the frame focus is handed over, this frame's keys (the Enter that ran the command) are not ours
			let events = if focus { vec![] } else { ui.input(|i| i.events.clone()) };
			let mut copied = None;
			for ev in &events {
				self.handle_event(ev, &mut copied);
			}
			if let Some(text) = copied {
				ui.ctx().copy_text(text);
			}
		}

		let n_lines = self.buf.len_lines();
		let digits = n_lines.to_string().len().max(2);
		let gutter_w = ui.painter().layout_no_wrap("0".repeat(digits), font.clone(), weak).size().x;
		let text_x = if st.line_numbers { gutter_w + 12.0 } else { 5.0 };

		let pass = ui.ctx().cumulative_pass_nr();
		if self.last_pass != 0 && pass > self.last_pass + 1 {
			self.restore_scroll = true;     // shown again after being parked
		}
		self.last_pass = pass;

		let before = (self.caret, self.anchor);

		let area = if self.wrap_on {
			// the scroll bar always takes its room, so the wrap width does not change when it appears
			egui::ScrollArea::vertical().scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
		} else {
			egui::ScrollArea::both()
		};
		ui.spacing_mut().scroll.kinetic.rubber_band = false;   // ponytail: the spring pulled a restored offset back to the limits the last buffer left in the shared area
		let mut area = area.id_salt("edit_area_scroll").auto_shrink(false).animated(false);   // ponytail: no scroll-to animation; egui never cancels a running one on scroll_offset, so it slid back to the previous buffer. Wheel smoothing is separate
		if self.reset_scroll {
			area = area.scroll_offset(Vec2::ZERO);
			self.reset_scroll = false;
		} else if self.restore_scroll {
			area = area.scroll_offset(self.scroll);
			self.reveal = None;   // a caret move still waiting from before we were parked would drag the window to the caret
		}
		self.restore_scroll = false;

		let mut caret_at: Option<Pos2> = None;
		let mut hover_at: Option<(Pos2, usize)> = None;
		let shown = area.show_viewport(ui, |ui, viewport| {
			let v = View { font: font.clone(), color: st.font, char_w, row_h, text_x, hx0: viewport.min.x, hx1: viewport.max.x };
			self.page_rows = ((viewport.height() / row_h) as usize).saturating_sub(1).max(1);

			if self.wrap_on {
				let cols = ((viewport.width() - text_x - WRAP_RIGHT_PAD) / char_w).floor().max(1.0) as usize;
				if cols != self.wrap.cols || !self.wrap.valid || self.wrap.rows.len() != n_lines {
					self.rebuild_rows(cols);
				}
				self.wrap_cols = cols;
			}
			let n_rows = self.total_rows();

			let content_w = if self.wrap_on { viewport.width() } else { (text_x + (self.max_disp_cols as f32 + 4.0) * char_w + 5.0).max(viewport.width()) };
			let content_h = (2.0 * TOP_PAD + n_rows as f32 * row_h).max(viewport.height());
			let (rect, _) = ui.allocate_exact_size(vec2(content_w, content_h), Sense::hover());
			let origin = rect.min;
			let response = ui.interact(rect, id, Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Text);

			// content y of a screen position, relative to the top of the window (keeps f32 numbers small)
			let clip = ui.clip_rect();
			let y0 = viewport.min.y as f64;
			let content_y = |p: Pos2| (p.y - clip.min.y) as f64 + y0;

			// mouse
			let shift = ui.input(|i| i.modifiers.shift);
			if response.clicked() || response.drag_started() {
				response.request_focus();
			}
			let alt = ui.input(|i| i.modifiers.alt);
			if response.clicked() && alt {
				if let Some(p) = response.interact_pointer_pos() {
					self.add_cursor(self.hit(ui, p, origin, content_y(p), &v));
				}
			} else if response.triple_clicked() {
				self.extra.clear();
				if let Some(p) = response.interact_pointer_pos() {
					let line = self.buf.char_to_line(self.hit(ui, p, origin, content_y(p), &v));
					self.anchor = self.buf.line_to_char(line);
					self.caret = if line + 1 < n_lines { self.buf.line_to_char(line + 1) } else { self.buf.len_chars() };
					self.reveal = Some(None);
				}
			} else if response.double_clicked() {
				self.extra.clear();
				if let Some(p) = response.interact_pointer_pos() {
					let (a, b) = self.buf.word_range(self.hit(ui, p, origin, content_y(p), &v));
					self.anchor = a;
					self.caret = b;
					self.reveal = Some(None);
				}
			} else if response.clicked() {
				self.extra.clear();
				if let Some(p) = response.interact_pointer_pos() {
					self.move_to(self.hit(ui, p, origin, content_y(p), &v), shift);
				}
			} else if response.drag_started() {
				self.extra.clear();
				// the drag is detected a few pixels after the press: the selection starts where the press was
				if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
					let idx = self.hit(ui, p, origin, content_y(p), &v);
					self.move_to(idx, shift);
					if let Some(p) = response.interact_pointer_pos() {
						self.caret = self.hit(ui, p, origin, content_y(p), &v);
					}
				}
			} else if response.dragged() {
				if let Some(p) = response.interact_pointer_pos() {
					self.caret = self.hit(ui, p, origin, content_y(p), &v);
					self.want_disp = None;
					self.reveal = Some(None);       // scrolls while the pointer is outside the window
				}
			}

			// a problem under the mouse (the box opens after the mouse has rested on it)
			hover_at = None;
			if self.diag_float && !self.diagnostics.is_empty() {
				if let Some(p) = response.hover_pos().filter(|p| p.x >= clip.min.x + text_x && !response.dragged()) {
					let i = self.hit(ui, p, origin, content_y(p), &v);
					if !self.diags_at(i, false).is_empty() {
						hover_at = Some((p, i));
					}
				}
			}
			let now = ui.input(|i| i.time);
			if self.hover_idx != hover_at.map(|h| h.1) {
				(self.hover_idx, self.hover_since) = (hover_at.map(|h| h.1), now);
			}

			// drawn rows on screen
			let first = (((y0 - TOP_PAD as f64) / row_h as f64).floor().max(0.0) as usize).min(n_rows);
			let last = (((viewport.max.y as f64 - TOP_PAD as f64) / row_h as f64).ceil().max(0.0) as usize).min(n_rows);
			// the screen y of a drawn row, computed relative to the top of the window
			let row_y = |r: usize| clip.min.y + ((TOP_PAD as f64 + r as f64 * row_h as f64) - y0) as f32;
			self.update_highlight(first, last, ui.ctx());
			let mut rows: Vec<VRow> = Vec::new();
			let mut cached: Option<(usize, Vec<usize>)> = None;   // the breaks of the line of the previous row
			for r in first..last {
				let (line, sub) = self.row_to_line(r);
				if cached.as_ref().map(|c| c.0) != Some(line) {
					cached = Some((line, self.line_breaks(line)));
				}
				let breaks = &cached.as_ref().unwrap().1;
				let sub = sub.min(breaks.len() - 1);
				rows.push(VRow { vrow: r, line, sub, last: sub + 1 == breaks.len(), row: self.layout_vrow(ui, line, sub, breaks, &v) });
			}
			if !self.wrap_on {
				for vr in &rows {
					let used = disp_col(&vr.row.text, vr.row.text.chars().count()) + vr.row.first_col;
					self.max_disp_cols = self.max_disp_cols.max(used);
				}
			}

			let painter = ui.painter().clone();
			painter.rect_filled(clip, 0.0, st.background);

			// the caret's line, under everything else (a wrapped line is painted on all its rows)
			if let Some(color) = self.cursorline {
				let caret_line = self.buf.line_col(self.caret).0;
				for vr in rows.iter().filter(|vr| vr.line == caret_line) {
					let y = row_y(vr.vrow);
					painter.rect_filled(Rect::from_min_max(pos2(clip.min.x, y), pos2(clip.max.x, y + row_h)), 0.0, color);
				}
			}

			// the bracket at the caret and its partner
			if let (Some(color), Some((a, b))) = (self.match_color, self.bracket_match()) {
				for idx in [a, b] {
					let (line, col) = self.buf.line_col(idx);
					if let Some(vr) = rows.iter().find(|vr| vr.line == line && col >= vr.row.first_col && col < vr.row.last_col) {
						let (x0, x1) = (origin.x + vr.row.x_of(col, &v), origin.x + vr.row.x_of(col + 1, &v));
						painter.rect_filled(Rect::from_min_max(pos2(x0, row_y(vr.vrow)), pos2(x1, row_y(vr.vrow) + row_h)), 2.0, color);
					}
				}
			}

			// selection (of every cursor)
			let sels: Vec<(usize, usize)> = self.extra.iter().chain(&[(self.caret, self.anchor)])
				.map(|&(c, a)| (c.min(a), c.max(a))).filter(|(a, b)| a != b).collect();
			for (a, b) in sels {
				for vr in &rows {
					let (line, row) = (vr.line, &vr.row);
					let start = self.buf.line_to_char(line);
					let next = if line + 1 < n_lines { self.buf.line_to_char(line + 1) } else { self.buf.len_chars() };
					if b <= start || a >= next {
						continue;
					}
					let len = self.buf.line_len(line);
					let ca = if a <= start { 0 } else { self.buf.line_col(a).1.min(len) };
					let cb = if b >= next { len } else { self.buf.line_col(b).1.min(len) };
					let (ca, cb) = if self.wrap_on { (ca.max(row.first_col), cb.min(row.last_col)) } else { (ca, cb) };
					let eol = vr.last && b > self.buf.line_end(line) && line + 1 < n_lines;   // the line ending is selected too: show it
					if ca > cb || (ca == cb && !eol && self.wrap_on) {
						continue;
					}
					let x0 = origin.x + row.x_of(ca, &v);
					let mut x1 = origin.x + row.x_of(cb, &v);
					if eol {
						x1 += char_w * 0.5;
					}
					painter.rect_filled(Rect::from_min_max(pos2(x0, row_y(vr.vrow)), pos2(x1, row_y(vr.vrow) + row_h)), 0.0, st.selection);
				}
			}

			// text
			for vr in &rows {
				painter.galley(pos2(origin.x + vr.row.x, row_y(vr.vrow)), vr.row.galley.clone(), st.font);
			}

			// search matches, translucent over the text. When wrapping, matches are found in the whole line and
			// cut to each row, so one that crosses a break is painted on both rows.
			if let Some(re) = highlight {
				let color = st.search.gamma_multiply(0.45);
				let mut budget = MAX_HIGHLIGHTS;
				let mut of_line: Option<(usize, Vec<(usize, usize)>)> = None;   // the matches of the line the previous row belongs to
				'rows: for vr in &rows {
					let row = &vr.row;
					let whole = self.wrap_on && self.buf.line_len(vr.line) <= WRAP_MATCH_MAX;
					let spans = if whole {
						if of_line.as_ref().map(|l| l.0) != Some(vr.line) {
							of_line = Some((vr.line, match_spans(re, &self.buf.line_text(vr.line), 0)));
						}
						of_line.as_ref().unwrap().1.clone()
					} else {
						match_spans(re, &row.text, row.first_col)
					};
					for (start, len) in spans {
						let (a, b) = if whole { (start.max(row.first_col), (start + len).min(row.last_col)) } else { (start, start + len) };
						if a >= b {
							continue;
						}
						if budget == 0 {
							break 'rows;
						}
						budget -= 1;
						let (x0, x1) = (origin.x + row.x_of(a, &v), origin.x + row.x_of(b, &v));
						painter.rect_filled(Rect::from_min_max(pos2(x0, row_y(vr.vrow)), pos2(x1, row_y(vr.vrow) + row_h)), 2.0, color);
					}
				}
			}

			// diagnostics: a line under the range, in the color of its severity
			if let Some(colors) = self.diag_colors.filter(|_| !self.diagnostics.is_empty()) {
				for vr in &rows {
					let row = &vr.row;
					let first = self.diagnostics.partition_point(|d| d.line < vr.line);
					for d in self.diagnostics[first..].iter().take_while(|d| d.line == vr.line) {
						let end = if d.to == d.from { d.from + 1 } else { d.to };
						let (a, b) = (d.from.max(row.first_col), end.min(row.last_col + usize::from(vr.last)));
						if a >= b {
							continue;
						}
						let (x0, x1) = (origin.x + row.x_of(a, &v), origin.x + row.x_of(b, &v));
						let y = row_y(vr.vrow) + row_h;
						let color = colors[(d.severity as usize).clamp(1, 4) - 1];
						painter.rect_filled(Rect::from_min_max(pos2(x0, y - 2.0), pos2(x1.max(x0 + 2.0), y)), 0.0, color);
					}
				}
			}

			// caret
			let (mut cx, mut cy) = (0.0, 0.0);      // where the main caret is: the window scrolls to it
			let carets: Vec<usize> = std::iter::once(self.caret).chain(self.extra.iter().map(|e| e.0)).collect();
			for (k, &caret) in carets.iter().enumerate() {
				let (cline, ccol) = self.buf.line_col(caret);
				let cbreaks = self.line_breaks(cline);
				let csub = cbreaks.partition_point(|&s| s <= ccol).saturating_sub(1);   // at a row boundary the caret belongs to the next row
				let crow = self.layout_vrow(ui, cline, csub, &cbreaks, &v);
				let x = origin.x + crow.x_of(ccol, &v);
				let y = row_y(self.line_to_row(cline) + csub);
				if k == 0 {
					(cx, cy) = (x, y);
				}
				if has_focus {
					if st.block_caret {
						let next = origin.x + crow.x_of(ccol + 1, &v);
						let w = if next > x { next - x } else { char_w };    // end of line: no glyph, use a space
						painter.rect_filled(Rect::from_min_size(pos2(x, y), vec2(w, row_h)), 0.0, st.caret.gamma_multiply(0.5));
					} else {
						painter.rect_filled(Rect::from_min_size(pos2(x, y), vec2(1.5, row_h)), 0.0, st.caret);
					}
				}
			}

			// line numbers: drawn last, and they stay in place when scrolling sideways (a wrapped line is numbered on its first row)
			painter.rect_filled(Rect::from_min_max(clip.min, pos2(clip.min.x + text_x, clip.max.y)), 0.0, st.background);
			if st.line_numbers {
				let caret_line = self.buf.line_col(self.caret).0;
				for vr in rows.iter().filter(|vr| vr.sub == 0) {
					if let Some(label) = gutter_label(vr.line, caret_line, self.relative, self.relative_range) {
						painter.text(pos2(clip.min.x + text_x - 6.0, row_y(vr.vrow)), egui::Align2::RIGHT_TOP, label.to_string(), font.clone(), weak);
					}
				}
			}

			caret_at = Some(pos2(cx, cy));

			// scroll the caret into view (the gutter covers the left of the window)
			if let Some(align) = self.reveal.take() {
				let r = Rect::from_min_max(pos2(cx - text_x - char_w, cy), pos2(cx + 3.0 * char_w, cy + row_h));
				ui.scroll_to_rect(r, align);
			}
		});
		self.scroll = shown.state.clamped_offset();

		if (self.caret, self.anchor) != self.still_pos || self.changed {
			(self.still_since, self.still_pos) = (ui.input(|i| i.time), (self.caret, self.anchor));   // moved from outside too (a jump)
		}

		// the completion list: gone when the editor lost the keyboard or the caret left the word (a click, for one)
		if self.comp.is_some() {
			let start = self.comp.as_ref().map_or(0, |c| c.start);
			if !has_focus || self.comp_prefix(start).is_none() || !self.extra.is_empty() || self.caret != self.anchor {
				self.comp = None;
			} else if let Some(at) = caret_at {
				self.paint_completion(ui, at, &font, char_w, row_h);
			}
		}
		if let Some((p, i)) = hover_at {
			self.paint_diag_float(ui, self.diags_at(i, false), self.hover_since, pos2(p.x, p.y - row_h / 2.0), &font, char_w, row_h);
		} else if has_focus && self.caret == self.anchor {
			if let Some(at) = caret_at {
				self.paint_diag_float(ui, self.diags_at_caret(), self.still_since, at, &font, char_w, row_h);
			}
		}

		if self.buf.scanning() {
			ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));   // the line count is still growing
		}
		if (self.caret, self.anchor) != before || self.changed {
			ui.ctx().request_repaint();   // the status bar was drawn before this and shows the old position
		}
		std::mem::take(&mut self.changed)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn ed(text: &str) -> Editor {
		let mut e = Editor::new();
		e.load(Buffer::from_text(text));
		e
	}

	fn press(e: &mut Editor, key: Key, m: Modifiers) {
		e.handle_event(&egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: m }, &mut None);
	}

	fn text(e: &mut Editor, t: &str) {
		e.handle_event(&egui::Event::Text(t.to_owned()), &mut None);
	}

	fn doc(e: &Editor) -> String {
		e.buf.slice_string(0, e.buf.len_chars())
	}

	// a real Ctrl key event on Linux/Windows carries both flags
	const CMD: Modifiers = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };

	#[test]
	fn typing_enter_backspace() {
		let mut e = ed("");
		text(&mut e, "a");
		text(&mut e, "b");
		press(&mut e, Key::Enter, Modifiers::NONE);
		text(&mut e, "c");
		assert_eq!(doc(&e), "ab\nc");
		press(&mut e, Key::Backspace, Modifiers::NONE);
		press(&mut e, Key::Backspace, Modifiers::NONE);
		assert_eq!(doc(&e), "ab");
		assert_eq!(e.line_col_1based(), (1, 3));
	}

	#[test]
	fn up_down_remember_the_column() {
		let mut e = ed("abcdef\nab\nabcdef");
		e.move_to(5, false);
		press(&mut e, Key::ArrowDown, Modifiers::NONE);
		assert_eq!(e.line_col_1based(), (2, 3));
		press(&mut e, Key::ArrowDown, Modifiers::NONE);
		assert_eq!(e.line_col_1based(), (3, 6));
		press(&mut e, Key::ArrowUp, Modifiers::NONE);
		press(&mut e, Key::ArrowLeft, Modifiers::NONE);
		press(&mut e, Key::ArrowDown, Modifiers::NONE);
		assert_eq!(e.line_col_1based(), (3, 2));       // a horizontal move forgets the wanted column
	}

	#[test]
	fn selection_replace_and_collapse() {
		let mut e = ed("hello world");
		press(&mut e, Key::ArrowRight, Modifiers::SHIFT);
		press(&mut e, Key::ArrowRight, Modifiers::SHIFT);
		assert_eq!(e.selected_text().as_deref(), Some("he"));
		press(&mut e, Key::ArrowRight, Modifiers::NONE);    // collapses to the right end
		assert_eq!(e.caret, 2);
		assert!(e.selection().is_none());
		press(&mut e, Key::A, CMD);
		text(&mut e, "x");
		assert_eq!(doc(&e), "x");
	}

	#[test]
	fn cut_copy_paste_undo() {
		let mut e = ed("one two");
		e.anchor = 0;
		e.caret = 3;
		let mut copied = None;
		e.handle_event(&egui::Event::Cut, &mut copied);
		assert_eq!(copied.as_deref(), Some("one"));
		assert_eq!(doc(&e), " two");
		e.move_to(4, false);
		e.handle_event(&egui::Event::Paste("1\r\n2".to_owned()), &mut None);
		assert_eq!(doc(&e), " two1\n2");              // line endings follow the file
		press(&mut e, Key::Z, CMD);
		assert_eq!(doc(&e), " two");
		press(&mut e, Key::Z, CMD);
		assert_eq!(doc(&e), "one two");
		press(&mut e, Key::Y, CMD);
		assert_eq!(doc(&e), " two");
	}

	#[test]
	fn crlf_file_keeps_crlf() {
		let mut e = ed("a\r\nb");
		press(&mut e, Key::ArrowRight, Modifiers::NONE);
		press(&mut e, Key::ArrowRight, Modifiers::NONE);     // over the whole CRLF
		assert_eq!(e.line_col_1based(), (2, 1));
		press(&mut e, Key::Backspace, Modifiers::NONE);      // removes the whole CRLF
		assert_eq!(doc(&e), "ab");
		press(&mut e, Key::Enter, Modifiers::NONE);
		assert_eq!(doc(&e), "a\r\nb");
	}

	#[test]
	fn word_delete_and_home_end() {
		let mut e = ed("foo bar");
		press(&mut e, Key::End, Modifiers::NONE);
		press(&mut e, Key::Backspace, CMD);
		assert_eq!(doc(&e), "foo ");
		press(&mut e, Key::Home, Modifiers::NONE);
		press(&mut e, Key::Delete, CMD);
		assert_eq!(doc(&e), "");
	}

	#[test]
	fn ctrl_backspace_and_delete_stay_on_their_line() {
		let mut e = ed("abc  \ndef ghi");
		e.jump_to(6);                                              // start of line 2
		press(&mut e, Key::Backspace, CMD);
		assert_eq!(doc(&e), "abc  def ghi");                       // only the line break went
		assert_eq!(e.caret, 5);
		let mut e = ed("abc\n   x");
		e.jump_to(7);                                              // after the blanks, before x
		press(&mut e, Key::Backspace, CMD);
		assert_eq!(doc(&e), "abc\nx");                             // the blanks, not the line above
		let mut e = ed("a\r\nb");
		e.jump_to(3);
		press(&mut e, Key::Backspace, CMD);
		assert_eq!(doc(&e), "ab");                                 // a CRLF is one break
		let mut e = ed("foo bar");
		e.jump_to(7);
		press(&mut e, Key::Backspace, CMD);
		assert_eq!(doc(&e), "foo ");                               // inside a line: as before
		let mut e = ed("abc  \ndef");
		e.jump_to(3);
		press(&mut e, Key::Delete, CMD);
		assert_eq!(doc(&e), "abc\ndef");                           // the blanks up to the end of the line
		press(&mut e, Key::Delete, CMD);
		assert_eq!(doc(&e), "abcdef");                             // at the end: only the line break
	}

	#[test]
	fn tab_columns() {
		assert_eq!(disp_col("\tab", 1), 4);
		assert_eq!(disp_col("\tab", 3), 6);
		assert_eq!(col_from_disp("\tab", 4), 1);
		assert_eq!(col_from_disp("\tab", 1), 0);     // inside the tab: the nearer side
		assert_eq!(col_from_disp("\tab", 3), 1);
		assert_eq!(col_from_disp("\tab", 99), 3);
	}

	// Manual: JOT_BIG=/path/to/huge.txt cargo test --release big_file -- --ignored --nocapture
	#[test]
	#[ignore]
	fn big_file() {
		use std::time::Instant;
		let path = std::env::var("JOT_BIG").expect("set JOT_BIG to a big text file");
		let t = Instant::now();
		let b = Buffer::open(std::path::Path::new(&path)).unwrap();
		println!("open: {:?}, read_only = {}", t.elapsed(), b.read_only());
		let mut e = Editor::new();
		e.load(b);

		let ctx = egui::Context::default();
		let st = EditorStyle {
			background: Color32::BLACK, font: Color32::WHITE, caret: Color32::WHITE, selection: Color32::GRAY,
			search: Color32::YELLOW, block_caret: true, line_numbers: true, font_px: 16.0, wrap: false, pairs: Vec::new(),
		};
		let id = Id::new("big");
		let clock = std::cell::Cell::new(0.0);   // egui animates scrolling, so frames need a real time
		let frame = |e: &mut Editor, events: Vec<egui::Event>, re: Option<&Regex>| {
			clock.set(clock.get() + 0.05);
			let input = egui::RawInput {
				screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))),
				time: Some(clock.get()),
				events,
				..Default::default()
			};
			let t = Instant::now();
			let mut out = ctx.run_ui(input, |ui| {
				e.show(ui, id, &st, re, false);
			});
			out.textures_delta.clear();
			t.elapsed()
		};
		println!("first frame while scanning: {:?}, lines so far {}", frame(&mut e, vec![], None), e.buf.len_lines());
		let t = Instant::now();
		while e.buf.scanning() {
			std::thread::sleep(std::time::Duration::from_millis(20));
		}
		let n = e.buf.len_lines();
		println!("index done after {:?}: {n} lines, {} bytes", t.elapsed(), e.buf.len_bytes());

		let target = n / 2;
		let t = Instant::now();
		e.jump_to(e.buf.line_to_char(target));
		let re = Regex::new("some").unwrap();
		for _ in 0..40 {
			frame(&mut e, vec![], Some(&re));
		}
		println!("jump to line {target} + 40 frames: {:?}, one more frame: {:?}", t.elapsed(), frame(&mut e, vec![], Some(&re)));
		println!("caret is on line {}", e.buf.line_col(e.caret).0);

		// a click near the top of the window must land close to the line we scrolled to
		let click = |p: Pos2, pressed: bool| egui::Event::PointerButton {
			pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
		};
		frame(&mut e, vec![egui::Event::PointerMoved(pos2(300.0, 20.0))], None);
		frame(&mut e, vec![click(pos2(300.0, 20.0), true)], None);
		frame(&mut e, vec![click(pos2(300.0, 20.0), false)], None);
		let hit = e.buf.line_col(e.caret).0;
		println!("click at the top of the window landed on line {hit} (target {target})");
		assert!(hit.abs_diff(target) < 60, "click landed far from the scroll target");

		let pat = Regex::new(&format!("^{} ", n - 5)).unwrap();
		let t = Instant::now();
		let found = e.buf.find(&pat, 0, true);
		println!("search for a line near the end: {:?} -> {:?}", t.elapsed(), found.map(|(s, _, w)| (e.buf.line_col(s), w)));
		let t = Instant::now();
		let back = e.buf.find(&Regex::new("^3 ").unwrap(), e.buf.len_chars(), false);
		println!("backward search for line 3 from the end: {:?} -> {:?}", t.elapsed(), back.map(|(s, _, w)| (e.buf.line_col(s), w)));
		press(&mut e, Key::End, CMD);
		press(&mut e, Key::PageUp, Modifiers::NONE);
		println!("Ctrl+End, PageUp -> line {} of {n}", e.buf.line_col(e.caret).0 + 1);

		// editing: type in the middle, delete millions of lines, undo, save in place
		let at = e.buf.line_to_char(target);
		e.jump_to(at);
		let t = Instant::now();
		text(&mut e, "HELLO");
		press(&mut e, Key::Enter, Modifiers::NONE);
		println!("typed 5 chars + Enter: {:?}, lines now {}", t.elapsed(), e.buf.len_lines());
		assert_eq!(e.buf.len_lines(), n + 1);
		assert!(e.buf.line_text(target).starts_with("HELLO"));
		for _ in 0..3 {
			frame(&mut e, vec![], Some(&re));
		}
		let t = Instant::now();
		e.anchor = e.buf.line_to_char(1000);
		e.caret = e.buf.line_to_char(n - 1000);
		press(&mut e, Key::Delete, Modifiers::NONE);
		println!("deleted {} lines: {:?}, lines now {}", n - 2000, t.elapsed(), e.buf.len_lines());
		assert_eq!(e.buf.len_lines(), n + 1 - (n - 2000));
		frame(&mut e, vec![], Some(&re));
		press(&mut e, Key::Z, CMD);
		assert_eq!(e.buf.len_lines(), n + 1);
		press(&mut e, Key::Z, CMD);
		press(&mut e, Key::Z, CMD);
		assert_eq!(e.buf.len_lines(), n);
		println!("undo x3 -> back to {} lines, line {} = {:?}", e.buf.len_lines(), target, e.buf.line_text(target));
		e.jump_to(0);
		text(&mut e, "SAVED");
		let t = Instant::now();
		e.buf.save(std::path::Path::new(&path)).unwrap();
		println!("saved in place: {:?}", t.elapsed());
		while e.buf.scanning() {
			std::thread::sleep(std::time::Duration::from_millis(20));
		}
		println!("re-indexed: {} lines, line 0 = {:?}", e.buf.len_lines(), e.buf.line_text(0));
		assert!(e.buf.line_text(0).starts_with("SAVED"));

		// a search on another thread: the window keeps drawing, and Esc stops it quickly
		use std::sync::atomic::{AtomicBool, Ordering};
		let snap = e.buf.snapshot().unwrap();
		let never = Regex::new("^this appears nowhere$").unwrap();
		let t = Instant::now();
		let job = std::thread::spawn(move || {
			let stop = AtomicBool::new(false);
			snap.find_until(&never, 0, true, &stop)
		});
		let mut worst = std::time::Duration::ZERO;
		while !job.is_finished() {
			worst = worst.max(frame(&mut e, vec![], None));
			std::thread::sleep(std::time::Duration::from_millis(16));
		}
		println!("full search on a thread: {:?} -> {:?}; slowest frame meanwhile {:?}", t.elapsed(), job.join().unwrap(), worst);
		let snap = e.buf.snapshot().unwrap();
		let stop = std::sync::Arc::new(AtomicBool::new(false));
		let s2 = stop.clone();
		let never = Regex::new("^this appears nowhere$").unwrap();
		let job = std::thread::spawn(move || snap.find_until(&never, 0, true, &s2));
		std::thread::sleep(std::time::Duration::from_millis(200));
		let t = Instant::now();
		stop.store(true, Ordering::Relaxed);
		job.join().unwrap();
		println!("stopped 200 ms into a search after {:?}", t.elapsed());

		// a big multi-line paste: lookups inside it must stay fast (it has its own line index)
		let big = "pasted line zzz é\n".repeat(3_000_000);
		e.jump_to(0);
		let t = Instant::now();
		e.replace_range(0, 0, &big, EditKind::Other);
		println!("pasted {} MB, 3M lines: {:?}", big.len() >> 20, t.elapsed());
		e.jump_to(e.buf.line_to_char(1_500_000));
		for _ in 0..40 {
			frame(&mut e, vec![], Some(&re));
		}
		let t = Instant::now();
		let f = frame(&mut e, vec![], Some(&re));
		println!("frame inside the paste: {:?} (lookup {:?}), caret line {}", f, t.elapsed(), e.buf.line_col(e.caret).0);
		assert_eq!(e.buf.line_col(e.caret).0, 1_500_000);
		assert!(e.buf.line_text(1_500_000).starts_with("pasted"));
		assert_eq!(e.buf.len_lines(), n + 3_000_000);
	}

	// A buffer that was parked comes back scrolled to where it was (the scroll area is shared by every buffer).
	#[test]
	fn a_parked_buffer_keeps_its_scroll_position() {
		let ctx = egui::Context::default();
		let mut e = ed(&"line\n".repeat(5000));
		let st = EditorStyle {
			background: Color32::BLACK, font: Color32::WHITE, caret: Color32::WHITE, selection: Color32::GRAY,
			search: Color32::YELLOW, block_caret: true, line_numbers: true, font_px: 16.0, wrap: false, pairs: Vec::new(),
		};
		let mut t = 0.0;
		let mut frame = |e: &mut Editor, name: &str| {
			t += 0.016;
			let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), time: Some(t), ..Default::default() };
			let mut out = ctx.run_ui(input, |ui| { e.show(ui, Id::new("k"), &st, None, false); });
			out.textures_delta.clear();
		};
		frame(&mut e, "a");
		e.jump_to(3000 * 5);
		for _ in 0..90 { frame(&mut e, "a"); }
		let was = e.scroll.y;
		assert!(was > 1000.0, "the window did not scroll");
		// leave while the scroll animation of a far jump is still running, like switching right after :N
		e.jump_to(100 * 5);
		frame(&mut e, "a");
		let mut other = ed(&"short\n".repeat(5000));          // the other buffer, with its own id, scrolled somewhere
		frame(&mut other, "b");                                // shown once, then parked (the first frame also clears the reset after load)
		other.restore_scroll = true;
		other.scroll = Vec2::new(0.0, 4000.0);
		frame(&mut other, "b");
		let there = other.scroll.y;
		assert!((there - 4000.0).abs() < 1.0, "restored to {there}");
		for _ in 0..30 {
			frame(&mut other, "b");
			assert!((other.scroll.y - there).abs() < 1.0, "the window drifted from {there} to {}", other.scroll.y);   // no slow slide to the other buffer's position
		}
		// and back: the first buffer is where its own scrolling leaves it
		let mut tiny = ed("x");                              // a short buffer sets the shared area's limits to nothing
		for _ in 0..3 { frame(&mut tiny, "c"); }
		let parked = e.scroll.y;
		e.restore_scroll = true;
		for _ in 0..40 {
			frame(&mut e, "a");
			assert!((e.scroll.y - parked).abs() < 1.0, "the window drifted from {parked} to {}", e.scroll.y);
		}
	}

	// Runs real frames without a window: layout, painting, mouse and scrolling must not panic.
	#[test]
	fn headless_frames() {
		let ctx = egui::Context::default();
		let mut e = ed(&"line of text\twith a tab\n".repeat(5000));
		let st = EditorStyle {
			background: Color32::BLACK, font: Color32::WHITE, caret: Color32::WHITE, selection: Color32::GRAY,
			search: Color32::YELLOW, block_caret: true, line_numbers: true, font_px: 16.0, wrap: false, pairs: Vec::new(),
		};
		let re = regex::Regex::new("text").unwrap();
		let id = Id::new("ed");
		let run = |e: &mut Editor, events: Vec<egui::Event>, focus: bool| {
			let input = egui::RawInput {
				screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
				events,
				..Default::default()
			};
			let mut out = ctx.run_ui(input, |ui| {
				e.show(ui, id, &st, Some(&re), focus);
			});
			out.textures_delta.clear();   // egui panics if the texture deltas are dropped unhandled
		};
		run(&mut e, vec![], true);
		run(&mut e, vec![], false);
		assert!(e.page_rows > 10 && e.page_rows < 60, "page_rows = {}", e.page_rows);

		run(&mut e, vec![egui::Event::Text("x".into())], false);
		assert_eq!(e.buf.slice_string(0, 1), "x");

		press(&mut e, Key::PageDown, Modifiers::NONE);
		run(&mut e, vec![], false);
		let click = |p: Pos2, pressed: bool| egui::Event::PointerButton {
			pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
		};
		run(&mut e, vec![egui::Event::PointerMoved(pos2(100.0, 100.0))], false);
		run(&mut e, vec![click(pos2(100.0, 100.0), true)], false);
		run(&mut e, vec![click(pos2(100.0, 100.0), false)], false);
		run(&mut e, vec![], false);
		assert!(e.selection().is_none());
		let (line, _) = e.buf.line_col(e.caret);
		assert!(line < 20, "the click should land near the top, was line {line}");
	}

	// ---- wrapping

	fn style(wrap: bool) -> EditorStyle {
		EditorStyle {
			background: Color32::BLACK, font: Color32::WHITE, caret: Color32::WHITE, selection: Color32::GRAY,
			search: Color32::YELLOW, block_caret: true, line_numbers: true, font_px: 16.0, wrap, pairs: Vec::new(),
		}
	}

	fn frame(ctx: &egui::Context, e: &mut Editor, st: &EditorStyle, width: f32, events: Vec<egui::Event>, focus: bool) {
		let input = egui::RawInput {
			screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 600.0))),
			events,
			..Default::default()
		};
		let mut out = ctx.run_ui(input, |ui| {
			e.show(ui, Id::new("w"), st, None, focus);
		});
		out.textures_delta.clear();
	}

	fn breaks(t: &str, cols: usize) -> Vec<usize> {
		let mut v = vec![];
		wrap_rows(t, cols, |c| v.push(c));
		v
	}

	#[test]
	fn wrap_breaks_after_blanks_or_inside_a_long_word() {
		assert_eq!(breaks("", 10), vec![0]);
		assert_eq!(breaks("0123456789", 10), vec![0]);               // fits exactly
		assert_eq!(breaks("0123456789a", 10), vec![0, 10]);          // one word too wide: split inside it
		assert_eq!(breaks("abcdefghij", 4), vec![0, 4, 8]);
		assert_eq!(breaks("aaa bbb ccc", 6), vec![0, 4, 8]);         // "aaa " "bbb " "ccc"
		assert_eq!(breaks("aaa bbb ccc", 8), vec![0, 8]);
		assert_eq!(breaks("a\tb\tc", 5), vec![0, 2, 4]);             // a tab is 4 columns wide
		assert_eq!(breaks("\t\t", 3), vec![0, 1]);                    // a tab wider than the row still gets a row
	}

	// the row counts, kept in step by splicing, must equal counting everything again
	#[test]
	fn wrap_rows_follow_edits() {
		let fresh = |e: &Editor| -> Vec<u32> { (0..e.buf.len_lines()).map(|l| Editor::count_rows(&e.buf, l, e.wrap.cols)).collect() };
		let mut e = ed(&"some words that go on for a while and wrap around\n".repeat(30));
		e.wrap_on = true;
		e.wrap_cols = 20;
		e.rebuild_rows(20);
		assert!(e.wrap.rows[0] > 1);
		let mut seed = 1u64;
		let mut next = |n: usize| { seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); ((seed >> 33) as usize) % n };
		for step in 0..300 {
			let len = e.buf.len_chars();
			let a = next(len + 1);
			let b = (a + next(40)).min(len);
			let t = ["x", "\n", "a b c d e f g h i j k l m n o p q r s t u v w", "", "\t\t\t"][next(5)];
			e.replace_range(a, b, t, EditKind::Other);
			assert!(e.wrap.valid, "step {step}");
			assert_eq!(e.wrap.rows, fresh(&e), "step {step}");
			assert_eq!(e.wrap.prefix.len(), e.wrap.rows.len() + 1);
			assert_eq!(e.wrap.prefix.last().copied(), Some(e.wrap.rows.iter().map(|&r| r as usize).sum()));
			if step % 50 == 25 {
				press(&mut e, Key::Z, CMD);                  // undo is not tracked line by line: counted again
				assert!(!e.wrap.valid);
				e.rebuild_rows(20);
				assert_eq!(e.wrap.rows, fresh(&e));
			}
		}
	}

	#[test]
	fn wrap_on_screen() {
		let ctx = egui::Context::default();
		let line = "word ".repeat(200);       // 1000 chars: many rows
		let mut e = ed(&format!("{line}\nsecond line\n{line}"));
		let st = style(true);
		frame(&ctx, &mut e, &st, 800.0, vec![], true);
		frame(&ctx, &mut e, &st, 800.0, vec![], false);
		assert!(e.wrap_on && e.wrap_cols > 20 && e.wrap_cols < 200, "cols = {}", e.wrap_cols);
		let rows0 = e.wrap.rows[0] as usize;
		assert!(rows0 >= 5 && e.wrap.rows[1] == 1, "rows = {:?}", e.wrap.rows);
		assert_eq!(e.total_rows(), rows0 * 2 + 1);
		assert_eq!(e.row_to_line(rows0), (1, 0));
		assert_eq!(e.row_to_line(rows0 + 1), (2, 0));
		assert_eq!(e.line_to_row(2), rows0 + 1);

		// a click on the third drawn row lands on line 0, a few rows of columns in
		let click = |p: Pos2, pressed: bool| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
		let p = pos2(300.0, 50.0);
		frame(&ctx, &mut e, &st, 800.0, vec![egui::Event::PointerMoved(p)], false);
		frame(&ctx, &mut e, &st, 800.0, vec![click(p, true)], false);
		frame(&ctx, &mut e, &st, 800.0, vec![click(p, false)], false);
		let (l, c) = e.buf.line_col(e.caret);
		assert_eq!(l, 0);
		assert!(c >= e.wrap_cols && c < 3 * e.wrap_cols, "col {c}, cols {}", e.wrap_cols);

		// Down moves one drawn row, not one line
		press(&mut e, Key::ArrowDown, Modifiers::NONE);
		let (l2, c2) = e.buf.line_col(e.caret);
		assert_eq!(l2, 0);
		assert!(c2 > c && c2 - c <= e.wrap_cols + 1, "{c} -> {c2}");
		press(&mut e, Key::ArrowUp, Modifiers::NONE);
		press(&mut e, Key::ArrowUp, Modifiers::NONE);
		press(&mut e, Key::ArrowUp, Modifiers::NONE);
		assert_eq!(e.buf.line_col(e.caret).0, 0);        // already on the first row: stays in line 0 at the top
		for _ in 0..rows0 {
			press(&mut e, Key::ArrowDown, Modifiers::NONE);
		}
		assert_eq!(e.buf.line_col(e.caret).0, 1);        // from the first row: through the rest of line 0, onto line 1
		press(&mut e, Key::ArrowDown, Modifiers::NONE);
		assert_eq!(e.buf.line_col(e.caret).0, 2);

		// typing, a selection over several rows, a narrower window and wrapping switched off: no panics, rows stay right
		frame(&ctx, &mut e, &st, 800.0, vec![egui::Event::Text("x".into())], false);
		e.anchor = 10;
		e.caret = e.buf.line_to_char(2) + 50;
		frame(&ctx, &mut e, &st, 800.0, vec![], false);
		let wide = e.wrap_cols;
		frame(&ctx, &mut e, &st, 400.0, vec![], false);
		assert!(e.wrap_cols < wide);
		assert!(e.total_rows() > rows0 * 2 + 1);
		frame(&ctx, &mut e, &style(false), 800.0, vec![], false);
		assert!(!e.wrap_on);
		assert_eq!(e.total_rows(), e.buf.len_lines());
		frame(&ctx, &mut e, &st, 800.0, vec![], false);
		assert!(e.wrap_on);
	}

	#[test]
	fn large_files_never_wrap() {
		let p = std::env::temp_dir().join("jot_wrap_large.txt");
		std::fs::write(&p, "some words here and there\n".repeat(200)).unwrap();
		let ctx = egui::Context::default();
		let mut e = Editor::new();
		e.load(Buffer::open_mapped(&p).unwrap());
		frame(&ctx, &mut e, &style(true), 300.0, vec![], true);
		frame(&ctx, &mut e, &style(true), 300.0, vec![], false);
		assert!(!e.wrap_on, "a large file must not wrap");
		assert_eq!(e.total_rows(), e.buf.len_lines());
		e.load(Buffer::from_text(&"some words here and there\n".repeat(200)));
		frame(&ctx, &mut e, &style(true), 300.0, vec![], false);
		assert!(e.wrap_on && e.total_rows() > 200);
	}

	// Manual: JOT_MID=/path/to/a/50MB/file cargo test --release wrap_mid_file -- --ignored --nocapture
	#[test]
	#[ignore]
	fn wrap_mid_file() {
		use std::time::Instant;
		let path = std::env::var("JOT_MID").expect("set JOT_MID to a text file under 64 MB");
		let mut e = Editor::new();
		e.load(Buffer::open(std::path::Path::new(&path)).unwrap());
		assert!(!e.buf.large());
		let ctx = egui::Context::default();
		let st = style(true);
		let t = Instant::now();
		frame(&ctx, &mut e, &st, 800.0, vec![], true);
		println!("first frame with wrap (counts the rows of {} lines): {:?}, {} rows", e.buf.len_lines(), t.elapsed(), e.total_rows());
		let t = Instant::now();
		frame(&ctx, &mut e, &st, 800.0, vec![], false);
		println!("next frame: {:?}", t.elapsed());
		e.jump_to(e.buf.line_to_char(e.buf.len_lines() / 2));
		for _ in 0..20 {
			frame(&ctx, &mut e, &st, 800.0, vec![], false);
		}
		let t = Instant::now();
		frame(&ctx, &mut e, &st, 800.0, vec![egui::Event::Text("hello ".repeat(60))], false);
		println!("type 360 chars (a line that now wraps more): {:?}", t.elapsed());
		let t = Instant::now();
		frame(&ctx, &mut e, &st, 800.0, vec![egui::Event::Text("x".into())], false);
		println!("type one char: {:?}", t.elapsed());
		let t = Instant::now();
		press(&mut e, Key::Z, CMD);
		frame(&ctx, &mut e, &st, 800.0, vec![], false);
		println!("undo (counts everything again): {:?}", t.elapsed());
		let t = Instant::now();
		frame(&ctx, &mut e, &st, 700.0, vec![], false);
		println!("window width changed: {:?}", t.elapsed());
		for _ in 0..30 { press(&mut e, Key::ArrowDown, Modifiers::NONE); }
		press(&mut e, Key::PageDown, Modifiers::NONE);
		println!("caret line after 30 Down + PageDown: {}", e.buf.line_col(e.caret).0);
	}

	// how many search highlight rectangles one frame paints
	fn highlight_rects(ctx: &egui::Context, e: &mut Editor, st: &EditorStyle, re: &Regex) -> usize {
		let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), ..Default::default() };
		let mut out = ctx.run_ui(input, |ui| {
			e.show(ui, Id::new("w"), st, Some(re), false);
		});
		out.textures_delta.clear();
		let color = st.search.gamma_multiply(0.45);
		out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == color)).count()
	}

	#[test]
	fn match_across_a_wrap_break_is_painted_on_both_rows() {
		let ctx = egui::Context::default();
		let mut e = ed(&"word ".repeat(200));
		let re = Regex::new("(word ){30}").unwrap();          // 150 columns: wider than a row, so every match crosses a break
		frame(&ctx, &mut e, &style(false), 800.0, vec![], true);
		frame(&ctx, &mut e, &style(false), 800.0, vec![], false);
		assert_eq!(highlight_rects(&ctx, &mut e, &style(false), &re), 6);       // not wrapped: one rectangle per match
		let st = style(true);
		frame(&ctx, &mut e, &st, 800.0, vec![], false);
		frame(&ctx, &mut e, &st, 800.0, vec![], false);
		assert!(e.wrap_cols < 150);
		let n = highlight_rects(&ctx, &mut e, &st, &re);
		assert!(n >= 12, "{n} rectangles for 6 matches that each take at least 2 rows");
		// a match inside one row is still one rectangle each
		assert_eq!(highlight_rects(&ctx, &mut e, &st, &Regex::new("word").unwrap()), 200);
	}

	#[test]
	fn home_and_end_follow_the_drawn_row() {
		let ctx = egui::Context::default();
		let st = style(true);
		let mut e = ed(&"word ".repeat(200));
		frame(&ctx, &mut e, &st, 800.0, vec![], true);
		frame(&ctx, &mut e, &st, 800.0, vec![], false);
		let breaks = e.line_breaks(0);
		assert!(breaks.len() >= 3);
		let col = |e: &Editor| e.buf.line_col(e.caret).1;
		e.jump_to(breaks[1] + 7);                       // inside the second row
		press(&mut e, Key::Home, Modifiers::NONE);
		assert_eq!(col(&e), breaks[1]);
		press(&mut e, Key::End, Modifiers::NONE);
		assert_eq!(col(&e), breaks[2] - 1);
		press(&mut e, Key::End, Modifiers::NONE);        // again: the end of the whole line
		assert_eq!(e.caret, e.buf.line_end(0));
		e.jump_to(breaks[1] + 7);
		press(&mut e, Key::Home, Modifiers::NONE);
		press(&mut e, Key::Home, Modifiers::NONE);       // again: the start of the whole line
		assert_eq!(e.caret, 0);
		e.jump_to(breaks[2] + 1);
		press(&mut e, Key::End, Modifiers::NONE);
		assert!(col(&e) >= breaks[2]);                  // still in the third row, not thrown to the line's end
		e.jump_to(e.buf.len_chars());
		press(&mut e, Key::Home, Modifiers::NONE);
		assert_eq!(col(&e), *breaks.last().unwrap());   // the last row starts where it starts, not at column 0
		press(&mut e, Key::Home, Modifiers::NONE);
		assert_eq!(col(&e), 0);
		// no wrap: the whole line, as before
		let mut e = ed("abc def\nxyz");
		e.jump_to(5);
		press(&mut e, Key::Home, Modifiers::NONE);
		assert_eq!(e.caret, 0);
		press(&mut e, Key::End, Modifiers::NONE);
		assert_eq!(e.caret, 7);
	}

	fn bracketed(text: &str) -> Editor {
		let mut e = ed(text);
		e.match_pairs = vec![('(', ')'), ('[', ']'), ('{', '}')];
		e
	}

	#[test]
	fn brackets_find_their_partner() {
		let mut e = bracketed("if (a > (b + c)) { x[1] }");
		let at = |e: &mut Editor, i: usize| { e.jump_to(i); e.bracket_match() };
		assert_eq!(at(&mut e, 3), Some((3, 15)));       // the outer ( finds the outer )
		assert_eq!(at(&mut e, 8), Some((8, 14)));       // the inner pair
		assert_eq!(at(&mut e, 15), Some((15, 3)));      // from the closer back to the opener
		assert_eq!(at(&mut e, 16), Some((15, 3)));      // just after a bracket counts as on it
		assert_eq!(at(&mut e, 17), Some((17, 24)));     // other pair types inside do not disturb the count
		assert_eq!(at(&mut e, 22), Some((22, 20)));
		assert_eq!(at(&mut e, 0), None);                // not a bracket
		assert_eq!(bracketed("(()").bracket_match(), None);   // caret at 0: the outer ( has no partner
		e.jump_to(3);
		assert!(e.jump_to_partner());
		assert_eq!(e.caret, 15);
		press(&mut e, Key::M, CMD);                     // Ctrl+M goes back
		assert_eq!(e.caret, 3);
		e.match_pairs.clear();
		assert!(!e.jump_to_partner());
		// a partner further than the scan limit is not found
		let far = format!("({})", "x".repeat(MATCH_LIMIT + 10));
		assert_eq!(bracketed(&far).bracket_match(), None);
		let near = format!("({})", "x".repeat(MATCH_LIMIT - 10));
		assert!(bracketed(&near).bracket_match().is_some());
	}

	#[test]
	fn matching_brackets_are_painted() {
		let ctx = egui::Context::default();
		let color = Color32::from_rgb(4, 5, 6);
		let mut e = bracketed("a (b) c");
		e.jump_to(2);
		let count = |e: &mut Editor| {
			let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), ..Default::default() };
			let mut out = ctx.run_ui(input, |ui| { e.show(ui, Id::new("m"), &style(false), None, false); });
			out.textures_delta.clear();
			out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == color)).count()
		};
		assert_eq!(count(&mut e), 0);                   // off
		e.match_color = Some(color);
		assert_eq!(count(&mut e), 2);                   // the bracket and its partner
		e.jump_to(0);
		assert_eq!(count(&mut e), 0);                   // not on a bracket
	}

	#[test]
	fn cursorline_paints_the_caret_line_on_all_its_rows() {
		let ctx = egui::Context::default();
		let color = Color32::from_rgb(1, 2, 3);
		let count = |e: &mut Editor, st: &EditorStyle| {
			let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), ..Default::default() };
			let mut out = ctx.run_ui(input, |ui| { e.show(ui, Id::new("c"), st, None, false); });
			out.textures_delta.clear();
			out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == color)).count()
		};
		let mut e = ed("a\nb\nc");
		e.jump_to(2);                                   // line 2
		assert_eq!(count(&mut e, &style(false)), 0);    // off: nothing painted
		e.cursorline = Some(color);
		assert_eq!(count(&mut e, &style(false)), 1);
		let mut e = ed(&"word ".repeat(200));
		e.cursorline = Some(color);
		let st = style(true);
		frame(&ctx, &mut e, &st, 800.0, vec![], true);
		frame(&ctx, &mut e, &st, 800.0, vec![], false);
		assert!(count(&mut e, &st) >= 2);               // one rectangle per row of the wrapped line
	}

	// a match at the wrap point is painted wherever the break falls (78 columns, the phrase around the end of row 1)
	#[test]
	fn quick_brown_is_highlighted_wherever_it_wraps() {
		let ctx = egui::Context::default();
		let st = style(true);
		let re = regex::RegexBuilder::new("quick brown").case_insensitive(true).multi_line(true).build().unwrap();
		for n_a in 55..76 {
			let mut e = ed(&format!("{} quick brown fox", "a".repeat(n_a)));
			frame(&ctx, &mut e, &st, 800.0, vec![], true);
			frame(&ctx, &mut e, &st, 800.0, vec![], false);
			assert!(highlight_rects(&ctx, &mut e, &st, &re) >= 1, "nothing painted with {n_a} a's");
		}
	}

	// ---- auto-pairing

	fn paired(t: &str) -> Editor {
		let mut e = ed(t);
		e.pairs = vec![('(', ')'), ('[', ']'), ('{', '}'), ('"', '"'), ('\'', '\''), ('`', '`')];
		e
	}

	#[test]
	fn autopair_brackets_and_stepping_over() {
		let mut e = paired("");
		text(&mut e, "(");
		assert_eq!((doc(&e).as_str(), e.caret), ("()", 1));
		text(&mut e, "a");
		text(&mut e, ")");                                // the closer is already there: step over
		assert_eq!((doc(&e).as_str(), e.caret), ("(a)", 3));
		text(&mut e, "[");
		text(&mut e, "{");                                // before a closer: pairs
		assert_eq!((doc(&e).as_str(), e.caret), ("(a)[{}]", 5));
		text(&mut e, "}");
		text(&mut e, "]");
		assert_eq!((doc(&e).as_str(), e.caret), ("(a)[{}]", 7));
	}

	#[test]
	fn autopair_undo_and_backspace() {
		let mut e = paired("");
		text(&mut e, "(");
		press(&mut e, Key::Z, CMD);
		assert_eq!(doc(&e), "");                         // the pair is one undo step
		text(&mut e, "(");
		text(&mut e, "a");
		text(&mut e, "b");
		press(&mut e, Key::Backspace, Modifiers::NONE);   // not empty: only "b" goes
		assert_eq!(doc(&e), "(a)");
		press(&mut e, Key::Backspace, Modifiers::NONE);
		assert_eq!(doc(&e), "()");
		press(&mut e, Key::Backspace, Modifiers::NONE);   // empty pair: both go
		assert_eq!((doc(&e).as_str(), e.caret), ("", 0));
	}

	#[test]
	fn autopair_quotes_and_text_after_the_caret() {
		let mut e = paired("don");
		e.move_to(3, false);
		text(&mut e, "'");                                // don't: no pair after a letter
		assert_eq!(doc(&e), "don'");
		let mut e = paired("");
		text(&mut e, "'");
		text(&mut e, "x");
		text(&mut e, "'");
		assert_eq!((doc(&e).as_str(), e.caret), ("'x'", 3));
		let mut e = paired("abc");
		text(&mut e, "(");                                // in front of a word: no pair
		assert_eq!(doc(&e), "(abc");
		let mut e = paired("a b");
		e.move_to(1, false);
		text(&mut e, "(");                                // in front of a blank: pairs
		assert_eq!((doc(&e).as_str(), e.caret), ("a() b", 2));
		let mut e = paired("x)");
		e.move_to(1, false);
		text(&mut e, "(");                                // in front of a closer: pairs
		assert_eq!(doc(&e), "x())");
		let mut e = paired("a\nb");
		e.move_to(1, false);
		text(&mut e, "`");                                // backticks, at the end of a line: after a letter, so no pair
		assert_eq!(doc(&e), "a`\nb");
		e.move_to(0, false);
		text(&mut e, "[");                                // before a letter: no pair
		assert_eq!(doc(&e), "[a`\nb");
	}

	#[test]
	fn autopair_wraps_a_selection() {
		let mut e = paired("foo bar");
		e.anchor = 0;
		e.caret = 3;
		text(&mut e, "[");
		assert_eq!(doc(&e), "[foo] bar");
		assert_eq!(e.selected_text().as_deref(), Some("foo"));    // still selected, so it can be wrapped again
		text(&mut e, "(");
		assert_eq!(doc(&e), "[(foo)] bar");
		press(&mut e, Key::Z, CMD);
		assert_eq!(doc(&e), "[foo] bar");
		e.anchor = 1;
		e.caret = 4;
		text(&mut e, "x");                                // not an opener: replaces, as always
		assert_eq!(doc(&e), "[x] bar");
	}

	#[test]
	fn autopair_off_and_custom_pairs() {
		let mut e = ed("");
		text(&mut e, "(");
		assert_eq!(doc(&e), "(");                         // no pairs: nothing special
		let mut e = paired("");
		e.pairs = vec![('<', '>')];
		text(&mut e, "(");
		text(&mut e, "<");
		assert_eq!((doc(&e).as_str(), e.caret), ("(<>", 2));
	}

	#[test]
	fn autoindent_copies_the_blanks_before_the_caret() {
		let mut e = ed("\t  foo");
		e.caret = e.buf.len_chars();
		e.anchor = e.caret;
		press(&mut e, Key::Enter, Modifiers::NONE);
		assert_eq!(doc(&e), "\t  foo\n");               // off: nothing copied
		let mut e = ed("\t  foo");
		e.autoindent = true;
		e.caret = e.buf.len_chars();
		e.anchor = e.caret;
		press(&mut e, Key::Enter, Modifiers::NONE);
		assert_eq!((doc(&e).as_str(), e.caret), ("\t  foo\n\t  ", 10));
		let mut e = ed("    foo");
		e.autoindent = true;
		e.caret = 2;
		e.anchor = 2;                                   // inside the indent: only what is left of the caret
		press(&mut e, Key::Enter, Modifiers::NONE);
		assert_eq!(doc(&e), "  \n    foo");
		press(&mut e, Key::Z, CMD);
		assert_eq!(doc(&e), "    foo");                // one undo step
	}

	#[test]
	fn tab_and_shift_tab_move_whole_lines() {
		let mut e = ed("a\nb\n\nc");
		e.anchor = 0;
		e.caret = e.buf.len_chars();
		press(&mut e, Key::Tab, Modifiers::NONE);
		assert_eq!(doc(&e), "\ta\n\tb\n\n\tc");         // the blank line stays blank
		assert_eq!((e.anchor, e.caret), (0, e.buf.len_chars()));   // still selected
		press(&mut e, Key::Tab, Modifiers::SHIFT);
		assert_eq!(doc(&e), "a\nb\n\nc");
		press(&mut e, Key::Z, CMD);
		assert_eq!(doc(&e), "\ta\n\tb\n\n\tc");         // one step each
		let mut e = ed("a\nb\n");
		e.anchor = 0;
		e.caret = 2;                                   // ends at the start of "b": b is not touched
		press(&mut e, Key::Tab, Modifiers::NONE);
		assert_eq!(doc(&e), "\ta\nb\n");
		let mut e = ed("      x\ny");
		e.caret = 7;
		e.anchor = 7;
		press(&mut e, Key::Tab, Modifiers::SHIFT);     // no selection: just the caret's line, 4 spaces
		assert_eq!((doc(&e).as_str(), e.caret), ("  x\ny", 3));
		let mut e = ed("ab\ncd");
		e.anchor = 0;
		e.caret = 1;                                   // a selection inside one line is replaced, as before
		press(&mut e, Key::Tab, Modifiers::NONE);
		assert_eq!(doc(&e), "\tb\ncd");
	}

	#[test]
	fn relative_numbers_and_jumps() {
		let g = |l, r, rng| gutter_label(l, 4, r, rng);
		assert_eq!((g(4, None, None), g(2, None, None)), (Some(5), Some(3)));
		assert_eq!((g(4, Some(true), None), g(2, Some(true), None), g(9, Some(true), None)), (Some(5), Some(2), Some(5)));
		assert_eq!((g(4, Some(false), None), g(2, Some(false), None)), (Some(0), Some(2)));
		let r = Some(2);                              // :set rnu 2: two lines each way, the caret line always
		assert_eq!((g(2, Some(false), r), g(1, Some(false), r), g(6, Some(false), r), g(7, Some(false), r)), (Some(2), None, Some(2), None));
		let h = Some(true);                           // with `number` on, the far lines show their real numbers
		assert_eq!((g(2, h, r), g(1, h, r), g(6, h, r), g(7, h, r), g(4, h, r)), (Some(2), Some(2), Some(2), Some(8), Some(5)));
		assert_eq!(g(4, h, Some(0)), Some(5));
		let mut e = ed("a\nb\nc\nd\ne");
		e.goto_line(2);
		e.goto_relative(2);
		assert_eq!(e.line_col_1based().0, 4);
		e.goto_relative(-3);
		assert_eq!(e.line_col_1based().0, 1);
		e.goto_relative(-9);                          // clamps at the first line
		assert_eq!(e.line_col_1based().0, 1);
		e.goto_relative(99);                          // and at the last
		assert_eq!(e.line_col_1based().0, 5);
	}

	#[test]
	fn edit_lines_and_goto_line() {
		let mut e = ed("a a\nb a\nc");
		e.goto_line(2);
		assert_eq!(e.line_col_1based(), (2, 1));
		e.goto_line(99);
		assert_eq!(e.line_col_1based(), (3, 1));
		e.goto_line(0);
		assert_eq!(e.line_col_1based(), (1, 1));
		assert_eq!(e.edit_lines(false, |t| (t.replace('a', "x"), 2)), Some(2));
		assert_eq!(doc(&e), "x x\nb a\nc");
		assert_eq!(e.edit_lines(true, |t| (t.to_owned(), 0)), Some(0));   // nothing changed, nothing recorded
		press(&mut e, Key::Z, CMD);
		assert_eq!(doc(&e), "a a\nb a\nc");
	}

	#[test]
	fn autopair_in_a_large_file_counts_bytes() {
		let p = std::env::temp_dir().join("jot_pair_large.txt");
		std::fs::write(&p, "héllo wörld\n").unwrap();
		let mut e = paired("");
		e.load(Buffer::open_mapped(&p).unwrap());
		while e.buf.scanning() {}
		let at = e.buf.idx_at(0, 5);                      // after "héllo": 6 bytes in
		e.move_to(at, false);
		text(&mut e, "(");
		assert_eq!(e.buf.slice_string(0, 99), "héllo() wörld\n");
		assert_eq!(e.caret, at + 1);
		text(&mut e, "ö");
		assert_eq!(e.caret, at + 3);
		text(&mut e, ")");
		assert_eq!(e.caret, at + 4);
		assert_eq!(e.buf.slice_string(0, 99), "héllo(ö) wörld\n");
	}

	const CTRL_ALT: Modifiers = Modifiers { ctrl: true, alt: true, command: true, ..Modifiers::NONE };

	#[test]
	fn ctrl_d_adds_the_next_occurrence_and_edits_all_of_them() {
		let mut e = ed("foo bar foo baz foo");
		press(&mut e, Key::D, CMD);                      // selects the word
		assert_eq!(e.selection(), Some((0, 3)));
		press(&mut e, Key::D, CMD);
		press(&mut e, Key::D, CMD);
		assert_eq!(e.extra.len(), 2);
		press(&mut e, Key::D, CMD);                      // nothing left: no new cursor
		assert_eq!(e.extra.len(), 2);
		text(&mut e, "X");
		assert_eq!(doc(&e), "X bar X baz X");
		text(&mut e, "Y");
		assert_eq!(doc(&e), "XY bar XY baz XY");
		press(&mut e, Key::Backspace, Modifiers::NONE);
		assert_eq!(doc(&e), "X bar X baz X");
		press(&mut e, Key::Z, CMD);                      // one step per keystroke, and Ctrl+Z goes back to one cursor
		assert_eq!(doc(&e), "XY bar XY baz XY");
		assert!(e.extra.is_empty());
		press(&mut e, Key::Z, CMD);
		press(&mut e, Key::Z, CMD);
		assert_eq!(doc(&e), "foo bar foo baz foo");
		press(&mut e, Key::Y, CMD);
		assert_eq!(doc(&e), "X bar X baz X");
	}

	#[test]
	fn ctrl_alt_arrows_add_cursors_in_the_same_column() {
		let mut e = ed("abc\nde\nfghi\n");
		e.move_to(2, false);
		press(&mut e, Key::ArrowDown, CTRL_ALT);          // "de" is shorter: the cursor is at its end
		press(&mut e, Key::ArrowDown, CTRL_ALT);
		assert_eq!(e.extra.len(), 2);
		text(&mut e, "-");
		assert_eq!(doc(&e), "ab-c\nde-\nfg-hi\n");
		press(&mut e, Key::ArrowLeft, Modifiers::NONE);   // every cursor moves
		text(&mut e, "+");
		assert_eq!(doc(&e), "ab+-c\nde+-\nfg+-hi\n");
		press(&mut e, Key::Enter, Modifiers::NONE);
		assert_eq!(doc(&e), "ab+\n-c\nde+\n-\nfg+\n-hi\n");
		press(&mut e, Key::Z, CMD);
		assert_eq!(doc(&e), "ab+-c\nde+-\nfg+-hi\n");
	}

	#[test]
	fn cursors_that_meet_become_one_and_copy_paste_goes_line_by_line() {
		let mut e = ed("ab\ncd\nef");
		e.move_to(0, false);
		press(&mut e, Key::ArrowDown, CTRL_ALT);
		press(&mut e, Key::ArrowDown, CTRL_ALT);
		press(&mut e, Key::Delete, Modifiers::NONE);      // each cursor removes the char after it
		assert_eq!(doc(&e), "b\nd\nf");
		press(&mut e, Key::ArrowRight, Modifiers::NONE);
		press(&mut e, Key::ArrowRight, Modifiers::NONE);  // the cursors cannot pass the end of their lines... they run into the next one
		assert!(e.extra.len() <= 2);
		// copy: one line per selection, in text order
		let mut e = ed("one two three");
		press(&mut e, Key::D, CMD);
		e.move_to(4, false);
		e.anchor = 4;
		e.caret = 7;
		e.extra = vec![(3, 0), (13, 8)];
		let mut copied = None;
		e.handle_event(&egui::Event::Copy, &mut copied);
		assert_eq!(copied.as_deref(), Some("one\ntwo\nthree"));
		e.handle_event(&egui::Event::Paste("A\nB\nC".into()), &mut None);
		assert_eq!(doc(&e), "A B C");
		e.handle_event(&egui::Event::Paste("only".into()), &mut None);
		assert_eq!(doc(&e), "Aonly Bonly Conly");      // not as many lines as cursors: the whole text at each
	}

	#[test]
	fn alt_click_adds_and_removes_cursors_and_they_are_drawn() {
		let mut e = ed("abc\ndef");
		e.add_cursor(5);
		assert_eq!((e.caret, e.extra.clone()), (5, vec![(0, 0)]));
		e.add_cursor(0);                                  // on a cursor: it goes away
		assert!(e.extra.is_empty());
		e.add_cursor(2);
		e.extra.push((1, 0));
		let ctx = egui::Context::default();
		let st = style(false);
		frame(&ctx, &mut e, &st, 400.0, vec![], true);    // draws without panicking, and keeps the cursors
		assert_eq!(e.extra.len(), 2);
	}

	#[test]
	fn a_large_file_has_one_cursor() {
		let p = std::env::temp_dir().join("jot_cursors_large.txt");
		std::fs::write(&p, "abc abc\nabc\n").unwrap();
		let mut e = ed("");
		e.load(Buffer::open_mapped(&p).unwrap());
		while e.buf.scanning() {}
		press(&mut e, Key::D, CMD);
		press(&mut e, Key::D, CMD);
		press(&mut e, Key::ArrowDown, CTRL_ALT);
		e.add_cursor(4);
		assert!(e.extra.is_empty());
	}

	// the colors a frame paints: every color a text shape's galley uses
	fn painted_colors(ctx: &egui::Context, e: &mut Editor, st: &EditorStyle) -> Vec<Color32> {
		let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), ..Default::default() };
		let mut out = ctx.run_ui(input, |ui| { e.show(ui, Id::new("s"), st, None, false); });
		out.textures_delta.clear();
		let mut v: Vec<Color32> = out.shapes.iter().filter_map(|s| match &s.shape { egui::Shape::Text(t) => Some(t), _ => None })
			.flat_map(|t| t.galley.job.sections.iter().map(|s| s.format.color)).collect();
		v.sort_by_key(|c| c.to_array());
		v.dedup();
		v
	}

	#[test]
	fn syntax_colors_are_painted_followed_through_edits_and_switched_off() {
		let ctx = egui::Context::default();
		let st = style(false);
		let pal = syntax::default_palette();
		let kw = pal[0];                                                     // "keyword"
		let lang: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
		let g = Arc::new(Grammar::new("rust", lang, tree_sitter_rust::HIGHLIGHTS_QUERY, None).unwrap());
		let mut e = ed("fn main() {}\n\tlet x = 1;\n");
		for _ in 0..2 { painted_colors(&ctx, &mut e, &st); }
		assert!(!painted_colors(&ctx, &mut e, &st).contains(&kw));            // off: the plain colour only
		e.set_grammar(Some(g.clone()));
		assert!(!painted_colors(&ctx, &mut e, &st).contains(&kw));            // a grammar but no palette: still off
		e.syntax_palette = Some(pal);
		painted_colors(&ctx, &mut e, &st);
		assert!(painted_colors(&ctx, &mut e, &st).contains(&kw));             // on
		e.jump_to(0);
		text(&mut e, "pub ");                                                 // typed: followed in the tree
		assert_eq!(doc(&e), "pub fn main() {}\n\tlet x = 1;\n");
		painted_colors(&ctx, &mut e, &st);
		assert!(painted_colors(&ctx, &mut e, &st).contains(&kw));
		press(&mut e, Key::Z, CMD);                                           // undone: parsed again
		assert_eq!(doc(&e), "fn main() {}\n\tlet x = 1;\n");
		painted_colors(&ctx, &mut e, &st);
		assert!(painted_colors(&ctx, &mut e, &st).contains(&kw));
		e.set_grammar(Some(g));                                               // the same grammar again: nothing is rebuilt
		e.set_grammar(None);                                                  // off: the tree is gone
		assert!(!painted_colors(&ctx, &mut e, &st).contains(&kw));
		assert!(e.syntax.is_none());
		// a large file is never colored
		let p = std::env::temp_dir().join("jot_syntax_large.rs");
		std::fs::write(&p, "fn main() {}\n".repeat(50)).unwrap();
		let lang: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
		let mut big = Editor::new();
		big.load(Buffer::open_mapped(&p).unwrap());
		big.set_grammar(Some(Arc::new(Grammar::new("rust", lang, tree_sitter_rust::HIGHLIGHTS_QUERY, None).unwrap())));
		big.syntax_palette = Some(pal);
		for _ in 0..3 { assert!(!painted_colors(&ctx, &mut big, &st).contains(&kw)); }
	}

	// a text too big to parse on the spot: colors arrive from the worker, and typing meanwhile is not held up
	#[test]
	fn a_big_text_is_colored_from_a_thread() {
		let ctx = egui::Context::default();
		let st = style(false);
		let pal = syntax::default_palette();
		let kw = pal[0];
		let lang: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
		let g = Arc::new(Grammar::new("rust", lang, tree_sitter_rust::HIGHLIGHTS_QUERY, None).unwrap());
		let mut e = ed(&"fn main() { let x = 1; }\n".repeat(8000));        // 200 KB
		e.set_grammar(Some(g));
		e.syntax_palette = Some(pal);
		let mut frames = 0;
		while !painted_colors(&ctx, &mut e, &st).contains(&kw) {
			frames += 1;
			assert!(frames < 5000, "never colored");
			std::thread::sleep(std::time::Duration::from_millis(1));
		}
		e.jump_to(0);
		text(&mut e, "pub ");                                                // typed while colored: the frame still paints
		painted_colors(&ctx, &mut e, &st);
		assert!(painted_colors(&ctx, &mut e, &st).contains(&kw));
		while e.syntax.as_ref().unwrap().busy() { painted_colors(&ctx, &mut e, &st); std::thread::sleep(std::time::Duration::from_millis(1)); }
		assert!(painted_colors(&ctx, &mut e, &st).contains(&kw));
	}

	#[test]
	fn edits_from_a_server_are_one_undo_step_and_keep_the_caret() {
		let mut e = ed("let  a = 1;\nlet b  = 2;\n");
		e.caret = e.buf.idx_at(1, 9);        // after "let b  = 2"
		e.anchor = e.caret;
		let at = |l, c| e.buf.idx_at(l, c);
		let edits = vec![(at(1, 5), at(1, 7), " ".to_owned()), (at(0, 3), at(0, 5), " ".to_owned()), (at(0, 4), at(0, 5), "x".to_owned()), (at(0, 0), at(0, 0), String::new())];
		assert!(e.apply_edits(edits));          // the overlapping and the empty ones are skipped
		assert_eq!(doc(&e), "let a = 1;\nlet b = 2;\n");
		assert_eq!(e.buf.line_col(e.caret), (1, 8));   // still before the "2"
		e.buf.undo();
		assert_eq!(doc(&e), "let  a = 1;\nlet b  = 2;\n");
		assert!(!e.apply_edits(vec![(0, 0, String::new())]));
		e.readonly = true;
		assert!(!e.apply_edits(vec![(0, 1, "x".to_owned())]));
	}

	#[test]
	fn diagnostics_are_found_by_caret_and_walked_in_order() {
		let mut e = ed("a\nbb\nccc\n");
		let d = |line, from, to, severity| Diag { line, from, to, severity, message: format!("m{line}") };
		e.diagnostics = vec![d(0, 0, 1, 2), d(1, 0, 1, 3), d(1, 1, 2, 1), d(2, 0, 0, 4)];
		assert_eq!(e.diag_counts(), (1, 1));
		e.jump_to(e.buf.idx_at(1, 1));
		assert_eq!(e.diag_here().unwrap().severity, 1);
		e.jump_to(e.buf.idx_at(1, 0));
		assert_eq!(e.diag_here().unwrap().severity, 3);
		assert_eq!(e.goto_diagnostic(true).unwrap(), "2:2 m1");
		assert_eq!(e.goto_diagnostic(true).unwrap(), "3:1 m2");
		assert_eq!(e.goto_diagnostic(true).unwrap(), "1:1 m0");     // wraps
		assert_eq!(e.goto_diagnostic(false).unwrap(), "3:1 m2");
		e.diagnostics.clear();
		assert!(e.goto_diagnostic(true).is_none() && e.diag_here().is_none());
	}

	#[test]
	fn the_completion_list_filters_walks_and_inserts() {
		let item = |l: &str| CompItem { label: format!("{l}()"), insert: l.to_owned(), filter: l.to_owned(), kind: 'f', snippet: false };
		let mut e = ed("let x = fo");
		e.jump_to(e.buf.len_chars());
		assert_eq!(e.word_start(), 8);
		assert!(e.open_completion(vec![item("foo"), item("food"), item("bar"), item("Fox")], 8));
		let shown = |e: &Editor| e.comp.as_ref().map(|c| c.shown.iter().map(|&i| c.items[i].insert.clone()).collect::<Vec<_>>());
		assert_eq!(shown(&e), Some(vec!["foo".to_owned(), "food".to_owned(), "Fox".to_owned()]));   // case does not matter
		press(&mut e, Key::ArrowDown, Modifiers::NONE);
		press(&mut e, Key::ArrowDown, Modifiers::NONE);
		press(&mut e, Key::ArrowDown, Modifiers::NONE);         // wraps
		assert_eq!(e.comp.as_ref().unwrap().sel, 0);
		press(&mut e, Key::ArrowUp, Modifiers::NONE);
		assert_eq!(e.comp.as_ref().unwrap().sel, 2);
		text(&mut e, "o");                                       // typing narrows it: "foo" is exact, so only "food" is left
		assert_eq!(shown(&e), Some(vec!["food".to_owned()]));
		press(&mut e, Key::Backspace, Modifiers::NONE);
		assert_eq!(shown(&e).unwrap().len(), 3);
		press(&mut e, Key::Tab, Modifiers::NONE);                // accepts the first: replaces "fo", not the rest of the line
		assert_eq!(doc(&e), "let x = foo");
		assert!(e.comp.is_none());
		e.buf.undo();                                            // one undo step for the insertion
		assert_eq!(doc(&e), "let x = fo");

		// anything that is not part of a word closes it; Enter inserts when it is open and breaks the line when not
		e.jump_to(e.buf.len_chars());
		assert!(e.open_completion(vec![item("foo")], 8));
		text(&mut e, ".");
		assert!(e.comp.is_none());
		assert_eq!(doc(&e), "let x = fo.");
		assert!(!e.open_completion(vec![item("foo")], 8), "the caret is not in that word any more");
		press(&mut e, Key::Enter, Modifiers::NONE);
		assert_eq!(doc(&e), "let x = fo.\n");
		assert!(e.open_completion(vec![item("bar")], e.word_start()), "an empty word matches everything");
		assert!(e.close_completion() && e.comp.is_none());
	}

	#[test]
	fn the_editor_asks_for_a_list_after_two_letters_a_dot_or_two_colons() {
		let mut e = ed("");
		text(&mut e, "a");
		assert_eq!(e.comp_request.take(), None);
		text(&mut e, "b");
		assert_eq!(e.comp_request.take(), Some(false));
		text(&mut e, "c");
		assert_eq!(e.comp_request.take(), None);                 // only on the second letter of a word
		text(&mut e, ".");
		assert_eq!(e.comp_request.take(), Some(false));
		text(&mut e, ":");
		assert_eq!(e.comp_request.take(), None);
		text(&mut e, ":");
		assert_eq!(e.comp_request.take(), Some(false));
		press(&mut e, Key::Space, CMD);
		assert_eq!(e.comp_request.take(), Some(true));
		e.readonly = true;
		text(&mut e, "q");
		text(&mut e, "r");
		assert_eq!(e.comp_request.take(), None);
	}

	#[test]
	fn the_completion_list_is_painted_and_goes_when_the_editor_loses_the_keyboard() {
		let ctx = egui::Context::default();
		let (bg, sel) = (Color32::from_rgb(9, 8, 7), Color32::from_rgb(7, 8, 9));
		let mut e = ed("let x = fo");
		e.popup_colors = [bg, sel, Color32::WHITE];
		e.jump_to(10);
		let frame = |e: &mut Editor, focus: bool| {
			let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), ..Default::default() };
			let mut out = ctx.run_ui(input, |ui| { e.show(ui, Id::new("p"), &style(false), None, focus); });
			out.textures_delta.clear();
			let n = |c: Color32| out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == c)).count();
			(n(bg), n(sel))
		};
		frame(&mut e, true);
		frame(&mut e, false);
		let items = (0..30).map(|i| CompItem { label: format!("fo{i}"), insert: format!("fo{i}"), filter: format!("fo{i}"), kind: 'f', snippet: false }).collect();
		assert!(e.open_completion(items, 8));
		assert_eq!(frame(&mut e, false), (1, 1));       // the list and its selected row
		for _ in 0..12 {
			press(&mut e, Key::ArrowDown, Modifiers::NONE);
		}
		assert_eq!(frame(&mut e, false), (1, 1));       // the window of ten rows follows the selection
		e.extra.push((0, 0));                            // a second cursor: no list
		assert_eq!(frame(&mut e, false), (0, 0));
		assert!(e.comp.is_none());
	}

	#[test]
	fn enter_on_the_completion_list_inserts_and_adds_no_line() {
		let ctx = egui::Context::default();
		let mut e = ed("let x = fo");
		e.jump_to(10);
		let frame = |e: &mut Editor, focus: bool, events: Vec<egui::Event>| {
			let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), events, ..Default::default() };
			let mut out = ctx.run_ui(input, |ui| { e.show(ui, Id::new("q"), &style(false), None, focus); });
			out.textures_delta.clear();
		};
		frame(&mut e, true, vec![]);
		frame(&mut e, false, vec![]);
		let item = |l: &str| CompItem { label: l.to_owned(), insert: l.to_owned(), filter: l.to_owned(), kind: 'f', snippet: false };
		assert!(e.open_completion(vec![item("foo"), item("food")], 8));
		let key = |k: Key| egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
		let release = |k: Key| egui::Event::Key { key: k, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE };
		// what a keyboard sends for Enter: the key, a text event for the line break on some systems, the release
		frame(&mut e, false, vec![key(Key::ArrowDown), key(Key::Enter), egui::Event::Text("\r".into()), egui::Event::Text("\n".into()), release(Key::Enter)]);
		assert_eq!(doc(&e), "let x = food");
		assert!(e.comp.is_none());
	}

	#[test]
	fn snippets_are_read_the_way_servers_write_them() {
		assert_eq!(parse_snippet("foo(${1:a}, ${2:b})$0"), ("foo(a, b)".to_owned(), vec![(4, 5), (7, 8)], Some(9)));
		assert_eq!(parse_snippet("${2:b} ${1:a}"), ("b a".to_owned(), vec![(2, 3), (0, 1)], None));   // visited in number order
		assert_eq!(parse_snippet("f($1)"), ("f()".to_owned(), vec![(2, 2)], None));
		assert_eq!(parse_snippet("x${1|up,down|}y"), ("xupy".to_owned(), vec![(1, 3)], None));
		assert_eq!(parse_snippet("\\$1 $TM_FILENAME ${NAME:dflt} {a}"), ("$1   {a}".to_owned(), vec![], None));
		assert_eq!(parse_snippet("v${1:a{b}c}$0"), ("va{b}c".to_owned(), vec![(1, 6)], Some(6)));
		assert_eq!(parse_snippet("é${1:日本}$0"), ("é日本".to_owned(), vec![(1, 3)], Some(3)));         // chars, not bytes
		assert_eq!(parse_snippet("plain"), ("plain".to_owned(), vec![], None));
	}

	#[test]
	fn tab_walks_through_the_parameters_of_an_inserted_function() {
		let item = |insert: &str| CompItem { label: "func(…)".to_owned(), insert: insert.to_owned(), filter: "func".to_owned(), kind: 'f', snippet: true };
		let mut e = ed("let x = fu");
		e.jump_to(10);
		assert!(e.open_completion(vec![item("func(${1:alpha}, ${2:b})$0")], 8));
		press(&mut e, Key::Enter, Modifiers::NONE);              // inserts: no line break
		assert_eq!(doc(&e), "let x = func(alpha, b)");
		assert_eq!(e.selected_text().as_deref(), Some("alpha")); // the first parameter is selected
		text(&mut e, "hi");                                      // typing replaces it
		assert_eq!(doc(&e), "let x = func(hi, b)");
		press(&mut e, Key::Tab, Modifiers::NONE);                // the second, which moved
		assert_eq!(e.selected_text().as_deref(), Some("b"));
		press(&mut e, Key::Tab, Modifiers::SHIFT);               // and back
		assert_eq!(e.selected_text().as_deref(), Some("hi"));
		text(&mut e, "hello");                                   // grows: the next one moves again
		press(&mut e, Key::Tab, Modifiers::NONE);
		text(&mut e, "zed");
		assert_eq!(doc(&e), "let x = func(hello, zed)");
		press(&mut e, Key::Tab, Modifiers::NONE);                // after the last: out of the parentheses, session over
		assert_eq!(e.caret, doc(&e).chars().count());
		assert!(e.snippet.is_none());
		press(&mut e, Key::Tab, Modifiers::NONE);                // an ordinary Tab again
		assert_eq!(doc(&e), "let x = func(hello, zed)\t");

		// no $0: the end of the text; Esc gives the placeholders up; an edit elsewhere does too; so does undo
		let mut e = ed("fu");
		e.jump_to(2);
		assert!(e.open_completion(vec![item("func(${1:a})")], 0));
		press(&mut e, Key::Tab, Modifiers::NONE);                // Tab accepts while the list is open
		assert!(e.end_snippet() && !e.end_snippet());
		let mut e = ed("fu");
		e.jump_to(2);
		assert!(e.open_completion(vec![item("func(${1:a}, ${2:b})")], 0));
		press(&mut e, Key::Enter, Modifiers::NONE);
		e.jump_to(0);
		text(&mut e, "x");                                      // outside the placeholder
		assert!(e.snippet.is_none());
		let mut e = ed("fu");
		e.jump_to(2);
		assert!(e.open_completion(vec![item("func(${1:a}, ${2:b})")], 0));
		press(&mut e, Key::Enter, Modifiers::NONE);
		press(&mut e, Key::Z, CMD);
		assert!(e.snippet.is_none());
	}

	#[test]
	fn the_message_of_a_problem_is_wrapped_and_shown_when_the_caret_rests() {
		let mut out = Vec::new();
		wrap_words("one two  three", 7, &mut out);
		wrap_words("abcdefghij", 4, &mut out);
		assert_eq!(out, ["one two", "three", "abcd", "efgh", "ij"]);
		let ctx = egui::Context::default();
		let (bg, bar) = (Color32::from_rgb(9, 8, 7), Color32::from_rgb(200, 1, 2));
		let mut e = ed("let x = 1;\nlet y = 2;\n");
		e.popup_colors = [bg, Color32::GRAY, Color32::WHITE];
		e.diag_colors = Some([bar, Color32::RED, Color32::BLUE, Color32::GREEN]);
		e.diag_float = true;
		e.diagnostics = vec![Diag { line: 0, from: 4, to: 5, severity: 1, message: "unused variable: `x`\nhelp: prefix it with an underscore".to_owned() }];
		let frame = |e: &mut Editor, t: f64, focus: bool| {
			let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), time: Some(t), ..Default::default() };
			let mut out = ctx.run_ui(input, |ui| { e.show(ui, Id::new("d"), &style(false), None, focus); });
			out.textures_delta.clear();
			out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == bg)).count()
		};
		e.jump_to(5);                                    // at the end of the range: still on it
		assert_eq!(frame(&mut e, 1.0, true), 0);
		assert_eq!(frame(&mut e, 1.1, false), 0);        // it has not rested yet
		assert_eq!(frame(&mut e, 2.0, false), 1);        // now it has: the box (the underline of the range does not use its color)
		e.jump_to(15);                                   // another line: no problem here
		frame(&mut e, 2.1, false);
		assert_eq!(frame(&mut e, 3.0, false), 0);
		e.jump_to(5);
		frame(&mut e, 3.1, false);
		e.diag_float = false;
		assert_eq!(frame(&mut e, 5.0, false), 0);        // switched off
	}

	#[test]
	fn the_message_of_a_problem_is_also_shown_when_the_mouse_rests_on_it() {
		let ctx = egui::Context::default();
		let (bg, bar) = (Color32::from_rgb(9, 8, 7), Color32::from_rgb(200, 1, 2));
		let mut e = ed("let x = 1;\nlet y = 2;\n");
		e.popup_colors = [bg, Color32::GRAY, Color32::WHITE];
		e.diag_colors = Some([bar, Color32::RED, Color32::BLUE, Color32::GREEN]);
		e.diag_float = true;
		e.diagnostics = vec![Diag { line: 0, from: 4, to: 5, severity: 1, message: "unused".to_owned() }];
		e.jump_to(15);                                   // the caret is elsewhere
		let mut clock = 0.0;
		let mut frame = |x: f32, t: f64| {
			let t = { clock += t; clock };
			let mut input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), time: Some(t), ..Default::default() };
			input.events.push(egui::Event::PointerMoved(pos2(x, 12.0)));
			let mut out = ctx.run_ui(input, |ui| { e.show(ui, Id::new("d"), &style(false), None, false); });
			out.textures_delta.clear();
			out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == bg)).count()
		};
		// the pointer walks along the first row; the box must show for some place on "x" once it has rested, and nowhere else
		let shown: Vec<f32> = (0..40).map(|k| 5.0 + k as f32 * 4.0).filter(|&x| { frame(x, 1.0); frame(x, 2.0) == 1 }).collect();
		assert!(!shown.is_empty() && shown.len() <= 3, "{shown:?}");
		assert_eq!(frame(300.0, 3.0) + frame(300.0, 4.0), 0);
	}
}