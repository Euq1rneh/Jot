// The text editing area. The text lives in a `Buffer` (a rope), and each frame only the lines that are on
// screen are laid out and painted.
//
// Long lines either scroll horizontally, or (when wrapping is on) are broken into several drawn rows.
// Wrapping is done here, not by gpui: every char is measured once per font and size (see Widths), and a
// line's rows follow from adding those widths up. That makes the height of every line known without
// laying any of them out. A large (memory-mapped) file never wraps.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use gpui::{BorderStyle, Bounds, Font, FontId, LineLayout, Modifiers, PaintQuad, Pixels, Point, Rgba, ShapedLine, ShapedRun, TextRun, SharedString, UnderlineStyle, Window, WindowTextSystem, fill, outline, point, px, size};
use regex::Regex;

use crate::buffer::{Buffer, EditKind};
use crate::links;
use crate::rgb;
use crate::blocks::Blocks;
use crate::lsp::{CompEdit, CompItem};
use crate::syntax::{self, Grammar, Palette, Syntax};
use crate::wake::Wake;

const MATCH_LIMIT: usize = 50_000;   // how many chars to scan for a bracket's partner
const CLOSER_LINES: usize = 10_000;           // lines looked at above a closing word for the start of its block
const TOP_PAD: f32 = 5.0;             // space above the first line and below the last
const LONG_LINE: usize = 4000;        // longer lines are only laid out around the visible part
const LONG_MARGIN: usize = 200;       // extra columns laid out on each side of the visible part
const MARK: usize = 1024;             // in a long line the x of every so many chars is remembered
const MAX_MARKS: usize = 4096;        // ... for this many times (4 million chars), what is behind that is estimated
const MAX_HIGHLIGHTS: usize = 2000;   // most search matches painted per frame
const WRAP_MATCH_MAX: usize = 100_000;   // longer wrapped lines are searched row by row for the highlight (a match across a break is not painted)
const WRAP_RIGHT_PAD: f32 = 15.0;     // room kept free at the right of wrapped text (scroll bar, a glyph that is wider than it should be)

const BAR: f32 = 10.0;                 // width of a scroll bar
const BAR_MIN: f32 = 24.0;             // the shortest its thumb gets
const DRAG_START: f32 = 4.0;           // pixels the pointer moves before a click becomes a selection
const DRAG_SCROLL: Duration = Duration::from_millis(30);   // one step of scrolling while a selection is dragged outside the window

// The options with Neovim's names. Columns count every char as one, a tab goes to the next tab stop.
#[derive(Clone, Copy, PartialEq)]
pub struct Indent {
	pub tabstop: usize,            // tab stops are this many blanks apart
	pub shiftwidth: usize,         // one level of indentation; 0: tabstop
	pub softtabstop: isize,        // what Tab and Backspace count as behind text; 0: off, negative: shiftwidth
	pub expandtab: bool,           // indent with spaces, never with tabs
}

impl Default for Indent {
	fn default() -> Self {
		Self { tabstop: 4, shiftwidth: 0, softtabstop: 0, expandtab: false }
	}
}

impl Indent {
	pub fn level(&self) -> usize {
		if self.shiftwidth == 0 { self.tabstop } else { self.shiftwidth }
	}

	// what Tab and Backspace count as: a level in front of the text (Neovim's smarttab), softtabstop behind it. None: it is off
	fn soft(&self, in_indent: bool) -> Option<usize> {
		match self.softtabstop {
			_ if in_indent => Some(self.level()),
			0 => None,
			n => Some(usize::try_from(n).unwrap_or(self.level())),
		}
	}

	pub fn width(&self, text: &str) -> usize {
		text.chars().fold(0, |w, c| if c == '\t' { (w / self.tabstop + 1) * self.tabstop } else { w + 1 })
	}

	// the blanks from one column to another
	fn blanks(&self, mut from: usize, to: usize) -> String {
		let mut s = String::new();
		while !self.expandtab && (from / self.tabstop + 1) * self.tabstop <= to {
			from = (from / self.tabstop + 1) * self.tabstop;
			s.push('\t');
		}
		s + &" ".repeat(to.saturating_sub(from))
	}
}

pub fn is_blank(c: char) -> bool {
	c == ' ' || c == '\t'
}

pub struct EditorStyle {
	pub family: SharedString,      // the font
	pub ligatures: bool,           // draw "->" as one sign, when the font has it

	pub background: Rgba,
	pub font: Rgba,
	pub caret: Rgba,
	pub selection: Rgba,
	pub search: Rgba,
	pub block_caret: bool,
	pub line_numbers: bool,
	pub font_px: f32,
	pub wrap: bool,                // break long lines into rows (ignored for large files)
	pub pairs: Vec<(char, char)>,  // typing the first char also types the second (empty = auto-pairing off)
	pub one_line: bool,            // the command bar: no scroll bars, less space around the text
	pub scrolloff: usize,          // rows kept in view above and below the caret
	pub search_count: Option<usize>,   // paint only this many matches, from the caret on (None = all)
	pub search_forward: bool,      // which way they are counted
	pub found: Option<(usize, usize)>, // the match an incremental search is at: it gets an outline
}

// where the caret is and what the window shows, to come back to
pub struct Place {
	caret: usize,
	anchor: usize,
	extra: Vec<(usize, usize)>,
	want_x: Option<f32>,
	scroll: Point<f64>,
}

// what the matches for `search_count` are looked up for: pattern, caret, count, direction, Near::text
type NearKey = (String, usize, usize, bool, u64);

// The matches to paint with `search_count`. A thread looks them up, since that can mean reading megabytes for each
// typed letter; until it is done the ones from before are painted, moved along with the text.
#[derive(Default)]
struct Near {
	key: NearKey,
	matches: Vec<(usize, usize)>,
	text: u64,                      // goes up when they have to be looked up again
	job: Option<(NearKey, Receiver<Vec<(usize, usize)>>)>,
}

impl Near {
	// a..b of the text became `new` long
	fn edited(&mut self, a: usize, b: usize, new: usize) {
		self.text += 1;
		self.matches.retain(|m| m.1 <= a || m.0 >= b);
		for m in self.matches.iter_mut().filter(|m| m.0 >= b) {
			*m = (m.0 + new - (b - a), m.1 + new - (b - a));
		}
	}
}

// what the keyboard and the clipboard send. Keys have gpui's names: "a", "left", "pageup", "enter"
pub enum Event {
	Key(String, Modifiers),
	Text(String),
	Paste(String),
	Copy,
	Cut,
}

impl Event {
	// for a box that has only one line
	pub fn in_one_line(self) -> Self {
		match self {
			Event::Paste(t) => Event::Paste(t.trim_end_matches(['\n', '\r']).replace("\r\n", " ").replace(['\n', '\r'], " ")),
			ev => ev,
		}
	}
}

// one thing to draw; a frame is a list of them, the first at the bottom
pub enum Paint {
	Quad(PaintQuad),
	Text(Point<Pixels>, ShapedLine, Pixels),    // top left, the text, height of the row
}

fn rect(x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, color: Rgba) -> Paint {
	Paint::Quad(fill(Bounds::from_corners(point(px(x0), px(y0)), point(px(x1), px(y1))), color).corner_radii(px(radius)))
}

// Ctrl, or Cmd on a Mac
pub fn command(m: &Modifiers) -> bool {
	if cfg!(target_os = "macos") { m.platform } else { m.control }
}

#[derive(Clone, Copy, PartialEq)]
enum Reveal {
	Minimal,        // scroll no further than needed
	Center,
}

// what the held left button does
#[derive(Clone, Copy)]
enum Drag {
	Text { from: Point<Pixels>, at: Point<Pixels>, moved: bool },
	Bar { vertical: bool, grab: f32 },
}

#[derive(Clone)]
struct ScrollBar {
	vertical: bool,
	track: Bounds<Pixels>,
	thumb: Bounds<Pixels>,
	start: f32,      // where the track starts
	room: f32,       // how far the thumb can move
	max: f64,        // the scroll position when it is at the end
}

// something a language server found wrong (or worth saying) about a range of one line, in chars
pub struct Diag {
	pub line: usize,
	pub from: usize,
	pub to: usize,        // usize::MAX: to the end of the line (the range goes on to a later line); == from: a point
	pub severity: u8,     // 1 error, 2 warning, 3 information, 4 hint
	pub message: String,
}

const DIAG_DELAY: Duration = Duration::from_millis(500);     // how long the caret rests on a problem before its message box shows
const MAX_SHOWN: usize = 500;      // most rows of a completion list that match the typed word (the rest is one more letter away)
const DIAG_LINES: usize = 12;      // lines of the message box
const COMP_MIN: usize = 2;       // letters typed in a word before the list is asked for (. and :: ask at once)
const COMP_ROWS: usize = 10;     // rows of the list
const COMP_WIDTH: usize = 60;    // widest row, in chars
const MENU_WIDTH: usize = 100;   // ... of a list of code actions, which are sentences

struct Completion {
	items: Vec<CompItem>,
	shown: Vec<usize>,       // the items that match what is typed, in order
	sel: usize,              // which of `shown` is selected
	start: usize,            // where the word being completed starts
	any: bool,               // the word can have any character in it: a path in the command bar
	menu: bool,              // a list to pick from instead (code actions): nothing is typed into it, any other key closes it
}

impl Drop for Completion {
	// Godot sends thousands of items, and freeing them takes a while: not on the UI thread
	fn drop(&mut self) {
		if self.items.len() > 1000 {
			let items = std::mem::take(&mut self.items);
			std::thread::spawn(move || drop(items));
		}
	}
}

// A snippet as language servers write them: $1, ${2:name}, ${3|a,b|}, $0 (the end), \$ for a dollar. Returns the text
// with every placeholder replaced by its default, the placeholders as (number, start, end) in chars in the order they
// are visited (1, 2, ...), and where $0 is. Variables ($TM_FILENAME) become empty; a placeholder inside a default is
// kept as plain text; two placeholders with the same number are two stops, not mirrors.
fn parse_snippet(src: &str) -> (String, Vec<(usize, usize)>, Option<usize>) {
	let mut p = SnippetParser { src: src.chars().collect(), at: 0, out: String::new(), n: 0, stops: Vec::new(), fin: None };
	p.text(false);
	p.stops.sort_by_key(|s| s.0);                    // stable: the same number stays in text order
	(p.out, p.stops.into_iter().map(|(_, a, b)| (a, b)).collect(), p.fin)
}

struct SnippetParser {
	src: Vec<char>,
	at: usize,                          // the next char of `src`
	out: String,
	n: usize,                           // how many chars `out` has
	stops: Vec<(u32, usize, usize)>,
	fin: Option<usize>,
}

impl SnippetParser {
	fn push(&mut self, c: char) {
		self.out.push(c);
		self.n += 1;
	}

	// goes over this char if it is the next one
	fn eat(&mut self, c: char) -> bool {
		let hit = self.src.get(self.at) == Some(&c);
		self.at += hit as usize;
		hit
	}

	// up to the end, or up to the } that ends a default
	fn text(&mut self, in_default: bool) {
		let mut depth = 0;
		while let Some(&c) = self.src.get(self.at) {
			if c == '}' && in_default && depth == 0 {
				return;
			}
			self.at += 1;
			match c {
				'\\' if self.src.get(self.at).is_some_and(|next| "$}\\|,".contains(*next)) => {
					self.push(self.src[self.at]);
					self.at += 1;
				}
				'$' => self.dollar(),
				_ => {
					depth += (c == '{') as i32 - (c == '}') as i32;
					self.push(c);
				}
			}
		}
	}

	// what comes after a $
	fn dollar(&mut self) {
		let braced = self.eat('{');
		let digits: String = self.src[self.at..].iter().take_while(|d| d.is_ascii_digit()).collect();
		if digits.is_empty() {
			return self.variable(braced);
		}
		self.at += digits.len();
		let start = self.n;
		if braced {
			if self.eat(':') {
				// the default, as plain text: the placeholders in it do not count
				let (stops, fin) = (self.stops.clone(), self.fin);
				self.text(true);
				(self.stops, self.fin) = (stops, fin);
			} else if self.eat('|') {
				let choices: String = self.src[self.at..].iter().take_while(|c| **c != '|').collect();
				choices.split(',').next().unwrap_or("").chars().for_each(|c| self.push(c));
				self.at = (self.at + choices.chars().count() + 1).min(self.src.len());       // and the closing |
			}
			self.eat('}');
		}
		match digits.parse().unwrap_or(0) {
			0 => self.fin = Some(start),
			num => self.stops.push((num, start, self.n)),
		}
	}

	// skip its name, and its default when it is in braces
	fn variable(&mut self, braced: bool) {
		self.at += self.src[self.at..].iter().take_while(|c| c.is_alphanumeric() || **c == '_').count();
		let mut depth = 1;
		while braced && depth > 0 && self.at < self.src.len() {
			depth += (self.src[self.at] == '{') as i32 - (self.src[self.at] == '}') as i32;
			self.at += 1;
		}
	}
}

// a line whose closing word moved it: the blanks it had and the ones it has now
struct Moved {
	line: usize,
	from: String,
	to: String,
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
	want_x: Option<f32>,           // where in the row Up/Down try to stay, in pixels
	reveal: Option<Reveal>,        // scroll the caret into view next frame
	pub readonly: bool,             // the text cannot be edited (the output buffer of `:diag`); append still works
	pub scroll: Point<f64>,         // where the window is scrolled to, in pixels (f64: f32 is too coarse for millions of lines)
	scrolloff: usize,               // copied from the style each frame
	clicked: Option<usize>,         // the caret of a click after which the window scrolled (scrolloff), for the second click
	near: Near,
	view: Option<View>,             // how the last frame was laid out: the mouse is looked up in it
	drag: Option<Drag>,             // the left button is held down
	pub caret_bounds: Bounds<Pixels>,   // where the caret was drawn (an input method puts its window there)
	pub composing: String,          // what an input method is composing, not in the text yet
	page_rows: usize,              // rows per PageUp/PageDown, measured from the last frame
	widest: Option<f32>,           // the widest line seen so far in pixels, sets the horizontal scroll range; None = look for it
	pub changed: bool,             // the text was edited; the owner takes it
	pairs: Vec<(char, char)>,      // auto-pairing, copied from the style each frame
	pub autoindent: bool,          // Enter copies the indentation of the line it breaks
	pub indent: Indent,            // what Tab, Shift+Tab, Backspace and Enter indent with
	pub relative_range: Option<usize>, // relative numbers only within this many lines of the caret (None = all)
	pub cursorline: Option<Rgba>, // paint the caret's line (all its rows) with this color
	comp: Option<Completion>,       // the completion list, while it is open
	snippet: Option<Snippet>,       // placeholders still to visit (Tab / Shift+Tab), after a completion with parameters
	pub picked: Option<usize>,      // the entry of open_menu that was chosen; the owner takes it
	pub comp_request: Option<bool>, // the editor wants a list (true: asked for with Ctrl+Space); the owner takes it and asks the server
	pub popup_colors: [Rgba; 3], // completion list: background, selected row, text
	pub popup: Vec<Paint>,       // the list of the command bar or of a plugin's window, which is higher than they are: painted over the rest
	pub diag_float: bool,           // show the message of the problem under the caret in a box (after DIAG_DELAY)
	still_since: Option<Instant>,   // when the caret or the text last changed
	still_pos: (usize, usize),      // the caret and anchor at that time
	pub hover_pos: Option<Point<Pixels>>,   // where the mouse is (None: not over the text)
	hover_idx: Option<usize>,       // the character of a problem under the mouse, and since when
	hover_since: Option<Instant>,
	pub diagnostics: Vec<Diag>,     // from the language server, sorted by position; drawn as a line under the range
	pub diag_colors: Option<[Rgba; 4]>, // error, warning, information, hint; None = not drawn
	pub match_color: Option<Rgba>,  // paint the bracket at the caret and its partner with this color
	pub blocks: Option<&'static Blocks>, // the words that close blocks in this file
	moved: Option<Moved>,                // the line a closing word moved last
	pub match_pairs: Vec<(char, char)>, // the brackets that match (opener != closer); empty = none
	pub relative: Option<bool>,    // gutter shows distances from the caret line; Some(true) = the caret line keeps its real number
	pub syntax_palette: Option<Palette>, // colors for syntax highlighting; None = off
	syntax: Option<Syntax>,        // the parse tree of the text, while a grammar is set for it
	pub boxed: bool,               // the window of a plugin: no space around the text
	pub colors: Vec<(usize, usize, usize, Rgba, bool)>,   // parts of lines with a color of their own: line, bytes from..to, and whether it is behind the text
	pub conceal: bool,             // hide the markup of tutor links and anchors (see links.rs)
	pub reveal_caret_line: bool,   // ... except on the caret's line (Neovim's concealcursor: the command line shows it)
	pub link_color: Rgba,       // color and underline of a link
	pub link_request: Option<String>, // a link was activated (double click, Ctrl+Enter): its target, for the owner to follow
	wrap_on: bool,                 // wrapping is in effect (st.wrap, and not a large file), as of the last frame
	wrap_cols: usize,              // width of a row when wrapping, in columns (an "M" each), as of the last frame
	widths: Widths,                // what the chars take of that
	wrap: WrapRows,
}

// How many rows each line takes when wrapping, and the rows before each line (one entry longer).
// Rebuilt from the text when the width or the font changes or the text is replaced; kept in step by splicing
// when the Editor itself edits.
// a rebuild walks the whole text, see wrap_mid_file for the cost on a file just under the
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

// a frame that is being drawn
struct Frame<'a> {
	st: &'a EditorStyle,
	v: View,
	rows: Vec<VRow>,         // the ones on the screen
	x: f32,                  // of the content origin, on the screen
	scroll_y: f64,
}

impl Frame<'_> {
	// the screen y of a drawn row, computed relative to the top of the window (keeps f32 numbers small)
	fn y(&self, vr: &VRow) -> f32 {
		self.row_y(vr.vrow)
	}

	fn row_y(&self, vrow: usize) -> f32 {
		f32::from(self.v.area.top()) + ((self.v.pad as f64 + vrow as f64 * self.v.row_h as f64) - self.scroll_y) as f32
	}

	// from where to where the columns a..b of a row are
	fn span(&self, vr: &VRow, a: usize, b: usize) -> (f32, f32) {
		(self.x + vr.row.x_of(a, &self.v), self.x + vr.row.x_of(b, &self.v))
	}

	// a box as high as the row
	fn block(&self, vr: &VRow, (x0, x1): (f32, f32), radius: f32, color: Rgba) -> Paint {
		rect(x0, self.y(vr), x1, self.y(vr) + self.v.row_h, radius, color)
	}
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

// How wide every char is drawn, so that wrapping fits any font. A char is measured the first time it is
// seen. The widths are whole numbers (1/1024 pixel): sums are exact, and in a monospace font a row takes
// exactly `cols` chars. Kerning is not counted, it moves the end of a row by less than WRAP_RIGHT_PAD.
struct Widths {
	font: Option<(Rc<WindowTextSystem>, FontId, f32)>,   // None before the first frame: every char is one column
	col: usize,                   // the width of a column: an "M"
	tabstop: usize,               // Indent::tabstop
	chars: RefCell<Vec<u32>>,     // by char code, as long as the highest one seen needs; UNSEEN = not measured yet
	marks: RefCell<HashMap<usize, Vec<usize>>>,   // long lines that do not wrap: where the chars 0, MARK, 2 * MARK... are, by line
}

const UNSEEN: u32 = u32::MAX;

impl Default for Widths {
	fn default() -> Self {
		Self { font: None, col: 1, tabstop: Indent::default().tabstop, chars: RefCell::default(), marks: RefCell::default() }
	}
}

impl Widths {
	fn new(ts: &Rc<WindowTextSystem>, id: FontId, font_px: f32, tabstop: usize) -> Self {
		let mut w = Self { font: Some((ts.clone(), id, font_px)), tabstop, ..Self::default() };
		w.col = w.measure('M').max(1) as usize;
		w
	}

	fn is_for(&self, id: FontId, font_px: f32, tabstop: usize) -> bool {
		self.tabstop == tabstop && self.font.as_ref().is_some_and(|f| f.1 == id && f.2 == font_px)
	}

	fn measure(&self, c: char) -> u32 {
		self.font.as_ref().map_or(1, |(ts, id, size)| (f32::from(ts.layout_width(*id, px(*size), c)) * 1024.0).round() as u32)
	}

	fn of(&self, chars: &mut Vec<u32>, c: char) -> usize {
		let i = c as usize;
		if i >= chars.len() {
			chars.resize((i + 1).next_power_of_two().max(128), UNSEEN);
		}
		if chars[i] == UNSEEN {
			chars[i] = self.measure(c);
		}
		chars[i] as usize
	}

	// Where a tab at x ends: at the next tab stop, or the one after that when it is less than half a blank away.
	fn tab_end(&self, chars: &mut Vec<u32>, x: usize) -> usize {
		let blank = self.of(chars, ' ').max(1);
		let tab = self.tabstop * blank;
		((x + blank / 2) / tab + 1) * tab
	}

	// where a char that starts at x ends
	fn after(&self, chars: &mut Vec<u32>, x: usize, c: char) -> usize {
		if c == '\t' { self.tab_end(chars, x) } else { x + self.of(chars, c) }
	}

	// The tabs of a laid out line are still blanks: move what is behind each of them to its tab stop. `text` is the
	// line with the tabs in it, `x0` where it starts, counted from column 0. Glyphs are in drawing order, left to right.
	fn place_tabs(&self, line: &mut ShapedLine, text: &str, x0: f32) {
		let mut chars = self.chars.borrow_mut();
		let ends: Vec<Pixels> = line.runs.iter().flat_map(|r| r.glyphs.iter()).skip(1).map(|g| g.position.x).chain([line.width]).collect();
		let (mut ends, mut shift) = (ends.into_iter(), px(0.0));
		let runs = line.runs.iter().map(|r| ShapedRun { font_id: r.font_id, glyphs: r.glyphs.iter().map(|g| {
			let mut g = g.clone();
			g.position.x += shift;
			let end = ends.next().unwrap_or(line.width);
			if text.as_bytes().get(g.index) == Some(&b'\t') {
				let x = ((f32::from(g.position.x) + x0) as f64 * 1024.0).round().max(0.0) as usize;
				shift = px((self.tab_end(&mut chars, x) as f64 / 1024.0) as f32 - x0) - end;
			}
			g
		}).collect() }).collect();
		**line = Arc::new(LineLayout { font_size: line.font_size, width: line.width + shift, ascent: line.ascent, descent: line.descent, runs, len: line.len });
	}
}

// Calls `row_start(col)` with the first column (in chars) of every row a line is broken into; the
// first is always 0. A row breaks after its last space or tab when it can, in the middle of a word
// when one word is wider than the row. A row is `cols` columns wide, see Widths.
fn wrap_rows(text: &str, cols: usize, widths: &Widths, mut row_start: impl FnMut(usize)) {
	row_start(0);
	if text.len() * widths.tabstop.max(4) <= cols && text.is_ascii() {
		return;                    // even all tabs would fit, and letters wider than an M
	}
	let max = cols * widths.col;
	let mut chars = widths.chars.borrow_mut();
	// `space`: the column after the last blank of this row (0 = none); `since`: the width of what follows it
	let (mut start, mut width, mut space, mut since) = (0, 0, 0, 0);
	for (i, c) in text.chars().enumerate() {
		let blank = c == ' ' || c == '\t';
		let mut end = widths.after(&mut chars, width, c);
		while end > max && i > start {
			let brk = if space > start { space } else { i };
			row_start(brk);
			start = brk;
			width = if brk == i { 0 } else { since };    // what follows the blank starts the new row
			since = width;
			space = 0;
			end = widths.after(&mut chars, width, c);      // a tab is not as wide there
		}
		since += end - width;
		width = end;
		if blank {
			space = i + 1;
			since = 0;
		}
	}
}

// how a frame is laid out
#[derive(Clone)]
struct View {
	font: Font,
	font_px: f32,
	color: Rgba,
	char_w: f32,
	row_h: f32,
	pad: f32,       // space above the first line and below the last
	text_x: f32,    // x of column 0, relative to the content origin (the gutter is left of it)
	hx0: f32,       // visible horizontal range, relative to the content origin
	hx1: f32,
	area: Bounds<Pixels>,
	one_line: bool,
}

// The font of that family. FontFeatures::disable_ligatures() is not enough for "off": it leaves out calt only, and some
// fonts have their ligatures in liga or clig.
pub fn font_of(family: &SharedString, ligatures: bool) -> Font {
	let mut font = gpui::font(family.clone());
	if !ligatures {
		font.features = gpui::FontFeatures(Arc::new(["calt", "liga", "clig"].map(|tag| (tag.to_owned(), 0)).to_vec()));
	}
	font
}

// (width of a char, height of a row): measured, the font may have been replaced with `set font`
pub fn cell_size(font: &Font, font_px: f32, window: &Window) -> (f32, f32) {
	let ts = window.text_system();
	let line = ts.shape_line("M".into(), px(font_px), &[syntax::run(font, 1, rgb(0, 0, 0))], None);
	(f32::from(line.width()).max(1.0), (f32::from(line.ascent) + f32::from(line.descent).abs()).round().max(1.0))
}

// bytes from..to in another color. A cut inside of a character would be a crash, so it goes to the next one.
fn recolor(runs: Vec<TextRun>, text: &str, from: usize, to: usize, color: Rgba) -> Vec<TextRun> {
	let whole = |mut i: usize| {
		while !text.is_char_boundary(i) {
			i += 1;
		}
		i
	};
	let (from, to) = (whole(from.min(text.len())), whole(to.min(text.len())));
	let (mut out, mut at) = (Vec::with_capacity(runs.len() + 2), 0);
	for run in runs {
		let end = at + run.len;
		let (a, b) = (from.clamp(at, end), to.clamp(at, end).max(from.clamp(at, end)));
		for (len, inside) in [(a - at, false), (b - a, true), (end - b, false)] {
			if len > 0 {
				out.push(TextRun { len, color: if inside { color.into() } else { run.color }, ..run.clone() });
			}
		}
		at = end;
	}
	out
}

impl View {
	fn new(st: &EditorStyle, window: &Window, area: Bounds<Pixels>, pad: f32) -> Self {
		let font = font_of(&st.family, st.ligatures);
		let (char_w, row_h) = cell_size(&font, st.font_px, window);
		Self { font, font_px: st.font_px, color: st.font, char_w, row_h, pad, text_x: 5.0, hx0: 0.0, hx1: f32::from(area.size.width), area, one_line: st.one_line }
	}

	fn shape(&self, ts: &WindowTextSystem, text: String, runs: &[TextRun]) -> ShapedLine {
		ts.shape_line(text.into(), px(self.font_px), runs, None)
	}

	// text in one color
	fn label(&self, window: &Window, text: String, color: Rgba) -> ShapedLine {
		let run = syntax::run(&self.font, text.len(), color);
		self.shape(window.text_system(), text, &[run])
	}

	// where a box of that size goes: under the row at `at`, above it when there is no room, inside the window. From the
	// command bar it reaches over the text.
	fn place_box(&self, at: (f32, f32), w: f32, h: f32) -> (f32, f32) {
		let (left, top, right, bottom) = (f32::from(self.area.left()), f32::from(self.area.top()), f32::from(self.area.right()), f32::from(self.area.bottom()));
		let (left, top) = if self.one_line { (0.0, 0.0) } else { (left, top) };
		let below = at.1 + self.row_h + 2.0;
		(at.0.min(right - w).max(left), if below + h <= bottom { below } else { (at.1 - h - 2.0).max(top) })
	}

	fn text(&self, line: ShapedLine, x: f32, y: f32) -> Paint {
		Paint::Text(point(px(x), px(y)), line, px(self.row_h))
	}
}

fn widest(lines: &[ShapedLine]) -> f32 {
	lines.iter().map(|l| f32::from(l.width)).fold(0.0, f32::max)
}

// One laid out line (for a very long line: the part of it around the visible columns).
struct Row {
	shaped: ShapedLine, // one char for every char of `text` that is not hidden, a blank for a tab
	text: String,
	first_col: usize,
	last_col: usize,
	x: f32,             // x of the text relative to the content origin
	hide: Vec<std::ops::Range<usize>>,   // chars of `text` that are not drawn (link markup); empty unless concealing
}

// ---- a ligature can be a single glyph for several chars. gpui only knows where the glyph starts, so its width is
// ---- shared out evenly and the caret, clicks and selections still get to every char in it

// The ligature that covers this byte of the drawn text: its bytes, and the x where it starts and ends. Only ASCII:
// a letter with a separate accent is also one glyph for two chars, and nothing should be placed inside that.
fn ligature(line: &LineLayout, text: &str, byte: usize) -> Option<(std::ops::Range<usize>, f32, f32)> {
	let glyphs = || line.runs.iter().flat_map(|r| r.glyphs.iter());
	let start = glyphs().map(|g| g.index).filter(|&i| i <= byte).max()?;
	let end = glyphs().map(|g| g.index).filter(|&i| i > byte).min().unwrap_or(text.len());
	if byte >= end || end - start < 2 || !text.get(start..end)?.is_ascii() {
		return None;
	}
	let x0 = glyphs().filter(|g| g.index == start).map(|g| f32::from(g.position.x)).fold(f32::MAX, f32::min);
	let x1 = glyphs().filter(|g| g.index != start).map(|g| f32::from(g.position.x)).filter(|&x| x > x0).fold(f32::from(line.width), f32::min);
	Some((start..end, x0, x1))
}

fn x_of_byte(line: &LineLayout, text: &str, byte: usize) -> f32 {
	let starts_a_glyph = line.runs.iter().flat_map(|r| r.glyphs.iter()).any(|g| g.index == byte);     // nearly always, and cheaper
	match if starts_a_glyph { None } else { ligature(line, text, byte) } {
		Some((r, x0, x1)) => x0 + (x1 - x0) * (byte - r.start) as f32 / r.len() as f32,
		None => f32::from(line.x_for_index(byte)),
	}
}

// the byte of the drawn text that starts nearest to x
fn byte_at_x(line: &LineLayout, text: &str, x: f32) -> usize {
	let near = line.closest_index_for_x(px(x));     // an edge of the ligature under x, if there is one
	let far = |b: usize| (x_of_byte(line, text, b) - x).abs();
	let inside = [near.checked_sub(1), Some(near)].into_iter().flatten().filter_map(|b| ligature(line, text, b)).flat_map(|l| l.0);
	inside.fold(near, |best, b| if far(b) < far(best) { b } else { best })
}

// A row with links: the hidden chars left out, the linked ones in the link color with a line under them.
fn link_job(text: &str, hide: &[std::ops::Range<usize>], styled: &[std::ops::Range<usize>], v: &View, link: Rgba) -> (String, Vec<TextRun>) {
	let (mut out, mut runs, mut cur) = (String::new(), Vec::<TextRun>::new(), None);
	for (i, c) in text.chars().enumerate() {
		if hide.iter().any(|r| r.contains(&i)) {
			continue;
		}
		let linked = styled.iter().any(|r| r.contains(&i));
		if cur != Some(linked) {
			cur = Some(linked);
			let mut run = syntax::run(&v.font, 0, if linked { link } else { v.color });
			run.underline = linked.then(|| UnderlineStyle { thickness: px(1.0), color: Some(link.into()), wavy: false });
			runs.push(run);
		}
		out.push(c);
		runs.last_mut().expect("pushed above").len += c.len_utf8();
	}
	(out, runs)
}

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

fn toggle_comment(text: &str, tok: &str) -> String {
    fn indent(l: &str) -> usize { l.len() - l.trim_start_matches([' ', '\t']).len() }
    let body: Vec<&str> = text.split('\n').filter(|l| !l.trim().is_empty()).collect();
    let all = !body.is_empty() && body.iter().all(|l| l[indent(l)..].starts_with(tok));
    let at = body.iter().map(|l| indent(l)).min().unwrap_or(0);
    text.split('\n').map(|l| {
        if l.trim().is_empty() { return l.to_owned(); }
        if all {
            let (head, rest) = l.split_at(indent(l));
            let rest = &rest[tok.len()..];
            format!("{head}{}", rest.strip_prefix(' ').unwrap_or(rest))
        } else {
            format!("{}{tok} {}", &l[..at], &l[at..])
        }
    }).collect::<Vec<_>>().join("\n")
}

// One level more or less in front of every line (empty lines stay empty). As in Neovim, the blanks that were there are
// written again with the tabs or spaces of the options.
fn shift_text(text: &str, dedent: bool, indent: Indent) -> String {
	text.split('\n').map(|l| {
		if l.is_empty() || l == "\r" {
			return l.to_owned();
		}
		let rest = l.trim_start_matches(is_blank);
		let width = indent.width(&l[..l.len() - rest.len()]);
		let width = if dedent { width.saturating_sub(indent.level()) } else { width + indent.level() };
		indent.blanks(0, width) + rest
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

// Some chars are not drawn (link markup): `hide` has their ranges, in order. How many of the first `col` chars are drawn:
fn drawn_col(hide: &[std::ops::Range<usize>], col: usize) -> usize {
	col - hide.iter().map(|r| r.end.min(col).saturating_sub(r.start)).sum::<usize>()
}

// the char that is drawn as number `n`
fn col_of_drawn(hide: &[std::ops::Range<usize>], n: usize) -> usize {
	hide.iter().fold(n, |c, r| if c >= r.start { c + r.len() } else { c })
}

impl Row {
	// The char column nearest to x, which is relative to the content origin. `last`: this is the last row of its line. On
	// another one the end of the row is no place for the caret, it would be drawn on the next.
	fn col_at(&self, x: f32, last: bool) -> usize {
		let drawn = &self.shaped.text;
		let byte = byte_at_x(&self.shaped, drawn, x - self.x);
		let n = drawn.get(..byte).map_or(0, |t| t.chars().count());
		let end = if last { self.last_col } else { self.last_col.saturating_sub(1).max(self.first_col) };
		(self.first_col + col_of_drawn(&self.hide, n)).min(end)
	}

	// x of a column relative to the content origin
	fn x_of(&self, col: usize, v: &View) -> f32 {
		if col < self.first_col {
			self.x - (self.first_col - col) as f32 * v.char_w     // left of the laid out part of a long line: just somewhere there
		} else if col > self.last_col {
			self.right() + (col - self.last_col) as f32 * v.char_w     // the line ending, or as above
		} else {
			let (n, drawn) = (drawn_col(&self.hide, col - self.first_col), &self.shaped.text);
			let byte = drawn.char_indices().nth(n).map_or(drawn.len(), |(i, _)| i);
			self.x + x_of_byte(&self.shaped, drawn, byte)
		}
	}

	fn right(&self) -> f32 {
		self.x + f32::from(self.shaped.width)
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
			want_x: None,
			reveal: None,
			scrolloff: 0,
			clicked: None,
			near: Near::default(),
			view: None,
			drag: None,
			caret_bounds: Bounds::default(),
			composing: String::new(),
			readonly: false,
			scroll: Point::default(),
			page_rows: 20,
			widest: None,
			changed: false,
			pairs: Vec::new(),
			autoindent: false,
			indent: Indent::default(),
			relative: None,
			cursorline: None,
			comp: None,
			snippet: None,
			picked: None,
			comp_request: None,
			popup_colors: [rgb(68, 71, 90), rgb(98, 114, 164), rgb(248, 248, 242)],
			popup: Vec::new(),
			diag_float: false,
			still_since: None,
			still_pos: (0, 0),
			hover_pos: None,
			hover_idx: None,
			hover_since: None,
			diagnostics: Vec::new(),
			diag_colors: None,
			match_color: None,
			blocks: None,
			moved: None,
			match_pairs: Vec::new(),
			relative_range: None,
			syntax_palette: None,
			syntax: None,
			boxed: false,
			colors: Vec::new(),
			conceal: false,
			reveal_caret_line: false,
			link_color: rgb(0, 136, 255),
			link_request: None,
			wrap_on: false,
			wrap_cols: 80,
			widths: Widths::default(),
			wrap: WrapRows { cols: 0, valid: false, rows: Vec::new(), prefix: vec![0] },
		}
	}

	// Replace the document (after :e). Caret, selection, undo history and scroll start over.
	pub fn load(&mut self, buf: Buffer) {
		self.widest = None;
		self.buf = buf;
		self.caret = 0;
		self.anchor = 0;
		self.extra.clear();
		self.want_x = None;
		self.reveal = None;
		self.scroll = Point::default();
		self.drag = None;
		self.snippet = None;
		self.text_replaced();
	}

	// Move the caret to a char index and scroll it to the middle of the window (search results).
	pub fn jump_to(&mut self, idx: usize) {
		let idx = self.buf.normalize(idx);
		self.caret = idx;
		self.anchor = idx;
		self.extra.clear();
		self.want_x = None;
		self.buf.break_group();
		self.near.text += 1;        // the same pattern may be searched with other settings (ignorecase)
		self.reveal = Some(Reveal::Center);
	}

	// Move the caret there, and scroll no further than needed.
	pub fn show_at(&mut self, idx: usize) {
		self.jump_to(idx);
		self.reveal = Some(Reveal::Minimal);
	}

	#[cfg(test)]
	pub fn area(&self) -> Option<Bounds<Pixels>> {
		self.view.as_ref().map(|v| v.area)
	}

	pub fn place(&self) -> Place {
		Place { caret: self.caret, anchor: self.anchor, extra: self.extra.clone(), want_x: self.want_x, scroll: self.scroll }
	}

	// Back to a place. The text may have changed since.
	pub fn go_back(&mut self, p: &Place) {
		let fit = |i: usize| self.buf.normalize(i);
		(self.caret, self.anchor, self.extra) = (fit(p.caret), fit(p.anchor), p.extra.iter().map(|&(c, a)| (fit(c), fit(a))).collect());
		(self.want_x, self.scroll, self.reveal) = (p.want_x, p.scroll, None);
	}

	// The grammar that colors this text (None: none). The parse tree is kept while the same grammar stays set.
	pub fn set_grammar(&mut self, g: Option<Arc<Grammar>>) {
		match g {
			Some(g) if self.syntax.as_ref().is_some_and(|s| s.is(&g)) => {}
			Some(g) => self.syntax = Some(Syntax::new(g)),
			None => self.syntax = None,
		}
	}

	// the text changed in a way that was not followed
	fn text_replaced(&mut self) {
		self.rows_replaced();
		if let Some(s) = &mut self.syntax {
			s.invalidate();
		}
	}

	// ... or only the highlighting followed it
	fn rows_replaced(&mut self) {
		self.near.text += 1;
		self.near.matches.clear();
		self.wrap.valid = false;
		self.widths.marks.get_mut().clear();
	}

	// Colors for the rows `first..last`, for layout_vrow. Parsing and coloring run on a thread; this only starts or
	// collects that, and the colors it has may be a parse behind.
	fn update_highlight(&mut self, first: usize, last: usize, wake: &Wake) {
		if self.syntax_palette.is_none() || first >= last {
			return;
		}
		let (l0, l1) = (self.row_to_line(first).0, self.row_to_line(last - 1).0);
		let (Some(s), Some(r)) = (&mut self.syntax, self.buf.rope()) else { return };
		let (a, b) = (r.line_to_byte(l0.min(r.len_lines())), r.line_to_byte((l1 + 1).min(r.len_lines())));
		s.update(r, a..b, wake);
	}

	// (line, column) of the caret, both from 1
	pub fn line_col_1based(&self) -> (i32, i32) {
		let (l, c) = self.buf.line_col(self.caret);
		(l as i32 + 1, c as i32 + 1)
	}

	pub fn selection(&self) -> Option<(usize, usize)> {
		if self.anchor == self.caret { None } else { Some((self.anchor.min(self.caret), self.anchor.max(self.caret))) }
	}

	// ---------------------------------------------------------------- editing

	fn replace_range(&mut self, a: usize, b: usize, text: &str, kind: EditKind) {
		if self.buf.read_only() || self.readonly {
			return;
		}
		let after = a + self.buf.units(text);
		self.snippet_edited(a, b, after - a);
		let ((la, col), lb) = (self.buf.line_col(a), self.buf.line_col(b).0);   // the lines this replaces
		let marks = self.widths.marks.get_mut();
		marks.retain(|&l, _| l <= la || (la == lb && !text.contains('\n')));     // the lines below may have another number now
		if let Some(m) = marks.get_mut(&la) {
			m.truncate(col / MARK + 1);
		}
		let pre = self.syntax.as_ref().and_then(|_| self.buf.rope()).map(|r| syntax::pre(r, a, b));
		self.buf.edit(a, b - a, text, self.caret, after, kind);
		if let (Some(s), Some(p), Some(r)) = (&mut self.syntax, pre, self.buf.rope()) {
			s.edited(r, p, text.len());
		}
		if self.wrap_on && self.wrap.valid && lb < self.wrap.rows.len() {
			// only the lines that were touched have a new number of rows
			let (cols, widths, buf) = (self.wrap.cols, &self.widths, &self.buf);
			let counts: Vec<u32> = (la..=buf.line_col(after).0).map(|l| Self::count_rows(buf, l, cols, widths)).collect();
			self.wrap.rows.splice(la..=lb, counts);
			self.wrap.rebuild_prefix();
		} else {
			self.wrap.valid = false;
		}
		self.caret = after;
		self.anchor = after;
		self.want_x = None;
		self.reveal = Some(Reveal::Minimal);
		self.near.edited(a, b, after - a);
		self.changed = true;
	}

	// :set fileformat: every line gets this ending, as one undo step. Returns whether the text is another one now.
	pub fn set_crlf(&mut self, crlf: bool) -> bool {
		let Some(text) = self.buf.with_crlf(crlf) else { return false };
		let (caret, anchor) = (self.buf.line_col(self.caret), self.buf.line_col(self.anchor));
		self.extra.clear();
		self.buf.begin_step();
		self.replace_range(0, self.buf.len_chars(), &text, EditKind::Other);
		self.buf.end_step();
		self.buf.crlf_changed(crlf);
		self.caret = self.buf.idx_at(caret.0, caret.1);
		self.anchor = self.buf.idx_at(anchor.0, anchor.1);
		true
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
		self.indent_closer();
	}

	// Auto-pairing of one typed char; true when it did the typing itself.
	//   - a closer (or quote) typed right before the same char steps over it
	//   - an opener inserts both chars, caret between, when the next char is blank, a closer or the end
	//   - a quote (opener == closer) does not pair right after a letter or digit: don't, it's
	//   - an opener typed over a selection wraps the selection
	// no memory of which closers were auto-inserted, so a closer typed before an existing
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
		if self.newline_by_syntax(a, b) {
			return;
		}
		if self.autoindent {
			text += &self.indent.blanks(0, self.indent_before(a));
		}
		self.replace_range(a, b, &text, EditKind::Other);
	}

	// how wide the blanks at the start of the line are, as far as `idx` (Enter inside the indent keeps only what is left of it)
	fn indent_before(&self, idx: usize) -> usize {
		let mut i = self.buf.line_to_char(self.buf.line_col(idx).0);
		let mut old = String::new();
		while i < idx {
			match self.buf.char_at(i) {
				Some(c) if is_blank(c) => old.push(c),
				_ => break,
			}
			i = self.buf.next_idx(i);
		}
		self.indent.width(&old)
	}

	// The columns where the lines after the one of `a` are to start (or that line too, when `text` has no line break), if
	// `text` replaces [a, b). None when the language has no indents.scm.
	fn syntax_indents(&self, a: usize, b: usize, text: &str) -> Option<Vec<Option<usize>>> {
		let (s, mut r) = (self.syntax.as_ref()?, self.buf.rope()?.clone());
		let (pre, row, breaks) = (syntax::pre(&r, a, b), self.buf.line_col(a).0, text.matches('\n').count());
		r.remove(a..b);
		r.insert(a, text);
		s.indents(&r, pre, text.len(), row + breaks.min(1)..row + breaks + 1, self.indent)
	}

	// Enter with the indents.scm of the language; false when it has none. Between a pair, "{|}", the closer gets a line of
	// its own. The blanks behind the caret go, as in Neovim.
	fn newline_by_syntax(&mut self, a: usize, mut b: usize) -> bool {
		if self.buf.read_only() || self.readonly {
			return false;
		}
		while self.buf.char_at(b).is_some_and(is_blank) {
			b = self.buf.next_idx(b);
		}
		let (open, close) = (self.buf.char_before(a), self.buf.char_at(b));
		let pair = self.pairs.iter().any(|&(o, c)| o != c && open == Some(o) && close == Some(c));
		let nl = self.buf.newline();
		let Some(columns) = self.syntax_indents(a, b, &nl.repeat(1 + pair as usize)) else { return false };
		let above = self.indent_before(a);
		let lines: Vec<String> = columns.iter().map(|c| nl.to_owned() + &self.indent.blanks(0, c.unwrap_or(above))).collect();
		self.replace_range(a, b, &lines.concat(), EditKind::Other);
		self.caret = a + self.buf.units(&lines[0]);
		self.anchor = self.caret;
		true
	}

	// Something was typed. When the line has only a closing bracket or word so far, it goes back to where its block starts.
	// A word that goes on ("end" to "endpoint") takes the line to where it was.
	fn indent_closer(&mut self) {
		let moved = self.moved.take();
		let (head, caret, line) = (self.line_before(self.caret), self.caret, self.buf.line_col(self.caret).0);
		let closer = head.trim_start_matches(is_blank);
		let blanks = &head[..head.len() - closer.len()];
		let word = !closer.is_empty() && closer.chars().all(is_word) && !self.buf.char_at(caret).is_some_and(is_word);
		if !word && !matches!(closer, "}" | ")" | "]") {
			return;
		}
		let was = moved.filter(|m| m.line == line && m.to == blanks).map_or(blanks.to_owned(), |m| m.from);
		let column = if word { self.word_column(closer, line, &was) } else { self.bracket_column() };
		let new = column.map_or(was.clone(), |c| self.indent.blanks(0, c));
		if new != blanks {
			let (start, tail) = (caret - self.buf.units(&head), self.buf.units(closer));
			self.replace_range(start, caret - tail, &new, EditKind::Other);
			self.caret += tail;
			self.anchor = self.caret;
		}
		if new != was && self.extra.is_empty() {
			self.moved = Some(Moved { line, from: was, to: new });
		}
	}

	// where the line goes whose first char is the closing bracket before the caret
	fn bracket_column(&self) -> Option<usize> {
		if let Some(columns) = self.syntax_indents(self.caret, self.caret, "") {
			return columns[0];
		}
		let (_, open) = self.bracket_match().filter(|m| self.buf.next_idx(m.0) == self.caret)?;
		Some(self.indent_before(open))
	}

	// Where a line goes that has only `word`, and started with the blanks `was` before it was one that closes: to the line
	// above that is less far in, unless the line right above opens the block or is further in. For a language that is not in
	// blocks.rs its indents.scm is asked, which is often wrong about a block that is not finished.
	fn word_column(&self, word: &str, line: usize, was: &str) -> Option<usize> {
		let Some(blocks) = self.blocks else {
			return self.syntax.as_ref()?.word_indent(self.buf.rope()?, line, word, self.indent);
		};
		if !blocks.closes(word) {
			return None;
		}
		let here = self.indent.width(was);
		let mut above = (line.saturating_sub(CLOSER_LINES)..line).rev().map(|l| self.buf.line_text(l)).filter(|t| !t.trim().is_empty())
			.map(|t| (self.indent.width(&t[..t.len() - t.trim_start_matches(is_blank).len()]), t));
		let (width, text) = above.next()?;
		if width != here || blocks.opens(&text) {
			return Some(width.min(here));
		}
		above.find(|l| l.0 < here).map(|l| l.0)
	}
	
	// Ctrl+/ : comment the selected lines (or the caret's line) with `tok`, or uncomment them when they all are already.
	// False when nothing changed: read-only, a selection over 1 MB, or no text to toggle.
	pub fn toggle_comment_lines(&mut self, tok: &str) -> bool {
	    if self.buf.read_only() || self.readonly {
	        return false;
	    }
	    self.extra.clear();
	    let (a, b) = self.selection().unwrap_or((self.caret, self.caret));
	    let (la, mut lb) = (self.buf.line_col(a).0, self.buf.line_col(b).0);
	    if b > a && self.buf.line_col(b).1 == 0 {
	        lb -= 1;                     // a selection that ends at the start of a line leaves that line alone
	    }
	    let (start, end) = (self.buf.line_to_char(la), self.buf.line_end(lb));
	    if end - start > 1_000_000 {
	        return false;
	    }
	    let old = self.buf.slice_string(start, end);
	    let new = toggle_comment(&old, tok);
	    if new == old {
	        return false;
	    }
	    let (had_selection, caret) = (a != b, self.caret);
	    let delta = self.buf.units(&new) as isize - self.buf.units(&old) as isize;
	    let new_end = start + self.buf.units(&new);
	    self.replace_range(start, end, &new, EditKind::Other);
	    if had_selection {
	        self.anchor = start;         // the lines stay selected
	    } else {
	        self.caret = (caret as isize + delta).clamp(start as isize, new_end as isize) as usize;
	        self.anchor = self.caret;
	    }
	    true
	}
	
	
	// the selected lines (or the caret's line) swap places with the line above / below.
	// False when nothing moved: read-only, already at the edge, or a selection over 1 MB.
	pub fn move_lines(&mut self, down: bool) -> bool {
	    if self.buf.read_only() || self.readonly {
	        return false;
	    }
	    self.extra.clear();
	    let (a, b) = self.selection().unwrap_or((self.caret, self.caret));
	    let (la, mut lb) = (self.buf.line_col(a).0, self.buf.line_col(b).0);
	    if b > a && self.buf.line_col(b).1 == 0 {
	        lb -= 1;                     // a selection that ends at the start of a line leaves that line alone
	    }
	    if (!down && la == 0) || (down && lb + 1 >= self.buf.len_lines()) {
	        return false;
	    }
	    let (first, last) = if down { (la, lb + 1) } else { (la - 1, lb) };
	    let (start, end) = (self.buf.line_to_char(first), self.buf.line_end(last));
	    if end - start > 1_000_000 {
	        return false;
	    }
	    let nl = self.buf.newline();                       // "\n" or "\r\n", as the file has it
	    let old = self.buf.slice_string(start, end);
	    let mut lines: Vec<&str> = old.split(nl).collect();
	    let moved = (self.buf.units(if down { lines[lines.len() - 1] } else { lines[0] }) + self.buf.units(nl)) as isize;
	    if down { lines.rotate_right(1) } else { lines.rotate_left(1) }
	    let (caret, anchor) = (self.caret as isize, self.anchor as isize);
	    self.replace_range(start, end, &lines.join(nl), EditKind::Other);
	    let d = if down { moved } else { -moved };
	    self.caret = (caret + d).max(0) as usize;          // the selection travels with its lines
	    self.anchor = (anchor + d).max(0) as usize;
	    true
	}
	
	// the text of the line in front of a position
	fn line_before(&self, idx: usize) -> String {
		let (line, col) = self.buf.line_col(idx);
		self.buf.line_slice(line, 0, col)
	}

	// Tab with no more than a part of a line selected: blanks up to the next stop
	fn insert_tab(&mut self) {
		let (a, b) = self.selection().unwrap_or((self.caret, self.caret));
		let (head, indent) = (self.line_before(a), self.indent);
		let step = indent.soft(head.chars().all(is_blank)).unwrap_or(indent.tabstop);
		if !indent.expandtab && step == indent.tabstop {
			return self.type_text("\t");
		}
		let to = (indent.width(&head) / step + 1) * step;
		// with tabs, the blanks in front of the caret become tabs where they can
		let keep = if indent.expandtab { &head } else { head.trim_end_matches(is_blank) };
		let from = a - (head.len() - keep.len());          // blanks are one byte and one char
		let kind = if from == b { EditKind::Typing } else { EditKind::Other };
		self.replace_range(from, b, &indent.blanks(indent.width(keep), to), kind);
	}

	// Backspace behind a blank goes back to the stop before it. False when only one char has to go.
	fn backspace_tab(&mut self) -> bool {
		if !self.buf.char_before(self.caret).is_some_and(is_blank) {
			return false;
		}
		let (head, indent) = (self.line_before(self.caret), self.indent);
		let Some(step) = indent.soft(head.chars().all(is_blank)) else { return false };
		let mut width = indent.width(&head);
		let to = (width - 1) / step * step;
		let mut keep = head.as_str();
		while width > to && keep.ends_with(is_blank) {
			let tab = keep.ends_with('\t');
			keep = &keep[..keep.len() - 1];
			width = if tab { indent.width(keep) } else { width - 1 };
		}
		let fill = " ".repeat(to.saturating_sub(width));    // a tab that was wider than the step
		let kind = if fill.is_empty() { EditKind::Backspace } else { EditKind::Other };
		self.replace_range(self.caret - (head.len() - keep.len()), self.caret, &fill, kind);
		true
	}

	// Tab over several lines indents them all, Shift+Tab dedents the selected lines (or the caret's line).
	// Selections over 1 MB are ignored.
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
		let new = shift_text(&old, dedent, self.indent);
		if new == old {
			return;
		}
		let had_selection = a != b;
		self.replace_range(start, end, &new, EditKind::Other);
		if had_selection {
			self.anchor = start;                     // the lines stay selected
		} else {
			self.caret = (a + self.buf.units(&new)).saturating_sub(self.buf.units(&old)).max(start);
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
	// only pairs whose two chars differ (a quote cannot tell opening from closing), only the same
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

	// Add text at the very end, no undo step and no dirty flag (the output buffer of `:diag`). The window follows
	// the end of the text while the caret is on it, like `tail -f`.
	pub fn append(&mut self, text: &str) {
		let n = self.buf.len_chars();
		let follow = self.caret >= n;
		self.buf.append(text);
		self.text_replaced();
		if follow {
			self.caret = self.buf.len_chars();
			self.anchor = self.caret;
			self.reveal = Some(Reveal::Minimal);
		}
	}

	// `:r !cmd`: put text in at the caret, as one undo step (line endings become the file's)
	pub fn insert(&mut self, text: &str) {
		self.paste(text);
	}

	// every line ending in the text becomes the one this file uses
	pub fn fit_newlines(&self, text: &str) -> String {
		let text = text.replace("\r\n", "\n").replace('\r', "\n");
		if self.buf.newline() == "\r\n" { text.replace('\n', "\r\n") } else { text }
	}

	fn paste(&mut self, text: &str) {
		let text = self.fit_newlines(text);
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
		if !word && self.backspace_tab() {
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
		// no copying more than ~100 MB (Ctrl+A, Ctrl+C on a huge file would build a giant String)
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

	// the word that the caret is in, or at an end of
	pub fn word_here(&self) -> String {
		let (line, col) = self.buf.line_col(self.word_start());
		self.buf.line_text(line).chars().skip(col).take_while(|c| is_word(*c)).collect()
	}

	// what has been typed of the word that starts at `start` (None: the caret is not in that word any more)
	fn comp_prefix(&self, start: usize, any: bool) -> Option<String> {
		(start <= self.caret).then(|| self.buf.slice_string(start, self.caret)).filter(|t| any || t.chars().all(is_word))
	}

	// Open the list for the word that starts at `start`; false when nothing in it matches what is typed.
	pub fn open_completion(&mut self, items: Vec<CompItem>, start: usize) -> bool {
		self.comp = Some(Completion { items, shown: Vec::new(), sel: 0, start, any: false, menu: false });
		self.comp_refresh();
		self.comp.is_some()
	}

	// The same in the command bar and the windows of plugins, for all that is typed from `start` to the caret.
	pub fn open_texts(&mut self, texts: Vec<String>, start: usize) {
		let items = texts.into_iter().map(|t| CompItem { lower: t.to_lowercase(), label: t.clone(), filter: t.clone(), insert: t, kind: ' ', ..CompItem::default() }).collect();
		self.comp = Some(Completion { items, shown: Vec::new(), sel: 0, start, any: true, menu: false });
		self.comp_refresh();
		// only one can be meant
		if self.comp.as_ref().is_some_and(|c| c.shown.len() == 1) {
			self.comp_accept();
		}
	}

	pub fn completing(&self) -> bool {
		self.comp.is_some()
	}

	// Open a list at the caret that is only there to pick from: `picked` gets the number of the entry.
	pub fn open_menu(&mut self, entries: impl Iterator<Item = (char, String)>) {
		let items: Vec<CompItem> = entries.map(|(kind, label)| CompItem { label, kind, ..CompItem::default() }).collect();
		self.picked = None;
		self.comp = (!items.is_empty()).then(|| Completion { shown: (0..items.len()).collect(), items, sel: 0, start: self.caret, any: false, menu: true });
	}

	pub fn close_completion(&mut self) -> bool {
		self.comp.take().is_some()
	}

	// the typing went on (or the caret moved): keep the items that still match, or close the list
	fn comp_refresh(&mut self) {
		let Some((start, any, menu)) = self.comp.as_ref().map(|c| (c.start, c.any, c.menu)) else { return };
		let usable = !menu && self.extra.is_empty() && self.caret == self.anchor && self.buf.rope().is_some();
		let Some(prefix) = usable.then(|| self.comp_prefix(start, any)).flatten() else {
			self.comp = None;
			return;
		};
		let low = prefix.to_lowercase();
		// an entry that replaces more than the word is compared with all of that too: "na for "name", @med for @media
		let mut wide: HashMap<usize, (String, String)> = HashMap::new();
		for item in self.comp.iter().flat_map(|c| &c.items) {
			if let Some((_, from)) = item.edit.as_ref().and_then(|e| e.range.map(|r| (e, r.0))) {
				wide.entry(from).or_insert_with(|| {
					let line = self.buf.line_col(self.caret).0;
					let text = self.buf.slice_string(self.buf.idx_from_lsp(line, from).min(self.caret), self.caret);
					(text.to_lowercase(), text)
				});
			}
		}
		if let Some(c) = &mut self.comp {
			let fits = |i: &CompItem| {
				let wide = i.edit.as_ref().and_then(|e| wide.get(&e.range?.0));
				(i.lower.starts_with(&low) || wide.is_some_and(|w| i.lower.starts_with(&w.0)))
					&& i.filter != prefix && wide.is_none_or(|w| i.filter != w.1)      // an exact match has nothing left to add
			};
			c.shown = (0..c.items.len()).filter(|&i| fits(&c.items[i])).take(MAX_SHOWN).collect();
			c.sel = 0;
			if c.shown.is_empty() {
				self.comp = None;
			}
		}
	}

	fn comp_accept(&mut self) {
		let Some(c) = self.comp.take() else { return };
		let Some(&i) = c.shown.get(c.sel) else { return };
		if c.menu {
			self.picked = Some(i);
			return;
		}
		if c.start > self.caret {
			return;
		}
		let item = &c.items[i];
		self.snippet = None;
		let (a, b, extra) = item.edit.as_ref().map_or((c.start, self.caret, Vec::new()), |e| self.comp_place(e, c.start));
		let insert = self.fit_lines(&item.insert, self.indent_before(a));
		self.buf.begin_step();
		let mut moved = 0;
		for (from, to, text) in extra.iter().rev() {      // the last first: the ones before it do not move
			self.replace_range(*from, *to, text, EditKind::Other);
			if *to <= a {
				moved += self.buf.units(text) as isize - (to - from) as isize;
			}
		}
		let (a, b) = ((a as isize + moved) as usize, (b as isize + moved) as usize);
		if item.snippet {
			self.insert_snippet(a, b, &insert);
		} else {
			self.replace_range(a, b, &insert, EditKind::Other);
			self.indent_closer();
		}
		self.buf.end_step();
	}

	// What an entry replaces, and its changes elsewhere in text order. What was typed since the server was asked moved
	// everything behind the caret on that line.
	fn comp_place(&self, e: &CompEdit, word: usize) -> (usize, usize, Vec<(usize, usize, String)>) {
		let typed = self.buf.lsp_position(self.caret).1 as isize - e.at.1 as isize;
		let idx = |(line, col): (usize, usize)| {
			let col = if line == e.at.0 && col >= e.at.1 { (col as isize + typed).max(0) as usize } else { col };
			self.buf.idx_from_lsp(line, col)
		};
		let (a, b) = match e.range {
			Some((a, b)) => (self.buf.idx_from_lsp(e.at.0, a).min(self.caret), idx((e.at.0, b)).max(self.caret)),
			None => (word, self.caret),
		};
		let mut extra: Vec<_> = e.extra.iter().map(|x| (idx(x.start), idx(x.end), self.fit_newlines(&x.text))).collect();
		extra.retain(|x| x.0 <= x.1 && (x.1 <= a || x.0 >= b));
		extra.sort_by_key(|x| (x.0, x.1));
		(a, b, extra)
	}

	// The text of an entry as this file has it: its line endings, and the lines after the first as far in as the line it
	// goes on, `base`. A tab in front of them is one level.
	fn fit_lines(&self, text: &str, base: usize) -> String {
		let lines = text.lines().enumerate().map(|(i, l)| {
			let rest = l.trim_start_matches(is_blank);
			if i == 0 || rest.is_empty() {
				return if i == 0 { l.to_owned() } else { String::new() };
			}
			let width: usize = l[..l.len() - rest.len()].chars().map(|c| if c == '\t' { self.indent.level() } else { 1 }).sum();
			self.indent.blanks(0, base + width) + rest
		});
		let end = if text.ends_with('\n') { self.buf.newline() } else { "" };
		lines.collect::<Vec<_>>().join(self.buf.newline()) + end
	}

	fn insert_snippet(&mut self, a: usize, b: usize, src: &str) {
		let (text, stops, fin) = parse_snippet(&if self.indent.expandtab { src.replace('\t', &" ".repeat(self.indent.level())) } else { src.to_owned() });
		self.replace_range(a, b, &text, EditKind::Other);
		let fin = a + fin.unwrap_or(text.chars().count());
		if stops.is_empty() {
			self.move_to(fin, false);
		} else {
			self.snippet = Some(Snippet { stops: stops.into_iter().map(|(x, y)| (a + x, a + y)).collect(), cur: 0, fin });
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
		self.want_x = None;
		self.reveal = Some(Reveal::Minimal);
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
	fn paint_completion(&self, out: &mut Vec<Paint>, at: (f32, f32), v: &View, window: &Window) {
		let Some(c) = &self.comp else { return };
		// a window of a plugin can be one line high: the list has all of the system's window, which can be small too
		let whole = View { area: Bounds { origin: Point::default(), size: window.viewport_size() }, ..v.clone() };
		let v = if self.boxed { &whole } else { v };
		let room = at.1.max(f32::from(v.area.bottom()) - at.1 - v.row_h) - 6.0;
		let fit = if self.boxed { (room / v.row_h) as usize } else { COMP_ROWS };
		let rows = c.shown.len().min(COMP_ROWS).min(fit.max(1));
		let first = (c.sel + 1).saturating_sub(rows);
		let [bg, selected, text] = self.popup_colors;
		let labels: Vec<ShapedLine> = (first..first + rows).map(|k| {
			let it = &c.items[c.shown[k]];
			let kind = if it.kind == ' ' { String::new() } else { format!("{} ", it.kind) };
			v.label(window, format!("{kind}{}", it.label).chars().take(if c.menu { MENU_WIDTH } else { COMP_WIDTH }).collect::<String>().replace(['\n', '\t'], " "), text)
		}).collect();
		let (w, h) = (widest(&labels) + 12.0, rows as f32 * v.row_h + 4.0);
		let typed = f32::from(v.label(window, self.buf.slice_string(c.start, self.caret), text).width);
		let (x, y) = v.place_box((at.0 - typed, at.1), w, h);
		out.push(rect(x - 1.0, y - 1.0, x + w + 1.0, y + h + 1.0, 3.0, text.opacity(0.5)));
		out.push(rect(x, y, x + w, y + h, 3.0, bg));
		for (r, label) in labels.into_iter().enumerate() {
			let top = y + 2.0 + r as f32 * v.row_h;
			if first + r == c.sel {
				out.push(rect(x + 1.0, top, x + w - 1.0, top + v.row_h, 2.0, selected));
			}
			out.push(v.text(label, x + 6.0, top));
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
	fn paint_diag_float(&self, out: &mut Vec<Paint>, here: Vec<&Diag>, waited: Duration, at: (f32, f32), v: &View, wake: &Wake, window: &Window) {
		let Some(colors) = self.diag_colors.filter(|_| self.diag_float && self.comp.is_none()) else { return };
		if here.is_empty() {
			return;
		}
		if waited < DIAG_DELAY {
			return wake.after(DIAG_DELAY - waited);
		}
		let cols = ((f32::from(v.area.size.width) / v.char_w) as usize).saturating_sub(6).clamp(20, 90);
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
		let [bg, _, text] = self.popup_colors;
		let lines: Vec<ShapedLine> = lines.into_iter().map(|l| v.label(window, l, text)).collect();
		let (w, h) = (widest(&lines) + 16.0, lines.len() as f32 * v.row_h + 4.0);
		let (x, y) = v.place_box(at, w, h);
		let bar = colors[(here[0].severity as usize).clamp(1, 4) - 1];
		out.push(rect(x - 1.0, y - 1.0, x + w + 1.0, y + h + 1.0, 3.0, bar));
		out.push(rect(x + 3.0, y, x + w, y + h, 3.0, bg));
		for (r, l) in lines.into_iter().enumerate() {
			out.push(v.text(l, x + 9.0, y + 2.0 + r as f32 * v.row_h));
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
	#[allow(dead_code)]      // the status bar no longer shows its message; kept for the tests and for later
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
			(self.caret, self.anchor) = (self.buf.normalize(all[i].0), self.buf.normalize(all[i].1));    // the one behind it may have taken the blanks it was in
			self.want_x = None;      // Up/Down do not remember the column with several cursors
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
				self.reveal = Some(Reveal::Minimal);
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
		self.want_x = None;
		self.reveal = Some(Reveal::Minimal);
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
		self.want_x = None;
		self.reveal = Some(Reveal::Minimal);
	}

	// lines are logical lines, so with wrapping on this is not the row above / below
	fn add_line_cursor(&mut self, down: bool) {
		let (line, col) = self.buf.line_col(self.caret);
		let target = if down { line + 1 } else { line.wrapping_sub(1) };
		if target >= self.buf.len_lines() {
			return;
		}
		let sub = self.line_breaks(line).partition_point(|&s| s <= col).saturating_sub(1);
		let breaks = self.line_breaks(target);
		let at = self.buf.idx_at(target, self.col_near(target, sub.min(breaks.len() - 1), &breaks, self.caret_x()));
		self.add_cursor(at);
	}

	pub fn undo(&mut self) {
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
		self.want_x = None;
		self.reveal = Some(Reveal::Minimal);
		self.changed = true;
		let steps = std::mem::take(&mut self.buf.replayed);
		if let (Some(s), Some(r)) = (&mut self.syntax, self.buf.rope()) {
			for (i, e) in steps.iter().enumerate() {
				let after = steps.get(i + 1).map_or(r, |next| &next.before);
				s.edited(after, syntax::pre(&e.before, e.a, e.b), e.added);
			}
		}
		self.rows_replaced();
	}

	// ---------------------------------------------------------------- moving

	fn move_to(&mut self, idx: usize, extend: bool) {
		let idx = self.buf.normalize(idx);
		self.caret = idx;
		if !extend {
			self.anchor = idx;
		}
		self.want_x = None;
		self.buf.break_group();
		self.reveal = Some(Reveal::Minimal);
	}

	// where the caret is in its drawn row, in pixels
	fn caret_x(&self) -> f32 {
		let (line, col) = self.buf.line_col(self.caret);
		match (&self.view, &self.widths.font) {
			(Some(v), Some((ts, ..))) => self.caret_row(line, col, v, ts).2 - v.text_x,
			_ => (col - self.line_breaks(line).into_iter().rev().find(|&s| s <= col).unwrap_or(0)) as f32,    // no frame yet: every char is 1 wide
		}
	}

	// the column of a drawn row that is nearest to such an x
	fn col_near(&self, line: usize, sub: usize, breaks: &[usize], x: f32) -> usize {
		match (&self.view, &self.widths.font) {
			(Some(v), Some((ts, ..))) => {
				let x = v.text_x + x;
				self.layout_vrow(ts, line, sub, breaks, &View { hx0: x, hx1: x, ..v.clone() }).col_at(x, sub + 1 == breaks.len())
			}
			_ => (breaks[sub] + x as usize).min(breaks.get(sub + 1).map_or(self.buf.line_len(line), |&next| next - 1)),
		}
	}

	// Up / Down / PageUp / PageDown. Remembers the place in the row across short lines.
	fn move_vertical(&mut self, delta: isize, extend: bool) {
		if self.wrap_on {
			return self.move_visual(delta, extend);
		}
		let want = self.want_x.unwrap_or_else(|| self.caret_x());
		let target = self.buf.line_col(self.caret).0 as isize + delta;
		let new = if target < 0 {
			0
		} else if target as usize >= self.buf.len_lines() {
			self.buf.len_chars()
		} else {
			let t = target as usize;
			self.buf.idx_at(t, self.col_near(t, 0, &[0], want))
		};
		self.move_to(new, extend);
		self.want_x = Some(want);
	}

	// Up / Down / PageUp / PageDown by drawn rows (wrapping on).
	fn move_visual(&mut self, delta: isize, extend: bool) {
		let (mut line, col) = self.buf.line_col(self.caret);
		let mut breaks = self.line_breaks(line);
		let mut sub = breaks.partition_point(|&s| s <= col).saturating_sub(1);
		let want = self.want_x.unwrap_or_else(|| self.caret_x());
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
		self.move_to(self.buf.idx_at(line, self.col_near(line, sub, &breaks, want)), extend);
		self.want_x = Some(want);
	}

	// Home / End: the start / end of the drawn row the caret is on; pressed again at that spot, the start / end
	// of the whole line (without wrap the two are the same).
	// End stops before a row's last char, like Up/Down do, so the caret is not drawn on the next row;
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

	fn handle_key(&mut self, key: &str, m: Modifiers) {
		let cmd = command(&m) && !m.alt;
		match key {
			"space" if m.control && !m.alt && !m.shift => {
				self.comp_request = Some(true);
				return;
			}
			"enter" if cmd && self.conceal => {      // in the tutor: follow the link at the caret (no newline)
				self.link_request = self.link_at(self.caret, true);
				return;
			}
			"d" if cmd => return self.add_next_occurrence(),
			"up" | "down" if m.control && m.alt => return self.add_line_cursor(key == "down"),
			"a" | "z" | "y" | "m" if cmd => {   // these act on the text as a whole
				self.extra.clear();
				self.snippet = None;
			}
			_ => {}
		}
		self.each(|e| e.key_one(key, m));
	}

	fn key_one(&mut self, key: &str, m: Modifiers) {
		let shift = m.shift;
		let word = m.control || m.alt;        // Ctrl+arrows (Alt+arrows on a Mac)
		let cmd = command(&m) && !m.alt;     // shortcuts; Ctrl+Alt is AltGr on some keyboards
		let (line, _) = self.buf.line_col(self.caret);
		let rows = self.page_rows as isize;

		match key {
			"left" => match self.selection() {
				Some((a, _)) if !shift && !word => self.move_to(a, false),
				_ => {
					let to = if word { self.buf.word_left(self.caret) } else { self.buf.prev_idx(self.caret) };
					self.move_to(to, shift);
				}
			},
			"right" => match self.selection() {
				Some((_, b)) if !shift && !word => self.move_to(b, false),
				_ => {
					let to = if word { self.buf.word_right(self.caret) } else { self.buf.next_idx(self.caret) };
					self.move_to(to, shift);
				}
			},
			"up" => self.move_vertical(-1, shift),
			"down" => self.move_vertical(1, shift),
			"pageup" => self.move_vertical(-rows, shift),
			"pagedown" => self.move_vertical(rows, shift),
			"home" => {
				let to = if m.control || m.platform { 0 } else { self.row_edge(line, false) };
				self.move_to(to, shift);
			}
			"end" => {
				let to = if m.control || m.platform { self.buf.len_chars() } else { self.row_edge(line, true) };
				self.move_to(to, shift);
			}
			"backspace" => self.backspace(word),
			"delete" => self.delete_forward(word),
			"enter" => self.insert_newline(),
			"tab" if shift && !cmd => self.shift_lines(true),
			"tab" if !cmd => match self.selection() {
				Some((a, b)) if self.buf.line_col(a).0 != self.buf.line_col(b).0 => self.shift_lines(false),
				_ => self.insert_tab(),
			},
			"a" if cmd => {
				self.anchor = 0;
				self.caret = self.buf.len_chars();
				self.want_x = None;
				self.buf.break_group();
			}
			"m" if cmd => { self.jump_to_partner(); }
			"z" if cmd && shift => self.redo(),
			"z" if cmd => self.undo(),
			"y" if cmd => self.redo(),
			_ => {}
		}
	}

	// Copy and cut hand their text back through `copied`, so this needs no window.
	pub fn handle_event(&mut self, ev: &Event, copied: &mut Option<String>) {
		// the completion list takes Up, Down, Enter and Tab while it is open
		if self.comp.is_some() {
			if let Event::Key(key, modifiers) = ev {
				if !modifiers.modified() {
					match key.as_str() {
						"up" | "down" => {
							if let Some(c) = &mut self.comp {
								let n = c.shown.len();
								c.sel = if key == "down" { (c.sel + 1) % n } else { (c.sel + n - 1) % n };
							}
							return;
						}
						"enter" | "tab" => return self.comp_accept(),
						_ => {}
					}
				}
			}
		}
		if self.comp.is_none() && self.snippet.is_some() {
			if let Event::Key(key, modifiers) = ev {
				if key == "tab" && (!modifiers.modified() || *modifiers == Modifiers::shift()) && self.snippet_tab(!modifiers.shift) {
					return;
				}
			}
		}
		self.handle_event_plain(ev, copied);
		match ev {
			Event::Text(t) => self.comp_text(t),
			Event::Key(..) | Event::Paste(_) | Event::Cut => self.comp_refresh(),
			_ => {}
		}
	}

	fn handle_event_plain(&mut self, ev: &Event, copied: &mut Option<String>) {
		match ev {
			Event::Text(t) => {
				let t: String = t.chars().filter(|c| !c.is_control()).collect();
				if !t.is_empty() {
					self.each(|e| e.type_typed(&t));
				}
			}
			Event::Paste(s) => {
				// as many lines as cursors (what Copy gives): one line each, else the whole text at every cursor
				let lines: Vec<&str> = s.lines().collect();
				if !self.extra.is_empty() && lines.len() == self.extra.len() + 1 {
					let mut it = lines.into_iter().rev();
					self.each(|e| e.paste(it.next().unwrap_or("")));
				} else {
					self.each(|e| e.paste(s));
				}
			}
			Event::Copy => {
				if let Some(s) = self.selected_text() {
					*copied = Some(s);
				}
			}
			Event::Cut => {
				if let Some(s) = self.selected_text() {
					*copied = Some(s);
					self.each(|e| { e.delete_selection(); });
				}
			}
			Event::Key(key, modifiers) => self.handle_key(key, *modifiers),
		}
	}

	// ---------------------------------------------------------------- layout

	// the first column of every drawn row of a line ([0] when not wrapping)
	fn line_breaks(&self, line: usize) -> Vec<usize> {
		if !self.wrap_on {
			return vec![0];
		}
		let mut v = Vec::new();
		wrap_rows(&self.buf.line_text(line), self.wrap_cols, &self.widths, |c| v.push(c));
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
	fn layout_vrow(&self, ts: &WindowTextSystem, line: usize, sub: usize, breaks: &[usize], v: &View) -> Row {
		let len = self.buf.line_len(line);
		let (first_col, last_col) = if self.wrap_on {
			(breaks[sub].min(len), breaks.get(sub + 1).copied().unwrap_or(len).min(len))
		} else if len > LONG_LINE {
			(self.col_in_line(line, v.hx0 - v.text_x).saturating_sub(LONG_MARGIN).min(len), (self.col_in_line(line, v.hx1 - v.text_x) + LONG_MARGIN).min(len))
		} else {
			(0, len)
		};
		let text = self.buf.line_slice(line, first_col, last_col);
		let (hide, styled) = self.link_marks(line, len, first_col, last_col);
		let marked = !hide.is_empty() || !styled.is_empty();
		let colored = if marked { None } else { self.syntax_job(line, first_col, len, &text, v) };
		let (drawn, mut runs) = match colored {
			Some(job) => job,
			None if marked => link_job(&text, &hide, &styled, v, self.link_color),
			None => {
				let run = syntax::run(&v.font, text.len(), v.color);
				(text.clone(), vec![run])
			}
		};
		if first_col == 0 && !marked {
			for &(_, from, to, color, _) in self.colors.iter().filter(|c| c.0 == line && !c.4) {
				runs = recolor(runs, &drawn, from, to, color);
			}
		}
		let x = if self.wrap_on || first_col == 0 { 0.0 } else { self.x_in_line(line, first_col) };
		let mut shaped = v.shape(ts, drawn.replace('\t', " "), &runs);
		if drawn.contains('\t') {
			self.widths.place_tabs(&mut shaped, &drawn, x);
		}
		Row { shaped, text, first_col, last_col, x: v.text_x + x, hide }
	}

	// ---- Where the chars of a line that is not wrapped are, from their widths alone. A long line is only laid out around the
	// ---- visible part, and this says where that part goes: scrolling by a pixel must move it by a pixel, in any font.

	// remember more marks of a line, until `enough` or the line ends
	fn add_marks(&self, line: usize, marks: &mut Vec<usize>, enough: impl Fn(&[usize]) -> bool) {
		if marks.is_empty() {
			marks.push(0);
		}
		let mut chars = self.widths.chars.borrow_mut();
		while marks.len() < MAX_MARKS && !enough(marks) {
			let from = (marks.len() - 1) * MARK;
			let (mut x, mut n) = (marks[marks.len() - 1], 0);
			for c in self.buf.line_slice(line, from, from + 64 * MARK).chars() {
				x = self.widths.after(&mut chars, x, c);
				n += 1;
				if n % MARK == 0 {
					marks.push(x);
				}
			}
			if n < 64 * MARK {
				return;
			}
		}
	}

	// x of a column, from the start of the line
	fn x_in_line(&self, line: usize, col: usize) -> f32 {
		let mut all = self.widths.marks.borrow_mut();
		let marks = all.entry(line).or_default();
		self.add_marks(line, marks, |m| m.len() > col / MARK);
		let k = (col / MARK).min(marks.len() - 1);
		let mut x = marks[k];
		if col >= MAX_MARKS * MARK {
			x += ((col - k * MARK) as f64 * x as f64 / (k * MARK) as f64) as usize;      // chars as wide as those before them, on average
		} else {
			let mut chars = self.widths.chars.borrow_mut();
			x = self.buf.line_slice(line, k * MARK, col).chars().fold(x, |x, c| self.widths.after(&mut chars, x, c));
		}
		(x as f64 / 1024.0) as f32
	}

	// the column at an x
	fn col_in_line(&self, line: usize, x: f32) -> usize {
		let x = (x.max(0.0) as f64 * 1024.0) as usize;
		let mut all = self.widths.marks.borrow_mut();
		let marks = all.entry(line).or_default();
		self.add_marks(line, marks, |m| m[m.len() - 1] > x);
		let k = marks.partition_point(|&m| m <= x).max(1) - 1;
		let (mut at, col) = (marks[k], k * MARK);
		if k + 1 >= MAX_MARKS {
			return col + ((x - at) as f64 * col as f64 / at.max(1) as f64) as usize;
		}
		let mut chars = self.widths.chars.borrow_mut();
		col + self.buf.line_slice(line, col, col + MARK).chars().take_while(|&c| {
			at = self.widths.after(&mut chars, at, c);
			at <= x
		}).count()
	}

	// (hidden, underlined) char ranges of the row that shows chars first_col..last_col of a line, counted from first_col.
	// Both empty unless concealing. The caret's line shows its markup while `reveal_caret_line` is set, but stays underlined.
	fn link_marks(&self, line: usize, len: usize, first_col: usize, last_col: usize) -> (Vec<std::ops::Range<usize>>, Vec<std::ops::Range<usize>>) {
		if !self.conceal || len > LONG_LINE {
			return (Vec::new(), Vec::new());
		}
		let s = links::scan(&self.buf.line_text(line));
		let clip = |v: Vec<std::ops::Range<usize>>| -> Vec<std::ops::Range<usize>> {
			v.into_iter().map(|r| r.start.max(first_col)..r.end.min(last_col)).filter(|r| r.start < r.end)
				.map(|r| r.start - first_col..r.end - first_col).collect()
		};
		let styled = clip(s.links.iter().map(|l| l.whole.clone()).collect());
		let revealed = self.reveal_caret_line && self.buf.line_col(self.caret).0 == line;
		(if revealed { Vec::new() } else { clip(s.hidden()) }, styled)
	}

	// The target of the link at a char position (None unless concealing, which only the tutor does).
	// `whole`: anywhere in `[label](target)`, as when the caret was moved there with the keys; otherwise only on the
	// visible label, as for a click.
	pub fn link_at(&self, idx: usize, whole: bool) -> Option<String> {
		if !self.conceal {
			return None;
		}
		let (line, col) = self.buf.line_col(idx);
		links::link_at(&self.buf.line_text(line), col, whole)
	}

	// the colored runs of a laid out row, when syntax highlighting has colors for it
	fn syntax_job(&self, line: usize, first_col: usize, len: usize, text: &str, v: &View) -> Option<(String, Vec<TextRun>)> {
		let pal = self.syntax_palette.as_ref()?;
		let hl = self.syntax.as_ref()?.hl();
		if hl.groups.is_empty() || len > LONG_LINE {
			return None;
		}
		let base = self.buf.rope()?.line_to_byte(line) + if first_col > 0 { self.buf.line_slice(line, 0, first_col).len() } else { 0 };
		syntax::job(text, base, hl, &v.font, v.color, pal)
	}

	// char index under a screen position
	fn hit(&self, pos: Point<Pixels>, v: &View, window: &Window) -> usize {
		// in f64: f32 is too coarse for millions of lines
		let y = f32::from(pos.y - v.area.top()) as f64 + self.scroll.y - v.pad as f64;
		let vrow = if y <= 0.0 { 0 } else { ((y / v.row_h as f64) as usize).min(self.total_rows() - 1) };
		let (line, sub) = self.row_to_line(vrow);
		let breaks = self.line_breaks(line);
		let sub = sub.min(breaks.len() - 1);
		let row = self.layout_vrow(window.text_system(), line, sub, &breaks, v);
		let x = f32::from(pos.x - v.area.left()) + self.scroll.x as f32;
		self.buf.normalize(self.buf.idx_at(line, row.col_at(x, sub + 1 == breaks.len())))
	}

	// ---------------------------------------------------------------- wrapping

	fn count_rows(buf: &Buffer, line: usize, cols: usize, widths: &Widths) -> u32 {
		let mut n = 0;
		wrap_rows(&buf.line_text(line), cols, widths, |_| n += 1);
		n
	}

	// count the rows of every line again (the text was replaced, or the window or the font changed)
	fn rebuild_rows(&mut self, cols: usize) {
		self.wrap.rows = self.buf.lines_from(0).map(|(_, text)| {
			let mut n = 0;
			wrap_rows(&text, cols, &self.widths, |_| n += 1);
			n
		}).collect();
		self.wrap.cols = cols;
		self.wrap.valid = true;
		self.wrap.rebuild_prefix();
	}

	// ---------------------------------------------------------------- the widget

	// Lays the editor out in `area` and returns what to draw, in painting order. It draws nothing itself: view.rs paints
	// the list, and the tests read it. Input arrives before this through handle_event and the mouse functions below.
	// `now` is the time of this frame, `focused` whether the keyboard is ours.
	pub fn show(&mut self, area: Bounds<Pixels>, st: &EditorStyle, highlight: Option<&Regex>, focused: bool, now: Instant, wake: &Wake, window: &Window) -> Vec<Paint> {
		self.pairs.clone_from(&st.pairs);
		let mut v = self.prepare_view(area, st, window);
		// the pointer is held outside the window: go on selecting and scrolling
		if let Some(Drag::Text { at, moved: true, .. }) = self.drag && !area.contains(&at) && self.view.is_some() {
			self.drag_to(at, window);
			wake.after(DRAG_SCROLL);
		}
		self.scroll_to_caret(&mut v, st.scrolloff, window);
		self.view = Some(v.clone());
		let rows = self.visible_rows(&v, wake, window);
		let f = Frame { st, x: f32::from(area.left()) - self.scroll.x as f32, scroll_y: self.scroll.y, rows, v };

		// from the bottom to the top
		let mut out = vec![Paint::Quad(fill(area, st.background))];
		self.paint_caret_line(&f, &mut out);
		self.paint_backgrounds(&f, window, &mut out);
		self.paint_selections(&f, &mut out);
		out.extend(f.rows.iter().map(|vr| f.v.text(vr.row.shaped.clone(), f.x + vr.row.x, f.y(vr))));
		if let Some(re) = highlight {
			self.paint_matches(&f, re, wake, &mut out);
		}
		self.paint_found(&f, &mut out);
		self.paint_diagnostics(&f, &mut out);
		let caret_at = self.paint_carets(&f, focused, window, &mut out);
		self.paint_gutter(&f, window, &mut out);
		if !st.one_line {
			for b in self.bars(&f.v).into_iter().flatten() {
				let held = matches!(self.drag, Some(Drag::Bar { vertical, .. }) if vertical == b.vertical);
				out.push(Paint::Quad(fill(b.thumb, st.font.opacity(if held { 0.55 } else { 0.3 })).corner_radii(px(BAR / 2.0 - 2.0))));
			}
		}
		self.paint_popups(&f.v, caret_at, focused, now, wake, window, &mut out);
		if self.buf.scanning() {
			wake.after(Duration::from_millis(100));   // the line count is still growing
		}
		out
	}

	// Where everything goes, but for the scrolling. When the window, the font or the text has changed, the rows and widths are measured again.
	fn prepare_view(&mut self, area: Bounds<Pixels>, st: &EditorStyle, window: &Window) -> View {
		let pad = if self.boxed { 0.0 } else if st.one_line { 2.0 } else { TOP_PAD };
		let n_lines = self.buf.len_lines();
		let mut v = View::new(st, window, area, pad);
		if st.line_numbers {
			v.text_x = n_lines.to_string().len().max(2) as f32 * v.char_w + 12.0;
		}
		self.page_rows = ((f32::from(area.size.height) / v.row_h) as usize).saturating_sub(1).max(1);

		// a large file never wraps
		let wrap_on = st.wrap && !self.buf.large();
		if wrap_on != self.wrap_on {
			self.wrap_on = wrap_on;
			self.wrap.valid = false;
			self.want_x = None;
			self.reveal = Some(Reveal::Center);    // the same text is somewhere else now
		}
		let font_id = window.text_system().resolve_font(&v.font);
		if !self.widths.is_for(font_id, v.font_px, self.indent.tabstop) {
			self.widths = Widths::new(window.text_system(), font_id, v.font_px, self.indent.tabstop);
			self.wrap.valid = false;
			(self.want_x, self.widest) = (None, None);
		}
		if self.wrap_on {
			let cols = ((f32::from(area.size.width) - v.text_x - WRAP_RIGHT_PAD) / v.char_w).floor().max(1.0) as usize;
			if cols != self.wrap.cols || !self.wrap.valid || self.wrap.rows.len() != n_lines {
				self.rebuild_rows(cols);
			}
			self.wrap_cols = cols;
		} else if self.widest.is_none() {
			self.widest = Some(self.buf.longest_line().map_or(0.0, |l| self.x_in_line(l, self.buf.line_len(l))));     // most chars, so about the widest
		}
		v
	}

	// Scrolls the caret into view when something has asked for that (the gutter covers the left of the window), and stays inside the text.
	fn scroll_to_caret(&mut self, v: &mut View, scrolloff: usize, window: &Window) {
		if scrolloff != self.scrolloff {
			self.scrolloff = scrolloff;
			self.reveal = self.reveal.or(Some(Reveal::Minimal));
		}
		let (width, height) = (f32::from(v.area.size.width), f32::from(v.area.size.height));
		let (char_w, row_h) = (v.char_w, v.row_h);
		// Half a window at most: then the caret stays in the middle, as in Neovim. Not while the button is held, or the text
		// would move away under the pointer and get selected.
		let held = matches!(self.drag, Some(Drag::Text { .. }));
		let margin = if held { 0.0 } else { (scrolloff as f32 * row_h).min((height - row_h) / 2.0).max(0.0) as f64 };
		let reveal = self.reveal.take();
		for _ in 0..2 {                 // twice: the first time, x in a very long line comes from the widths alone
			let (cline, ccol) = self.buf.line_col(self.caret);
			let (crow, row, x) = self.caret_row(cline, ccol, v, window.text_system());
			if !self.wrap_on {
				self.widest = Some(self.widest.unwrap_or(0.0).max(crow.right().max(x) - v.text_x));
			}
			if let Some(r) = reveal {
				let y = v.pad as f64 + row as f64 * row_h as f64;
				let (y0, y1) = (if row == 0 { 0.0 } else { y }, y + row_h as f64);
				if r == Reveal::Center {
					self.scroll.y = y + (row_h - height) as f64 / 2.0;
				} else if y0 - margin < self.scroll.y {
					self.scroll.y = y0 - margin;
				} else if y1 + margin > self.scroll.y + height as f64 {
					self.scroll.y = y1 + margin - height as f64;
				}
				let (x0, x1) = ((x - v.text_x - char_w) as f64, (x + 3.0 * char_w) as f64);
				if x0 < self.scroll.x {
					self.scroll.x = x0;
				} else if x1 > self.scroll.x + width as f64 {
					self.scroll.x = x1 - width as f64;
				}
			}
			let max = self.scroll_max(v);
			self.scroll = point(self.scroll.x.clamp(0.0, max.x), self.scroll.y.clamp(0.0, max.y));
			(v.hx0, v.hx1) = (self.scroll.x as f32, self.scroll.x as f32 + width);
		}
	}

	// the drawn rows on the screen
	fn visible_rows(&mut self, v: &View, wake: &Wake, window: &Window) -> Vec<VRow> {
		let n_rows = self.total_rows();
		let (y0, row_h) = (self.scroll.y - v.pad as f64, v.row_h as f64);
		let first = ((y0 / row_h).floor().max(0.0) as usize).min(n_rows);
		let last = (((self.scroll.y + f32::from(v.area.size.height) as f64 - v.pad as f64) / row_h).ceil().max(0.0) as usize).min(n_rows);
		self.update_highlight(first, last, wake);
		let mut rows: Vec<VRow> = Vec::new();
		let mut breaks = Vec::new();          // of the line of the previous row
		for vrow in first..last {
			let (line, sub) = self.row_to_line(vrow);
			if rows.last().is_none_or(|r| r.line != line) {
				breaks = self.line_breaks(line);
			}
			let sub = sub.min(breaks.len() - 1);
			rows.push(VRow { vrow, line, sub, last: sub + 1 == breaks.len(), row: self.layout_vrow(window.text_system(), line, sub, &breaks, v) });
		}
		if !self.wrap_on {
			self.widest = Some(rows.iter().fold(self.widest.unwrap_or(0.0), |w, vr| w.max(vr.row.right() - v.text_x)));
		}
		rows
	}

	// the caret's line, on all its rows, and then the bracket at the caret and its partner
	fn paint_caret_line(&self, f: &Frame, out: &mut Vec<Paint>) {
		if let Some(color) = self.cursorline {
			let line = self.buf.line_col(self.caret).0;
			let all = (f32::from(f.v.area.left()), f32::from(f.v.area.left()) + f32::from(f.v.area.size.width));
			out.extend(f.rows.iter().filter(|vr| vr.line == line).map(|vr| f.block(vr, all, 0.0, color)));
		}
		if let (Some(color), Some((a, b))) = (self.match_color, self.bracket_match()) {
			for idx in [a, b] {
				let (line, col) = self.buf.line_col(idx);
				if let Some(vr) = f.rows.iter().find(|vr| vr.line == line && col >= vr.row.first_col && col < vr.row.last_col) {
					out.push(f.block(vr, f.span(vr, col, col + 1), 2.0, color));
				}
			}
		}
	}

	// The parts of lines with a color behind them (w:color, w:put). They end at whole pixels of the screen, or the
	// background would shine through between two of them.
	fn paint_backgrounds(&self, f: &Frame, window: &Window, out: &mut Vec<Paint>) {
		let scale = window.scale_factor();
		let whole = |at: f32| (at * scale).round() / scale;
		for vr in f.rows.iter().filter(|vr| vr.row.first_col == 0) {
			let text = &vr.row.text;
			let col = |byte: usize| text.char_indices().take_while(|c| c.0 < byte).count();
			for &(_, from, to, color, _) in self.colors.iter().filter(|c| c.0 == vr.line && c.4) {
				let (x0, x1) = f.span(vr, col(from), col(to));
				if x0 < x1 {
					out.push(rect(whole(x0), whole(f.y(vr)), whole(x1), whole(f.y(vr) + f.v.row_h), 0.0, color));
				}
			}
		}
	}

	// what is selected, of every cursor
	fn paint_selections(&self, f: &Frame, out: &mut Vec<Paint>) {
		let n_lines = self.buf.len_lines();
		for &(c, a) in self.extra.iter().chain(&[(self.caret, self.anchor)]).filter(|(c, a)| c != a) {
			let (a, b) = (c.min(a), c.max(a));
			for vr in &f.rows {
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
				if ca > cb || (ca == cb && !eol) {
					continue;
				}
				let (x0, x1) = f.span(vr, ca, cb);
				out.push(f.block(vr, (x0, if eol { x1 + f.v.char_w * 0.5 } else { x1 }), 0.0, f.st.selection));
			}
		}
	}

	// Search matches, translucent over the text. When wrapping, matches are found in the whole line and cut to each row, so
	// one that crosses a break is painted on both rows.
	fn paint_matches(&mut self, f: &Frame, re: &Regex, wake: &Wake, out: &mut Vec<Paint>) {
		let near = f.st.search_count.map(|n| self.near_on(&f.rows, re, n, f.st.search_forward, wake));
		let mut found = Vec::new();
		let mut of_line = (usize::MAX, Vec::new());     // the matches of the line the previous row belongs to
		for vr in &f.rows {
			let (line, row) = (vr.line, &vr.row);
			let spans = if let Some(near) = &near {
				near.iter().filter(|m| m.0 == line).map(|&(_, a, b)| (a, b - a)).collect()
			} else if self.wrap_on && self.buf.line_len(line) <= WRAP_MATCH_MAX {
				if of_line.0 != line {
					of_line = (line, match_spans(re, &self.buf.line_text(line), 0));
				}
				of_line.1.clone()
			} else {
				match_spans(re, &row.text, row.first_col)
			};
			for (start, len) in spans {
				let (a, b) = (start.max(row.first_col), (start + len).min(row.last_col));
				if a < b {
					found.push(f.block(vr, f.span(vr, a, b), 2.0, f.st.search.opacity(0.45)));
				}
			}
			if found.len() >= MAX_HIGHLIGHTS {
				break;
			}
		}
		found.truncate(MAX_HIGHLIGHTS);
		out.append(&mut found);
	}

	// where an incremental search is: the caret is in the command bar meanwhile
	fn paint_found(&self, f: &Frame, out: &mut Vec<Paint>) {
		let Some((a, b)) = f.st.found else { return };
		let ((line, a), b) = (self.buf.line_col(a), self.buf.line_col(b).1);
		for vr in f.rows.iter().filter(|vr| vr.line == line) {
			let (a, b) = (a.max(vr.row.first_col), b.min(vr.row.last_col));
			if a < b {
				let (x0, x1) = f.span(vr, a, b);
				let area = Bounds::from_corners(point(px(x0), px(f.y(vr))), point(px(x1), px(f.y(vr) + f.v.row_h)));
				out.push(Paint::Quad(outline(area, f.st.search, BorderStyle::Solid).corner_radii(px(2.0))));
			}
		}
	}

	// a line under the range of each problem, in the color of its severity
	fn paint_diagnostics(&self, f: &Frame, out: &mut Vec<Paint>) {
		let Some(colors) = self.diag_colors else { return };
		for vr in &f.rows {
			let first = self.diagnostics.partition_point(|d| d.line < vr.line);
			for d in self.diagnostics[first..].iter().take_while(|d| d.line == vr.line) {
				let end = if d.to == d.from { d.from + 1 } else { d.to };
				let (a, b) = (d.from.max(vr.row.first_col), end.min(vr.row.last_col + usize::from(vr.last)));
				if a < b {
					let (x0, x1) = f.span(vr, a, b);
					let y = f.y(vr) + f.v.row_h;
					out.push(rect(x0, y - 2.0, x1.max(x0 + 2.0), y, 0.0, colors[(d.severity as usize).clamp(1, 4) - 1]));
				}
			}
		}
	}

	// All of them, and at the main one what an input method is composing: it is not in the text until it is done. Returns
	// where the main one is.
	fn paint_carets(&mut self, f: &Frame, focused: bool, window: &Window, out: &mut Vec<Paint>) -> (f32, f32) {
		let (v, st) = (&f.v, f.st);
		let place = |caret: usize| {
			let (line, col) = self.buf.line_col(caret);
			let (row, r, x) = self.caret_row(line, col, v, window.text_system());
			(f.x + x, f.row_y(r), f.x + row.x_of(col + 1, v))
		};
		let carets: Vec<_> = std::iter::once(self.caret).chain(self.extra.iter().map(|e| e.0)).map(place).collect();
		let (cx, cy, _) = carets[0];
		if focused {
			for (x, y, next) in carets {
				if st.block_caret {
					let w = if next > x { next - x } else { v.char_w };    // end of line: no glyph, use a space
					out.push(rect(x, y, x + w, y + v.row_h, 0.0, st.caret.opacity(0.5)));
				} else {
					out.push(rect(x, y, x + 1.5, y + v.row_h, 0.0, st.caret));
				}
			}
		}
		self.caret_bounds = Bounds::new(point(px(cx), px(cy)), size(px(v.char_w), px(v.row_h)));
		if focused && !self.composing.is_empty() {
			let mut run = syntax::run(&v.font, self.composing.len(), st.font);
			run.underline = Some(UnderlineStyle { thickness: px(1.0), color: Some(st.font.into()), wavy: false });
			let line = v.shape(window.text_system(), self.composing.clone(), &[run]);
			out.push(rect(cx, cy, cx + f32::from(line.width()), cy + v.row_h, 0.0, st.background));
			out.push(v.text(line, cx, cy));
		}
		(cx, cy)
	}

	// Line numbers: drawn over the text, and they stay in place when scrolling sideways (a wrapped line is numbered on its first row).
	fn paint_gutter(&self, f: &Frame, window: &Window, out: &mut Vec<Paint>) {
		let (left, top) = (f32::from(f.v.area.left()), f32::from(f.v.area.top()));
		out.push(rect(left, top, left + f.v.text_x, top + f32::from(f.v.area.size.height), 0.0, f.st.background));
		if !f.st.line_numbers {
			return;
		}
		let caret_line = self.buf.line_col(self.caret).0;
		for vr in f.rows.iter().filter(|vr| vr.sub == 0) {
			if let Some(n) = gutter_label(vr.line, caret_line, self.relative, self.relative_range) {
				let label = f.v.label(window, n.to_string(), f.st.font.opacity(0.5));
				let x = left + f.v.text_x - 6.0 - f32::from(label.width);
				out.push(f.v.text(label, x, f.y(vr)));
			}
		}
	}

	// the completion list, and the message of the problem under the mouse or at the caret
	fn paint_popups(&mut self, v: &View, caret_at: (f32, f32), focused: bool, now: Instant, wake: &Wake, window: &Window, out: &mut Vec<Paint>) {
		if (self.caret, self.anchor) != self.still_pos || self.changed || self.still_since.is_none() {
			(self.still_since, self.still_pos) = (Some(now), (self.caret, self.anchor));   // moved from outside too (a jump)
		}
		// a problem under the mouse (the box opens after the mouse has rested on it)
		let hover_at = self.hover_pos.filter(|p| self.diag_float && !self.diagnostics.is_empty() && self.drag.is_none() && v.area.contains(p) && f32::from(p.x) >= f32::from(v.area.left()) + v.text_x)
			.map(|p| (p, self.hit(p, v, window))).filter(|&(_, i)| !self.diags_at(i, false).is_empty());
		if self.hover_idx != hover_at.map(|h| h.1) || self.hover_since.is_none() {
			(self.hover_idx, self.hover_since) = (hover_at.map(|h| h.1), Some(now));
		}

		// the list is gone when the editor lost the keyboard or the caret left the word (a click, for one)
		self.popup.clear();
		if let Some((start, any, menu)) = self.comp.as_ref().map(|c| (c.start, c.any, c.menu)) {
			let left = if menu { self.caret != start } else { self.comp_prefix(start, any).is_none() || !self.extra.is_empty() || self.caret != self.anchor };
			if !focused || left {
				self.comp = None;
			} else {
				let mut list = Vec::new();
				self.paint_completion(&mut list, caret_at, v, window);
				if v.one_line || self.boxed { self.popup = list } else { out.extend(list) }
			}
		}
		let waited = |since: Option<Instant>| now.saturating_duration_since(since.unwrap_or(now));
		if let Some((p, i)) = hover_at {
			self.paint_diag_float(out, self.diags_at(i, false), waited(self.hover_since), (f32::from(p.x), f32::from(p.y) - v.row_h / 2.0), v, wake, window);
		} else if focused && self.caret == self.anchor {
			self.paint_diag_float(out, self.diags_at_caret(), waited(self.still_since), caret_at, v, wake, window);
		}
	}

	// the matches to paint when only `n` of them are, as (line, columns): those on the lines of `rows`
	fn near_on(&mut self, rows: &[VRow], re: &Regex, n: usize, forward: bool, wake: &Wake) -> Vec<(usize, usize, usize)> {
		let (Some(first), Some(last)) = (rows.first(), rows.last()) else { return Vec::new() };
		let near = &mut self.near;
		let key = (re.as_str().to_owned(), self.caret, n, forward, near.text);
		if let Some((of, rx)) = &near.job {
			match rx.try_recv() {
				Err(TryRecvError::Empty) => {}
				done => {
					if of.4 == near.text && let Ok(matches) = done {
						(near.key, near.matches) = (of.clone(), matches);
					}
					near.job = None;
				}
			}
		}
		if near.key.0 != key.0 {
			near.matches.clear();            // of another pattern
			near.key = NearKey::default();
			near.key.0.clone_from(&key.0);
		}
		if near.key != key && near.job.is_none() {
			let (tx, rx) = mpsc::channel();
			let (snap, re, wake, caret) = (self.buf.snapshot(), re.clone(), wake.clone(), self.caret);
			near.job = Some((key, rx));
			std::thread::spawn(move || {
				let _ = tx.send(snap.matches_near(&re, caret, forward, n));
				wake.now();
			});
		}
		let (top, end) = (self.buf.line_to_char(first.line), self.buf.line_end(last.line));
		self.near.matches.iter().filter(|m| m.1 > top && m.0 < end).map(|&(a, b)| {
			let (line, col) = self.buf.line_col(a);
			(line, col, self.buf.line_col(b).1)
		}).collect()
	}

	// the drawn row a caret position is on: its layout, its index among all drawn rows, and x relative to the content origin
	fn caret_row(&self, line: usize, col: usize, v: &View, ts: &WindowTextSystem) -> (Row, usize, f32) {
		let breaks = self.line_breaks(line);
		let sub = breaks.partition_point(|&s| s <= col).saturating_sub(1);   // at a row boundary the caret belongs to the next row
		let row = self.layout_vrow(ts, line, sub, &breaks, v);
		let laid_out = (row.first_col..=row.last_col).contains(&col);     // not when a long line is scrolled away from the caret
		let x = if laid_out { row.x_of(col, v) } else { v.text_x + self.x_in_line(line, col) };
		(row, self.line_to_row(line) + sub, x)
	}

	// ---------------------------------------------------------------- scrolling

	// how far the window can be scrolled
	fn scroll_max(&self, v: &View) -> Point<f64> {
		let (w, h) = (f32::from(v.area.size.width) as f64, f32::from(v.area.size.height) as f64);
		let content_w = if self.wrap_on { w } else { (v.text_x + self.widest.unwrap_or(0.0)) as f64 + if self.boxed && !v.one_line { 0.0 } else { 4.0 * v.char_w as f64 + 5.0 } };
		let content_h = 2.0 * v.pad as f64 + self.total_rows() as f64 * v.row_h as f64;
		point((content_w - w).max(0.0), (content_h - h).max(0.0))
	}

	// the wheel: the text moves by this many pixels
	pub fn scroll_by(&mut self, dx: f32, dy: f32) {
		let Some(v) = &self.view else { return };
		let max = self.scroll_max(v);
		self.scroll = point((self.scroll.x - dx as f64).clamp(0.0, max.x), (self.scroll.y - dy as f64).clamp(0.0, max.y));
		self.reveal = None;
	}

	// the scroll bars that are needed: vertical, horizontal
	fn bars(&self, v: &View) -> [Option<ScrollBar>; 2] {
		let max = self.scroll_max(v);
		let bar = |vertical: bool| {
			let (start, len, pos, max) = if vertical {
				(f32::from(v.area.top()), f32::from(v.area.size.height), self.scroll.y, max.y)
			} else {
				(f32::from(v.area.left()) + v.text_x, f32::from(v.area.size.width) - v.text_x - BAR, self.scroll.x, max.x)
			};
			if max <= 0.0 || len < BAR_MIN {
				return None;
			}
			let thumb = ((len as f64 * len as f64 / (len as f64 + max)) as f32).clamp(BAR_MIN, len);
			let at = start + ((pos / max) * (len - thumb) as f64) as f32;
			let (r, b) = (f32::from(v.area.right()), f32::from(v.area.bottom()));
			let along = |a: f32, l: f32, inset: f32| if vertical {
				Bounds::new(point(px(r - BAR + inset), px(a)), size(px(BAR - 2.0 * inset), px(l)))
			} else {
				Bounds::new(point(px(a), px(b - BAR + inset)), size(px(l), px(BAR - 2.0 * inset)))
			};
			Some(ScrollBar { vertical, track: along(start, len, 0.0), thumb: along(at, thumb, 2.0), start, room: len - thumb, max })
		};
		[bar(true), bar(false)]
	}

	// put the thumb of a bar where the pointer is, `grab` pixels after its start
	fn drag_bar(&mut self, p: Point<Pixels>, vertical: bool, grab: f32) {
		let Some(b) = self.view.as_ref().and_then(|v| self.bars(v)[usize::from(!vertical)].clone()) else { return };
		let at = f32::from(if vertical { p.y } else { p.x }) - grab - b.start;
		let to = (at / b.room.max(1.0)).clamp(0.0, 1.0) as f64 * b.max;
		if vertical { self.scroll.y = to } else { self.scroll.x = to }
		self.reveal = None;
	}

	// ---------------------------------------------------------------- mouse

	// the left button went down at `p`: is that a scroll bar? Then it is held from now on
	pub fn grab_bar(&mut self, p: Point<Pixels>) -> bool {
		let Some(v) = self.view.clone().filter(|v| !v.one_line) else { return false };
		let Some(b) = self.bars(&v).into_iter().flatten().find(|b| b.track.contains(&p)) else { return false };
		let along = |q: Point<Pixels>| f32::from(if b.vertical { q.y } else { q.x });
		let len = f32::from(if b.vertical { b.thumb.size.height } else { b.thumb.size.width });
		let on = along(p) - along(b.thumb.origin);
		let grab = if (0.0..=len).contains(&on) { on } else { len / 2.0 };   // beside the thumb: it jumps there
		self.drag = Some(Drag::Bar { vertical: b.vertical, grab });
		self.drag_bar(p, b.vertical, grab);
		true
	}

	// the line and the column (in bytes) at a point, both from 1; None below the last line
	pub fn place_at(&self, p: Point<Pixels>, window: &Window) -> Option<(usize, usize)> {
		let v = self.view.as_ref()?;
		let y = f32::from(p.y - v.area.top()) as f64 + self.scroll.y - v.pad as f64;
		if y < 0.0 || y >= self.total_rows() as f64 * v.row_h as f64 {
			return None;
		}
		self.nearest_place(p, window)
	}

	// the same, but also for a pointer that is outside of the text
	pub fn nearest_place(&self, p: Point<Pixels>, window: &Window) -> Option<(usize, usize)> {
		let (line, col) = self.buf.line_col(self.hit(p, self.view.as_ref()?, window));
		Some((line + 1, self.buf.line_slice(line, 0, col).len() + 1))
	}

	// The left button went down at `p`: move the caret, select a word or a line, add a cursor, or grab a scroll bar.
	pub fn mouse_down(&mut self, p: Point<Pixels>, clicks: usize, m: Modifiers, window: &Window) {
		if self.grab_bar(p) {
			return;
		}
		let Some(v) = self.view.clone() else { return };
		if clicks < 2 {
			self.clicked = None;
		}
		let idx = match self.clicked {
			Some(caret) => self.buf.normalize(caret),       // the text under the pointer is not what was clicked first
			None => self.hit(p, &v, window),
		};
		if m.alt && clicks == 1 {
			return self.add_cursor(idx);
		}
		self.extra.clear();
		match clicks {
			0 | 1 => {
				self.move_to(idx, m.shift);
				self.drag = Some(Drag::Text { from: p, at: p, moved: false });
			}
			2 => {
				if let Some(target) = self.link_at(idx, false) {
					self.link_request = Some(target);      // like Neovim's double click: follow it
					self.move_to(idx, false);
				} else {
					(self.anchor, self.caret) = self.buf.word_range(idx);
					self.reveal = Some(Reveal::Minimal);
				}
			}
			_ => {
				let line = self.buf.char_to_line(idx);
				self.anchor = self.buf.line_to_char(line);
				self.caret = if line + 1 < self.buf.len_lines() { self.buf.line_to_char(line + 1) } else { self.buf.len_chars() };
				self.reveal = Some(Reveal::Minimal);
			}
		}
	}

	// The pointer moved, with the left button down or not. True when that changed something on the screen.
	pub fn mouse_move(&mut self, p: Point<Pixels>, pressed: bool, window: &Window) -> bool {
		if !pressed {
			self.drag = None;      // the button came up outside the window
		}
		match self.drag {
			Some(Drag::Bar { vertical, grab }) => self.drag_bar(p, vertical, grab),
			Some(Drag::Text { from, at: _, moved }) => {
				let far = (f32::from(p.x - from.x).abs()).max(f32::from(p.y - from.y).abs()) > DRAG_START;
				self.drag = Some(Drag::Text { from, at: p, moved: moved || far });
				if !(moved || far) {
					return false;       // a hand that shakes while it clicks selects nothing
				}
				self.drag_to(p, window);
			}
			None => {
				let changed = self.diag_float && !self.diagnostics.is_empty();
				self.hover_pos = Some(p);
				return changed;
			}
		}
		true
	}

	pub fn mouse_up(&mut self) {
		if matches!(self.drag.take(), Some(Drag::Text { .. })) && self.scrolloff > 0 {
			self.reveal = Some(Reveal::Minimal);
			self.clicked = Some(self.caret);
		}
	}

	// the end of the selection follows the pointer; the window scrolls while it is outside
	fn drag_to(&mut self, p: Point<Pixels>, window: &Window) {
		let Some(v) = self.view.clone() else { return };
		self.caret = self.hit(p, &v, window);
		self.want_x = None;
		self.reveal = Some(Reveal::Minimal);
	}
}

#[cfg(test)]
mod link_tests {
	use super::*;

	const T: &str = "ab [cd](*x*) ef";     // hidden: the [ (3) and the ](*x*) (6..12)

	fn ed(text: &str) -> Editor {
		let mut e = Editor::new();
		e.load(Buffer::from_text(text));
		e.conceal = true;
		e
	}

	#[test]
	fn hidden_chars_take_no_room() {
		let hide = [3..4, 6..12];
		assert_eq!([2, 5, 8, 15].map(|c| drawn_col(&hide, c)), [2, 4, 5, 8]);    // 5: a, b, blank, c
		assert_eq!([2, 3, 5, 8].map(|n| col_of_drawn(&hide, n)), [2, 4, 12, 15]);    // the drawn "c" is the char at 4
	}

	#[test]
	fn marks_follow_the_row() {
		let e = ed(T);
		assert_eq!(e.link_marks(0, 15, 0, 15), (vec![3..4, 6..12], vec![3..12]));
		assert_eq!(e.link_marks(0, 15, 5, 15), (vec![1..7], vec![0..7]));      // a row that starts at column 5
		let mut e = ed(T);
		e.conceal = false;
		assert_eq!(e.link_marks(0, 15, 0, 15), (vec![], vec![]));
		e.conceal = true;
		e.reveal_caret_line = true;                                              // the caret is on line 0
		assert_eq!(e.link_marks(0, 15, 0, 15), (vec![], vec![3..12]));
	}

	#[test]
	fn ctrl_enter_follows_the_link_and_types_nothing() {
		let mut e = ed(T);
		e.caret = 4;
		e.anchor = 4;
		e.handle_key("enter", tests::CMD);
		assert_eq!(e.link_request.take().as_deref(), Some("*x*"));
		assert_eq!(e.buf.len_chars(), 15);
		e.handle_key("enter", Modifiers::none());        // a plain Enter is still a newline
		assert_eq!(e.buf.len_chars(), 16);
		assert!(e.link_request.is_none());
		let mut e = ed(T);
		e.conceal = false;
		e.handle_key("enter", tests::CMD);     // outside the tutor Ctrl+Enter is what it always was
		assert_eq!(e.buf.len_chars(), 16);
	}

	#[test]
	fn link_under_a_char() {
		let e = ed(T);
		assert_eq!(e.link_at(4, false).as_deref(), Some("*x*"));
		assert_eq!(e.link_at(3, false), None);           // the hidden [
		assert_eq!(e.link_at(3, true).as_deref(), Some("*x*"));
		assert_eq!(e.link_at(13, true), None);
		let mut e = ed(T);
		e.conceal = false;
		assert_eq!(e.link_at(4, true), None);            // only the tutor has links
	}
}

#[cfg(test)]
pub mod tests;