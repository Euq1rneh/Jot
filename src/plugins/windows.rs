// The windows of plugins (jot.window): boxes of text over the editor. What is in them and what the plugin is told about
// is here, how they are drawn and how keys and the mouse get to them is in view/window.rs.
//
// A window belongs to one call: a command, a shortcut, an event. When that call ends or fails its windows are closed
// (`win end`, from the prelude), except for those with `keep`: they stay until they are closed or their plugin is loaded
// again. A call that waits for its windows (jot.wait) has the keyboard from then on until they are
// closed, or for kept windows only while the user is in one of them. What happens while it is busy with something else is kept for its next jot.wait.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use gpui::Rgba;

use super::Plugins;
use super::lists::List;
use crate::buffer::{self, Buffer, Stamp};
use crate::editor::Editor;
use crate::{Jot, Mode, SHELL_MAX, Theme};

#[derive(Clone, Copy)]
enum Len {
	Cells(i64),
	Part(f64),                   // of the whole, in percent. It follows when that gets another size
}

impl Len {
	fn new(s: &str) -> Option<Self> {
		match s.strip_suffix('%') {
			Some(p) => p.parse().ok().map(Self::Part),
			None => s.parse().ok().map(Self::Cells),
		}
	}
}

// so many percent of `all`; the little more is for 33.3 + 66.7
fn part(percent: f64, all: i64) -> i64 {
	(percent * all as f64 / 100.0 + 1e-6) as i64
}

// Where the plugin wants it; None: in the middle.
#[derive(Clone, Copy)]
struct Wish {
	x: Option<Len>,
	y: Option<Len>,
	cols: Len,
	rows: Len,
	margin: [i64; 4],            // top, right, bottom, left, as in CSS
	padding: [i64; 4],
}

impl Wish {
	// What the plugin left out stays as it is. A line to type in has always one row.
	fn with(self, n: &Numbers, one_row: bool) -> Self {
		Self {
			x: n.len(0).or(self.x),
			y: n.len(1).or(self.y),
			cols: n.len(2).unwrap_or(self.cols),
			rows: if one_row { Len::Cells(1) } else { n.len(3).unwrap_or(self.rows) },
			margin: n.sides(4, self.margin),
			padding: n.sides(8, self.padding),
		}
	}
}

// the numbers that the prelude sends; "-" for one that the plugin left out
struct Numbers<'a>(Vec<&'a str>);

impl Numbers<'_> {
	fn get(&self, i: usize) -> Option<i64> {
		self.0[i].parse().ok()
	}

	fn len(&self, i: usize) -> Option<Len> {
		Len::new(self.0[i])
	}

	// a line or a column
	fn from_1(&self, i: usize) -> usize {
		self.get(i).unwrap_or(1).max(1) as usize
	}

	// four of them from the one with index `i`, or what it was
	fn sides(&self, i: usize, old: [i64; 4]) -> [i64; 4] {
		std::array::from_fn(|k| self.get(i + k).map_or(old[k], |v| v.clamp(0, 10_000)))
	}
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Border {
	Rounded,
	Single,
	Double,
	Bold,
	Solid,                       // the room for a border, without a line
	None,                        // not even that
}

const BORDERS: [(&str, Border); 6] = [
	("rounded", Border::Rounded), ("single", Border::Single), ("double", Border::Double), ("bold", Border::Bold), ("solid", Border::Solid), ("none", Border::None),
];

impl Border {
	pub fn new(name: &str) -> Option<Self> {
		BORDERS.iter().find(|b| b.0 == name).map(|b| b.1)
	}

	pub fn name(self) -> &'static str {
		BORDERS.iter().find(|b| b.1 == self).expect("all of them are there").0
	}
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TitlePos {
	Left,
	Center,
	Right,
}

impl TitlePos {
	fn new(name: &str) -> Option<Self> {
		match name {
			"left" => Some(Self::Left),
			"center" => Some(Self::Center),
			"right" => Some(Self::Right),
			_ => None,
		}
	}
}

// how large a title or a footer is
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TextSize {
	Part(f32),                   // of the font size of the text, from 0.5 to 2
	Fit,                         // as large as the text, or smaller when it does not fit
}

impl TextSize {
	pub const SMALLEST: f32 = 0.5;

	fn new(s: &str) -> Option<Self> {
		if s == "fit" {
			return Some(Self::Fit);
		}
		let size = s.strip_suffix('%')?.parse::<f32>().ok()? / 100.0;
		(Self::SMALLEST..=2.0).contains(&size).then_some(Self::Part(size))
	}

	fn is_large(self) -> bool {
		matches!(self, Self::Part(p) if p > 1.0)
	}
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Side {
	Left,
	Right,
}

// the colors of a window; a theme has them with "window" in front
pub const COLORS: [&str; 5] = ["background", "font", "border", "title", "selected"];

pub struct Win {
	pub id: u64,
	call: i64,                   // whose it is
	owner: String,               // the plugin, for a window that is kept
	pub keep: bool,
	over: bool,                  // it is kept, and its call has ended: nobody waits for what happens in it
	pub side: Option<Side>,      // beside the text and not over it
	pub parent: Option<u64>,         // the window that it is in, or else it is in Jot
	wish: Wish,
	pub title: String,
	pub title_pos: TitlePos,
	pub title_size: TextSize,
	pub footer: String,          // the same in the lower line of the frame
	pub footer_pos: TitlePos,
	pub footer_size: TextSize,
	pub border: Option<Border>,  // None: the one of :set winborder
	pub movable: bool,           // the user may drag it to another place
	pub resizable: bool,         // ... and make it larger or smaller
	pub external: Option<External>,      // it is a window of the system, outside of Jot
	pub colors: [Option<Rgba>; 5],       // in the order of COLORS; None: the one of the theme
	pub input: bool,             // a line to type in
	pub multiline: bool,         // ... or a box for a longer text; `input` is set too
	pub completes: bool,         // Ctrl+Space opens a list of what can be typed in it
	chosen: bool,                // of the windows of its call, this one was given the keyboard (w:focus, a click)
	gap: usize,                  // empty rows between two lines, which the plugin does not have to count
	pub ed: Editor,
	pub selected: Option<usize>, // the highlighted line, from 0
	pub file: Option<PathBuf>,   // the file or buffer that `ed` shows, for its colors and line numbers
	stamp: Option<Stamp>,        // of that file, when it was read
	coming: Option<(PathBuf, Option<usize>)>,    // a file that is being read, and the line to highlight
	newest: Arc<AtomicU64>,      // the number of that, to skip the ones before it
	pub hover: Option<usize>,    // the line under the pointer, from 1
	pub held: Option<((usize, usize), bool)>,    // the left button went down in it and is still held: the last place that the plugin knows, and whether it was dragged there
	pub wheel_rest: f32,         // the part of a line that the wheel has moved
}

// The window of the system that a window has (view/external.rs). There the system draws the frame and moves it.
#[derive(Clone, Copy)]
pub struct External {
	pub size: (usize, usize),    // in cells, with the padding
	pub opened: bool,
	pub resize: bool,            // the plugin wants the size above, and it does not have it yet
}

// What the user has got hold of: the window, or some of its edges. A resize has -1 for the left edge and 1 for the right
// one, and whether the lower edge moves too.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Grab {
	Move,
	Resize(i64, bool),
}

// a file that a thread has read for a window
pub struct Shown {
	win: u64,
	n: u64,
	stamp: Option<Stamp>,
	read: Option<Result<Buffer, String>>,        // None: the window has it already
}

// where the text of a window is, in cells from the top left corner of Jot
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place {
	pub x: usize,
	pub y: usize,
	pub cols: usize,
	pub rows: usize,
	pub padding: [usize; 4],     // around that, inside of the frame: top, right, bottom, left
}

// Something for jot.wait. `win` 0: it is not about one of the windows, and always told.
#[derive(Clone, PartialEq, Debug)]
pub struct WinEvent {
	pub win: u64,
	pub what: &'static str,      // "key", "text", "click", "drag", "release", "hover", "wheel", "size", "outside", or "results" of a list
	pub text: Option<String>,    // the key, or the text of an input window
	pub n: Option<i64>,          // how many clicks, or lines of the wheel
	pub at: Option<(usize, usize)>,      // the line and the column, from 1; the column in bytes
}

impl WinEvent {
	pub fn new(win: u64, what: &'static str) -> Self {
		Self { win, what, text: None, n: None, at: None }
	}
}

// a call that has waited for its windows
struct Holder {
	call: i64,
	keyboard: u64,               // the window that gets the keys
	waits: Option<(i64, Vec<u64>)>,      // the number of its jot.wait, and for which windows
	events: VecDeque<WinEvent>,
}

pub struct Windows {
	pub list: Vec<Win>,          // the last one is on top
	pub lists: Vec<List>,
	holders: Vec<Holder>,        // the last one has the keyboard, unless its windows are kept
	closed: Vec<(i64, WinEvent)>,    // for the calls that waited for a window that another one has closed
	pub focus: Option<i64>,      // the call with the kept windows that the user is in
	pub border: Border,          // of the windows that do not say which one they want
	size: (usize, usize),        // columns and rows of Jot, as of the last frame
	drawn: bool,                 // there was one, so `size` is not made up
	side_rows: usize,            // how many rows there are beside the text
}

impl Default for Windows {
	fn default() -> Self {
		Self { list: Vec::new(), lists: Vec::new(), holders: Vec::new(), closed: Vec::new(), focus: None, border: Border::Rounded, size: (80, 24), drawn: false, side_rows: 24 }
	}
}

impl Win {
	// A large title or footer needs a row of the inside too.
	fn padding(&self, border: Border) -> [i64; 4] {
		let mut p = self.wish.padding;
		for (i, text, size) in [(0, &self.title, self.title_size), (2, &self.footer, self.footer_size)] {
			if border != Border::None && !text.is_empty() && size.is_large() {
				p[i] = p[i].max(1);
			}
		}
		p
	}

	// The frame around the text takes a cell on each side, unless there is no border. x and y are where the text starts without margin and padding,
	// which move it from there. When there is no room for them they are left out, so that some of the text can be seen.
	// In percent all of them are about the whole box, with frame, margin and padding: 0% and 50%, each 50% wide, are side by side.
	fn place(&self, (cols, rows): (usize, usize), border: Border) -> Place {
		let frame = (border != Border::None) as i64;
		let (w, padding) = (&self.wish, self.padding(border));
		// `a` and `b`: the side where the window starts, and the opposite one
		let fit = |at: Option<Len>, len: Len, all: usize, a: usize, b: usize| {
			let all = all.max(3) as i64;
			let or_none = |s: [i64; 4], room: i64| if s[a] + s[b] <= room { (s[a], s[b]) } else { (0, 0) };
			let (pa, pb) = or_none(padding, all - 2 * frame - 1);
			let (ma, mb) = or_none(w.margin, all - 2 * frame - 1 - pa - pb);
			let (before, after) = (ma + pa, mb + pb);
			let len = match (len, at) {
				(Len::Cells(n), _) => n,
				// up to where the next one starts, so that rounding leaves no gap
				(Len::Part(p), Some(Len::Part(from))) => part(from + p, all) - part(from, all) - 2 * frame - before - after,
				(Len::Part(p), _) => part(p, all) - 2 * frame - before - after,
			};
			let len = len.clamp(1, all - 2 * frame - before - after);
			let at = at.map(|at| match at {
				Len::Cells(n) => n,
				Len::Part(p) => part(p, all) + frame,
			});
			let at = at.map_or((all - len - before - after) / 2, |at| at.max(0)) + before;
			(at.clamp(frame + before, all - frame - len - after) as usize, len as usize, pa as usize, pb as usize)
		};
		let (x, cols, left, right) = fit(w.x, w.cols, cols, 3, 1);
		let (y, rows, top, bottom) = fit(w.y, w.rows, rows, 0, 2);
		Place { x, y, cols, rows, padding: [top, right, bottom, left] }
	}

	// Beside the text, from the top left corner of its own strip: as many columns as it wants, and all rows. x, y, rows and
	// margin do not count.
	fn place_beside(&self, cols: usize, rows: usize, border: Border) -> Place {
		let frame = (border != Border::None) as i64;
		let all = cols as i64;
		let (cols, rows) = (all * 4 / 10 - 2 * frame, rows as i64 - 2 * frame);
		let or_none = |s: [i64; 4]| if s[1] + s[3] < cols && s[0] + s[2] < rows { s } else { [0; 4] };
		let p = or_none(self.padding(border));
		let wish = match self.wish.cols {
			Len::Cells(n) => n,
			Len::Part(percent) => part(percent, all) - 2 * frame - p[1] - p[3],
		};
		Place {
			x: (frame + p[3]) as usize,
			y: (frame + p[0]) as usize,
			cols: wish.min(cols - p[1] - p[3]).max(1) as usize,
			rows: (rows - p[0] - p[2]).max(1) as usize,
			padding: p.map(|n| n as usize),
		}
	}

	// Its new place, dragged from `start` by so many cells, in a room of `all`. After that nothing of it is in percent or in
	// the middle any more: it stays where the user has put it.
	fn drag(&mut self, grab: Grab, start: Place, (dx, dy): (i64, i64), all: (usize, usize), border: Border) {
		let frame = (border != Border::None) as i64;
		let [top, right, bottom, left] = start.padding.map(|n| n as i64);
		let (x, y, cols, rows) = (start.x as i64, start.y as i64, start.cols as i64, start.rows as i64);
		if let (Some(_), Grab::Resize(side, _)) = (self.side, grab) {
			self.wish.cols = Len::Cells(cols + side * dx);
			return;
		}
		// the first and the last cell that the text can have
		let (x0, x1) = (frame + left, all.0 as i64 - frame - right);
		let (y0, y1) = (frame + top, all.1 as i64 - frame - bottom);
		let (x, y, cols, rows) = match grab {
			Grab::Move => ((x + dx).min(x1 - cols).max(x0), (y + dy).min(y1 - rows).max(y0), cols, rows),
			Grab::Resize(side, lower) => {
				let to = if side < 0 { (x + dx).min(x + cols - 1).max(x0) } else { x };
				let cols = if side > 0 { (cols + dx).min(x1 - x) } else { x + cols - to };
				(to, y, cols.max(1), if lower { (rows + dy).min(y1 - y).max(1) } else { rows })
			}
		};
		let cells = |n| Some(Len::Cells(n));
		self.wish = Wish { x: cells(x - left), y: cells(y - top), cols: Len::Cells(cols), rows: Len::Cells(rows), margin: [0; 4], ..self.wish };
	}

	// how large the window of the system has to be for what the plugin wants, when Jot has `all`
	fn external_size(&self, all: (usize, usize)) -> (usize, usize) {
		let [top, right, bottom, left] = self.wish.padding;
		let cells = |len: Len, pad: i64, all: usize| match len {
			Len::Cells(n) => n.clamp(1, 1000) + pad.min(100),
			Len::Part(p) => part(p, all as i64).clamp(1, 1000),
		} as usize;
		(cells(self.wish.cols, left + right, all.0), cells(self.wish.rows, top + bottom, all.1))
	}

	pub fn text(&self) -> String {
		let all = self.all_text();
		if self.step() == 1 { all } else { all.split('\n').step_by(self.step()).collect::<Vec<_>>().join("\n") }
	}

	fn all_text(&self) -> String {
		self.ed.buf.slice_string(0, self.ed.buf.len_chars())
	}

	// from one line of the plugin to the next, in rows
	fn step(&self) -> usize {
		if self.file.is_some() { 1 } else { self.gap + 1 }
	}

	// the line of the plugin at this one of `ed`, both from 1; None: a gap
	pub fn own_line(&self, (line, col): (usize, usize)) -> Option<(usize, usize)> {
		(line - 1).is_multiple_of(self.step()).then(|| ((line - 1) / self.step() + 1, col))
	}

	// the same, and a gap counts for the line above it
	pub fn nearest_line(&self, (line, col): (usize, usize)) -> (usize, usize) {
		((line - 1) / self.step() + 1, col)
	}

	fn select(&mut self, line: Option<usize>, middle: bool) {
		self.selected = line.map(|l| l.min(self.ed.buf.len_lines() - 1));
		if let Some(l) = self.selected {
			let at = self.ed.buf.line_to_char(l);
			if middle { self.ed.jump_to(at) } else { self.ed.show_at(at) }
		}
	}

	// other text in the same place: it stays scrolled where it is
	fn set(&mut self, text: &str) {
		self.coming = None;
		self.ed.colors.clear();
		if self.file.take().is_some() {
			self.selected = None;        // that was a line of the file
			self.ed.scroll = Default::default();
		}
		self.replace(&text.replace('\n', &"\n".repeat(self.step())));
	}

	fn set_input(&mut self, text: &str) {
		self.set(&if self.multiline { text.replace("\r\n", "\n") } else { one_line(text) });
	}

	fn replace(&mut self, text: &str) {
		if self.all_text() == text {
			return;
		}
		let scroll = self.ed.scroll;
		self.ed.load(Buffer::from_text(text));
		self.ed.close_completion();
		self.ed.changed = false;
		if self.input {
			self.ed.jump_to(self.ed.buf.len_chars());
		} else {
			self.ed.scroll = scroll;
			self.select(self.selected, false);
		}
	}

	// w:put: `text` over what is there, from the line `line` (from 0). `col` counts cells from 0, or is "center" or "right".
	// `paint` is the color of the text and the one behind it.
	fn put(&mut self, line: usize, col: &str, cols: usize, text: &str, paint: [Option<Rgba>; 2]) {
		if self.file.is_some() || self.coming.is_some() {
			self.set("");
		}
		let all = self.all_text();
		let mut lines: Vec<String> = all.split('\n').map(str::to_owned).collect();
		let mut colors = std::mem::take(&mut self.ed.colors);
		for (i, new) in text.split('\n').enumerate() {
			let row = (line + i) * self.step();
			let len = new.chars().count();
			let from = match col {
				"center" => cols.saturating_sub(len) / 2,
				"right" => cols.saturating_sub(len),
				n => n.parse().unwrap_or(0),
			};
			if lines.len() <= row {
				lines.resize(row + 1, String::new());
			}
			let old = &mut lines[row];
			let short = (from + len).saturating_sub(old.chars().count());
			old.push_str(&" ".repeat(short));
			let byte = |n: usize| old.char_indices().nth(n).map_or(old.len(), |c| c.0);
			let (a, b) = (byte(from), byte(from + len));
			old.replace_range(a..b, new);
			// the colors of that line: none is left under the new text, and what is behind it may have moved
			let end = a + new.len();
			let mut kept = Vec::new();
			for (l, f, t, c, behind) in colors {
				if l != row {
					kept.push((l, f, t, c, behind));
					continue;
				}
				if f < a {
					kept.push((l, f, t.min(a), c, behind));
				}
				if t > b {
					kept.push((l, f.max(b) - b + end, if t == usize::MAX { t } else { t - b + end }, c, behind));
				}
			}
			kept.extend(with_layer(paint).map(|(c, behind)| (row, a, end, c, behind)));
			colors = kept;
		}
		self.replace(&lines.join("\n"));
		self.ed.colors = colors;
	}

	// What w:set and the others change. `first` and `b` are the texts of window_host, and `paint` has the colors that `b`
	// names; `cols` is how wide the window is.
	fn change(&mut self, what: &str, n: &Numbers, first: &str, b: &str, paint: [Option<Rgba>; 2], cols: usize) -> Result<(), String> {
		// w:put and w:color name the color of the text and the one behind it, and w:put has the text after them
		let mut parts = b.splitn(3, '\0');
		let names = [(); 2].map(|_| parts.next().unwrap_or(""));
		let text = parts.next().unwrap_or("");
		let wrong = (0..2).find(|&i| paint[i].is_none() && !names[i].is_empty()).map(|i| names[i]);
		let no_color = |name: &str| format!("'{name}' is not a color: a name of jot.color, or \"#282a36\"");
		match what {
			"keep" => (self.keep, self.owner) = (true, b.to_owned()),
			"complete" => self.completes = true,
			"set" if self.input => self.set_input(b),
			"set" => self.set(b),
			"select" => match &mut self.coming {
				Some((_, line)) => *line = n.get(0).map(|l| l.max(1) as usize),
				None => self.select(n.get(0).map(|l| (l.max(1) - 1) as usize * self.step()), false),
			},
			"color" | "put" if let Some(name) = wrong => return Err(no_color(name)),
			"color" => {
				let (line, from, to) = ((n.from_1(0) - 1) * self.step(), n.from_1(1) - 1, n.get(2).map_or(usize::MAX, |to| to.max(0) as usize));
				self.ed.colors.extend(with_layer(paint).map(|(c, behind)| (line, from, to, c, behind)));
			}
			"put" if self.input => return Err("a window with input has only its text (w:set)".to_owned()),
			"put" if n.from_1(0) > 100_000 || first.parse().is_ok_and(|col: usize| col > 10_000) => return Err("this place is too far away".to_owned()),
			"put" => self.put(n.from_1(0) - 1, first, cols, text, paint),
			"move" => {
				self.wish = self.wish.with(n, self.input && !self.multiline);
				if n.get(12).is_some() {
					self.title = one_line(b);
				}
			}
			"look" => {
				let Some(part) = first.strip_prefix("color ") else { return self.set_look(first, b) };
				let i = COLORS.iter().position(|c| *c == part).ok_or_else(|| format!("a window has no color '{part}', only {}", COLORS.join(", ")))?;
				if paint[0].is_none() && b != "default" {
					return Err(no_color(b));
				}
				self.colors[i] = paint[0];             // "default": the one of the theme
			}
			other => unreachable!("prelude.lua asked for win {other}"),
		}
		Ok(())
	}

	// what jot.window and w:move say about how it looks, without the colors
	fn set_look(&mut self, part: &str, value: &str) -> Result<(), String> {
		let pos = || TitlePos::new(value).ok_or_else(|| format!("{part} can be left, center or right, not '{value}'"));
		let size = || TextSize::new(value).ok_or_else(|| format!("{part} can be \"fit\", or \"50%\" to \"200%\" of the size of the text, not '{value}'"));
		let flag = || value.parse().map_err(|_| format!("{part} can be true or false, not '{value}'"));
		match part {
			"side" if self.parent.is_some() => return Err("a window in another one has no side".to_owned()),
			"side" => self.side = Some(match value {
				"left" => Side::Left,
				"right" => Side::Right,
				_ => return Err(format!("side can be left or right, not '{value}'")),
			}),
			"border" => self.border = Some(Border::new(value).ok_or_else(|| format!("'{value}' is not a border: rounded, single, double, bold, solid or none"))?),
			"footer" => self.footer = one_line(value),
			"movable" => self.movable = flag()?,
			"resizable" => self.resizable = flag()?,
			"title_pos" => self.title_pos = pos()?,
			"footer_pos" => self.footer_pos = pos()?,
			"title_size" => self.title_size = size()?,
			"footer_size" => self.footer_size = size()?,
			other => unreachable!("prelude.lua asked for the look {other}"),
		}
		Ok(())
	}

	// A file that cannot be shown says so in its place: a list of files goes on to the next one.
	fn show_file(&mut self, shown: Shown) {
		let Some((path, line)) = self.coming.take() else { return };
		let fresh = shown.read.is_some();
		if let Some(read) = shown.read {
			let colors = std::mem::take(&mut self.ed.colors);        // w:color has come after w:file
			self.set("");
			match read {
				Ok(buf) => {
					self.ed.load(buf);
					self.ed.colors = colors;
					self.file = Some(path);
				}
				Err(e) => self.set(&format!("cannot show {}: {e}", path.display())),
			}
			self.stamp = shown.stamp;
		}
		self.go_to(line, fresh);
	}

	// w:buf: `buf` is a snapshot of the buffer, and `path` says which colors it has
	fn show_buf(&mut self, buf: Buffer, path: PathBuf, line: Option<usize>) {
		let fresh = self.file.is_none() || !self.ed.buf.same_text(&buf);
		(self.coming, self.stamp) = (None, None);        // a w:file after this has to read the file
		self.ed.colors.clear();
		if fresh {
			self.ed.load(buf);
		}
		self.file = Some(path);
		self.go_to(line, fresh);
	}

	// Highlights this line, from 1, of a file or a buffer. Asked for the same again, it stays scrolled where the user put it.
	fn go_to(&mut self, line: Option<usize>, fresh: bool) {
		let line = line.map(|l| l - 1);
		if fresh || self.selected != line {
			self.select(line, true);
		}
	}
}

// the color of the text and the one behind it, those that are there, with whether it is behind
fn with_layer(paint: [Option<Rgba>; 2]) -> impl Iterator<Item = (Rgba, bool)> {
	paint.into_iter().zip([false, true]).filter_map(|(c, behind)| Some((c?, behind)))
}

fn one_line(s: &str) -> String {
	s.replace(['\n', '\r'], " ")
}

// Runs on a thread: a slow disk may not hold up typing.
fn read_file(path: &std::path::Path, has: Option<Stamp>) -> (Option<Stamp>, Option<Result<Buffer, String>>) {
	let stamp = buffer::stamp(path);
	if has.is_some() && has == stamp {
		return (stamp, None);
	}
	let read = if path.is_dir() {
		Err("it is a folder".to_owned())
	} else if stamp.is_some_and(|s| s.1 > SHELL_MAX) {
		Buffer::open_mapped(path).map_err(|e| e.to_string())      // read piece by piece, as it is scrolled
	} else {
		Buffer::open(path).map_err(|e| e.to_string())
	};
	(stamp, Some(read))
}

impl Theme {
	// `own`: what the window itself has set. The rest follows the theme, and the lines and the title follow the text.
	pub fn window_colors(&self, own: &[Option<Rgba>; 5]) -> [Rgba; 5] {
		let set = |i: usize| own[i].or(self.window[i]);
		let font = set(1).unwrap_or(self.font);
		let faint = |a: f32| Rgba { a: font.a * a, ..font };
		[set(0).unwrap_or(self.background), font, set(2).unwrap_or(faint(0.4)), set(3).unwrap_or(faint(0.7)), set(4).unwrap_or(self.selection)]
	}
}

impl Plugins {
	pub fn window(&mut self, id: u64) -> Option<&mut Win> {
		self.windows.list.iter_mut().find(|w| w.id == id)
	}

	// In a parent the same rules hold as in Jot, with the text of the parent for the whole.
	pub fn place(&self, w: &Win) -> Place {
		let border = self.border(w);
		if w.side.is_some() {
			return w.place_beside(self.windows.size.0, self.windows.side_rows, border);
		}
		if let Some(e) = w.external {
			let [top, right, bottom, left] = w.wish.padding.map(|n| n as usize);
			let left_over = |all: usize, pad: usize| all.saturating_sub(pad).max(1);
			return Place { x: left, y: top, cols: left_over(e.size.0, left + right), rows: left_over(e.size.1, top + bottom), padding: [top, right, bottom, left] };
		}
		let (x, y, all) = self.room(w);
		let own = w.place(all, border);
		Place { x: x + own.x, y: y + own.y, ..own }
	}

	// what the place of a window is about: the text of its parent, or all of Jot. Where that starts, and its size
	fn room(&self, w: &Win) -> (usize, usize, (usize, usize)) {
		let parent = w.parent.and_then(|id| self.windows.list.iter().find(|w| w.id == id));
		parent.map_or((0, 0, self.windows.size), |p| {
			let p = self.place(p);
			(p.x, p.y, (p.cols, p.rows))
		})
	}

	// The user drags a window: `start` is where it was when that began. Its plugin is told about another size.
	pub fn drag(&mut self, id: u64, grab: Grab, start: Place, by: (i64, i64)) {
		let Some(w) = self.windows.list.iter().find(|w| w.id == id) else { return };
		let (border, (x, y, all), old) = (self.border(w), self.room(w), self.place(w));
		let start = Place { x: start.x.saturating_sub(x), y: start.y.saturating_sub(y), ..start };
		let Some(w) = self.window(id) else { return };
		w.drag(grab, start, by, all, border);
		let call = w.call;
		let new = self.windows.list.iter().find(|w| w.id == id).map(|w| self.place(w));
		if new.is_some_and(|new| (new.cols, new.rows) != (old.cols, old.rows)) {
			self.tell_size(|h| h.call == call);
		}
	}

	// the window of the system has another size, in cells
	pub fn set_external_size(&mut self, id: u64, size: (usize, usize)) -> bool {
		let Some(w) = self.window(id) else { return false };
		let Some(e) = w.external.as_mut().filter(|e| !e.resize && e.size != size) else { return false };
		e.size = size;
		// so that a w:move of only the columns leaves the rows as the user has made them
		let (call, p) = (w.call, w.wish.padding);
		w.wish.cols = Len::Cells(size.0 as i64 - p[1] - p[3]);
		w.wish.rows = Len::Cells(size.1 as i64 - p[0] - p[2]);
		self.tell_size(|h| h.call == call);
		true
	}

	fn tell_size(&mut self, who: impl Fn(&Holder) -> bool) {
		for h in self.windows.holders.iter_mut().filter(|h| who(h)) {
			h.events.retain(|e| e.what != "size");          // only the size that it has now matters
			h.events.push_back(WinEvent::new(0, "size"));
		}
	}

	pub fn border(&self, w: &Win) -> Border {
		if w.external.is_some() { Border::None } else { w.border.unwrap_or(self.windows.border) }
	}

	// the window that this one is in, at the top: that is the one beside the text or outside of Jot
	pub fn outermost<'a>(&'a self, w: &'a Win) -> &'a Win {
		w.parent.and_then(|id| self.windows.list.iter().find(|w| w.id == id)).map_or(w, |parent| self.outermost(parent))
	}

	// a window goes with everything that is in it
	fn close_window(&mut self, id: u64) {
		self.windows.list.retain(|w| w.id != id);
		while let Some(w) = self.windows.list.iter().find(|w| w.parent == Some(id)) {
			self.close_window(w.id);
		}
	}

	// w:close: another call that waits for it has to know
	pub fn close_and_tell(&mut self, id: u64) {
		self.close_window(id);
		for h in &mut self.windows.holders {
			if let Some((n, _)) = h.waits.take_if(|(_, ids)| ids.contains(&id)) {
				self.windows.closed.push((n, WinEvent::new(id, "closed")));
			}
		}
		self.tidy_holders();
	}

	// the size of Jot, from the frame that is being drawn
	pub fn set_size(&mut self, size: (usize, usize), side_rows: usize) -> bool {
		if self.windows.size == size && self.windows.side_rows == side_rows {
			return false;
		}
		let resized = std::mem::replace(&mut self.windows.drawn, true) && self.windows.size != size;
		(self.windows.size, self.windows.side_rows) = (size, side_rows);
		let told = resized && self.handlers.iter().any(|h| h.event == "resize");
		if told {
			self.events.retain(|e| e.what != "resize");          // only the size that it has now matters
			self.events.push_back(super::Event { what: "resize", id: 0, path: String::new(), chain: ",".to_owned() });
		}
		self.tell_size(|_| true);
		told || !self.windows.holders.is_empty()
	}

	pub fn size(&self) -> (usize, usize) {
		self.windows.size
	}

	// This one of the windows of its call gets the keys, now and at every jot.wait that names it.
	fn choose_window(&mut self, id: u64) {
		let Some(call) = self.window(id).map(|w| w.call) else { return };
		self.windows.list.iter_mut().filter(|w| w.call == call).for_each(|w| w.chosen = w.id == id);
		if let Some(h) = self.windows.holders.iter_mut().find(|h| h.call == call) {
			h.keyboard = id;
		}
	}

	// A click in a window to type in. Not when the plugin does not wait for that one: nobody would get its keys.
	pub fn click_input(&mut self, id: u64) {
		let Some(call) = self.window(id).map(|w| w.call) else { return };
		if self.windows.holders.iter().any(|h| h.call == call && h.waits.as_ref().is_none_or(|(_, ids)| ids.contains(&id))) {
			self.choose_window(id);
		}
	}

	// something happened in a window, or beside all of them (win 0)
	pub fn window_event(&mut self, e: WinEvent) {
		let call = if e.win == 0 { self.keyboard().map(|h| h.call) } else { self.window(e.win).map(|w| w.call) };
		let Some(h) = self.windows.holders.iter_mut().find(|h| Some(h.call) == call) else { return };
		// only where the pointer is now matters, and what is typed by now
		if matches!(e.what, "hover" | "text" | "drag") && h.events.back().is_some_and(|b| b.what == e.what && b.win == e.win) {
			h.events.pop_back();
		}
		h.events.push_back(e);
	}

	// `all`: also those that are kept. A call that has failed takes them along, so a mistake leaves nothing on the screen.
	fn end_windows(&mut self, call: i64, all: bool) {
		self.windows.lists.retain(|l| l.call != call);
		self.windows.holders.retain(|h| h.call != call);
		self.windows.list.retain(|w| w.call != call || w.keep && !all);
		self.windows.list.iter_mut().filter(|w| w.call == call).for_each(|w| w.over = true);
	}

	// the kept windows of a plugin that is loaded again or disabled
	pub fn close_kept(&mut self, owner: &str) {
		let ids: Vec<u64> = self.windows.list.iter().filter(|w| w.keep && w.owner == owner).map(|w| w.id).collect();
		for id in ids {
			self.close_window(id);
		}
		self.tidy_holders();
	}

	// windows have been closed: a call without any has nothing to hold
	fn tidy_holders(&mut self) {
		let Windows { list, holders, .. } = &mut self.windows;
		holders.retain_mut(|h| {
			let mut own = list.iter().filter(|w| w.call == h.call);
			let Some(first) = own.next() else { return false };
			// another one of a kept call gets the keys, when the user comes there
			if first.keep && !list.iter().any(|w| w.id == h.keyboard) {
				h.keyboard = first.id;
			}
			true
		});
	}

	pub fn is_kept(&self, id: u64) -> bool {
		self.windows.list.iter().any(|w| w.id == id && w.keep)
	}

	// The call that has the keyboard: the last one with a window that is not kept, or the one that the user is in.
	fn keyboard(&self) -> Option<&Holder> {
		let holders = &self.windows.holders;
		holders.iter().rev().find(|h| !self.is_kept(h.keyboard)).or_else(|| holders.iter().find(|h| Some(h.call) == self.windows.focus))
	}

	// the calls with kept windows, in the order that :mode window goes through them
	fn kept_calls(&self) -> Vec<i64> {
		self.windows.holders.iter().filter(|h| self.is_kept(h.keyboard)).map(|h| h.call).collect()
	}

	// a jot.wait that can go on: its number and what happened
	fn next_window_event(&mut self) -> Option<(i64, WinEvent)> {
		if let Some(c) = self.windows.closed.pop() {
			return Some(c);
		}
		let Windows { lists, holders, .. } = &mut self.windows;
		for l in lists {
			if let Some(h) = holders.iter_mut().find(|h| h.call == l.call) && l.take_news() {
				h.events.retain(|e| e.win != l.id);
				h.events.push_back(WinEvent::new(l.id, "results"));
			}
		}
		for h in &mut self.windows.holders {
			let Some((n, ids)) = h.waits.take() else { continue };
			while let Some(e) = h.events.pop_front() {
				if e.win == 0 || ids.contains(&e.win) {
					return Some((n, e));
				}
			}
			h.waits = Some((n, ids));
		}
		None
	}
}

impl Jot {
	// The window that has the keyboard. The command bar goes first: it may be asking something for the same plugin.
	pub fn window_keyboard(&self) -> Option<u64> {
		let id = self.plugins.keyboard().filter(|_| self.mode == Mode::Edit)?.keyboard;
		(self.panel.focused().is_none() || !self.plugins.is_kept(id)).then_some(id)
	}

	// The user goes to a kept window. False: nobody waits for what happens in it.
	pub fn go_to_window(&mut self, id: u64) -> bool {
		let Some(call) = self.plugins.windows.list.iter().find(|w| w.id == id && w.keep && !w.over).map(|w| w.call) else { return false };
		if !self.plugins.windows.holders.iter().any(|h| h.call == call) {
			self.plugins.windows.holders.push(Holder { call, keyboard: id, waits: None, events: VecDeque::new() });
		}
		self.panel.focus = false;
		self.plugins.windows.focus = Some(call);
		true
	}

	// :mode window: from the text to the first kept window, from one to the next, and from the last one to the text
	pub fn next_window(&mut self) {
		let calls = self.plugins.kept_calls();
		if calls.is_empty() {
			self.cmd = "no window of a plugin is open that takes keys".to_owned();
			return;
		}
		let now = self.window_keyboard().and(self.plugins.windows.focus);
		let next = now.map_or(0, |c| calls.iter().position(|x| *x == c).map_or(0, |i| i + 1));
		self.panel.focus = false;
		self.plugins.windows.focus = calls.get(next).copied();
	}

	// neither a terminal nor a kept window has the keyboard: the text is asked for
	pub fn focus_text(&mut self) {
		self.panel.focus = false;
		self.plugins.windows.focus = None;
	}

	// Shift+Esc: the call that has the keyboard is ended, whatever it is doing
	pub fn close_windows(&mut self) {
		if let Some(call) = self.plugins.keyboard().map(|h| h.call) {
			self.plugins.end_windows(call, true);
			self.call_lua(("stop", call));
		}
	}

	// false: there was none
	pub fn report_window_event(&mut self) -> bool {
		let Some((n, e)) = self.plugins.next_window_event() else { return false };
		let (line, col) = (e.at.map(|a| a.0), e.at.map(|a| a.1));
		self.go_on_with(("done", n, e.win.to_string(), e.what, e.text, e.n, line, col));
		true
	}

	// `a` is the number of the window, or of the call for "open" and "end", then what the plugin gave as numbers, and up to
	// two texts. The prelude has checked the rest.
	pub fn window_host(&mut self, what: &str, a: &str, b: &str) -> Result<String, String> {
		let mut parts = a.split('\0');
		let (id, n) = (parts.next().unwrap_or(""), Numbers(parts.next().unwrap_or("").split_whitespace().collect()));
		let first = parts.next().unwrap_or("");
		match what {
			"open" => return self.open_window(id.parse().unwrap_or(0), &n, first, parts.next(), b),
			"end" => {
				self.plugins.end_windows(id.parse().unwrap_or(0), b == "failed");
				return Ok(String::new());
			}
			_ => {}
		}
		let id: u64 = id.parse().unwrap_or(0);
		let Some(i) = self.plugins.windows.list.iter().position(|w| w.id == id) else {
			return if what == "open?" { Ok(String::new()) } else { Err("this window is closed".to_owned()) };
		};
		let place = self.plugins.place(&self.plugins.windows.list[i]);
		match what {
			"open?" => return Ok("yes".to_owned()),
			"size" => return Ok(format!("{} {}", place.cols, place.rows)),
			"text" => return Ok(self.plugins.windows.list[i].text()),
			"file" => self.read_for_window(i, self.resolve(b), n.get(0).map(|l| l.max(1) as usize)),
			"buf" => self.buffer_for_window(i, b, n.get(0).map(|l| l.max(1) as usize))?,
			"external" => {
				let w = &mut self.plugins.windows.list[i];
				w.external = Some(External { size: w.external_size(self.plugins.windows.size), opened: false, resize: false });
				w.resizable = true;         // like other windows of the system, unless the plugin says false
			}
			"focus" => {
				if self.plugins.is_kept(id) && !self.go_to_window(id) {
					return Err("the function that opened this window has ended, so nobody waits for its keys (jot.wait)".to_owned());
				}
				self.plugins.choose_window(id);
			}
			"close" => {
				self.plugins.close_and_tell(id);
				self.wake.now();
			}
			_ => {
				let mut names = b.split('\0');
				let paint = [(); 2].map(|_| self.theme_color(names.next().unwrap_or("")));
				let w = &mut self.plugins.windows.list[i];
				w.change(what, &n, first, b, paint, place.cols)?;
				if what == "move" && n.len(2).or(n.len(3)).is_some() && w.external.is_some() {
					let size = w.external_size(self.plugins.windows.size);
					w.external = Some(External { size, opened: true, resize: true });
				}
			}
		}
		Ok(String::new())
	}

	// `input`: "i" or "m" (more than one line) in front of its text. The answer is the number of the window.
	fn open_window(&mut self, call: i64, n: &Numbers, parent: &str, input: Option<&str>, title: &str) -> Result<String, String> {
		let parent = parent.parse().ok();
		let (owner, keep) = match parent {
			Some(p) => self.plugins.window(p).map(|p| (p.owner.clone(), p.keep)).ok_or("the parent window is closed")?,
			None => (String::new(), false),
		};
		let multiline = input.is_some_and(|t| t.starts_with('m'));
		let wish = Wish { x: None, y: None, cols: Len::Cells(40), rows: Len::Cells(10), margin: [0; 4], padding: [0; 4] };
		let mut w = Win {
			id: crate::new_id(), call, owner, keep, over: false, side: None, parent,
			wish: wish.with(n, input.is_some() && !multiline),
			title: one_line(title), title_pos: TitlePos::Left, title_size: TextSize::Part(1.0),
			footer: String::new(), footer_pos: TitlePos::Left, footer_size: TextSize::Part(1.0),
			border: None, movable: false, resizable: false, external: None, colors: [None; 5],
			input: input.is_some(), multiline, completes: false, chosen: false,
			gap: if input.is_some() { 0 } else { n.get(12).unwrap_or(0).clamp(0, 100) as usize },
			ed: Editor::new(), selected: None,
			file: None, stamp: None, coming: None, newest: Arc::default(),
			hover: None, held: None, wheel_rest: 0.0,
		};
		w.ed.boxed = true;
		if let Some(text) = input {
			w.set_input(&text[1..]);
		}
		let id = w.id.to_string();
		self.plugins.windows.list.push(w);
		Ok(id)
	}

	// w:file: a thread reads it, and poll_shown gets it. `line`, from 1, is highlighted then.
	fn read_for_window(&mut self, i: usize, path: PathBuf, line: Option<usize>) {
		let w = &mut self.plugins.windows.list[i];
		w.ed.colors.clear();
		let has = w.stamp.filter(|_| w.file.as_ref() == Some(&path));
		w.coming = Some((path.clone(), line));
		let n = w.newest.fetch_add(1, Relaxed) + 1;
		let (win, newest, tx, wake) = (w.id, w.newest.clone(), self.plugins.shown_tx.clone(), self.wake.clone());
		self.plugins.reader.run(move || {
			if newest.load(Relaxed) == n {
				let (stamp, read) = read_file(&path, has);
				let _ = tx.send(Shown { win, n, stamp, read });
				wake.now();
			}
		});
	}

	// w:buf: the text of the buffer with the number `id` as it is now, also what is not saved
	fn buffer_for_window(&mut self, win: usize, id: &str, line: Option<usize>) -> Result<(), String> {
		let i = (0..self.docs.len()).find(|&i| self.doc_id(i).to_string() == id).ok_or("this buffer is closed")?;
		let path = self.doc_path(i);
		let buf = self.docs[i].as_ref().map_or(&self.ed.buf, |d| &d.ed.buf).snapshot();
		self.plugins.windows.list[win].show_buf(buf, path.into(), line);
		Ok(())
	}

	// the files that are ready
	pub fn poll_shown(&mut self) {
		while let Ok(s) = self.plugins.shown_rx.try_recv() {
			if let Some(w) = self.plugins.window(s.win).filter(|w| w.newest.load(Relaxed) == s.n) {
				w.show_file(s);
			}
		}
	}

	// jot.wait: number `n`, for these windows and lists; `a` starts with the call
	pub fn wait_for_windows(&mut self, n: i64, a: &str) -> Option<String> {
		let (own, ids) = a.split_once('\0').expect("the prelude sends the call");
		let ids: Vec<u64> = ids.split(' ').filter_map(|i| i.parse().ok()).collect();
		// kept windows whose own call has ended belong to the next one that waits for them
		for w in self.plugins.windows.list.iter_mut().filter(|w| w.over && ids.contains(&w.id)) {
			(w.call, w.over) = (own.parse().unwrap_or(0), false);
		}
		let list = &self.plugins.windows.list;
		let wins: Vec<&Win> = ids.iter().filter_map(|i| list.iter().find(|w| w.id == *i)).collect();
		if wins.is_empty() || wins.len() + self.plugins.windows.lists.iter().filter(|l| ids.contains(&l.id)).count() < ids.len() {
			return Some("jot.wait: this window is closed, or this list is gone".to_owned());
		}
		let (call, keyboard) = (wins[0].call, wins.iter().find(|w| w.input).unwrap_or(&wins[0]).id);
		let chosen = wins.iter().find(|w| w.chosen).map(|w| w.id);
		let holders = &mut self.plugins.windows.holders;
		if !holders.iter().any(|h| h.call == call) {
			holders.push(Holder { call, keyboard, waits: None, events: VecDeque::new() });
			self.pending.clear();
		}
		if let Some(h) = holders.iter_mut().find(|h| h.call == call) {
			if let Some(id) = chosen {
				h.keyboard = id;
			} else if !ids.contains(&h.keyboard) || !list.iter().any(|w| w.id == h.keyboard && w.keep) {
				h.keyboard = keyboard;
			}
			h.waits = Some((n, ids));
		}
		self.wake.now();                 // what happened meanwhile
		None
	}

	// jot.color.name, as "#rrggbb"
	pub fn color_of(&mut self, name: &str) -> Option<String> {
		let c = self.theme_color(name).filter(|_| !name.starts_with('#'))?;
		// the frame of a window lets some of the background through
		let under = if c.a < 1.0 { self.theme.window_colors(&[None; 5])[0] } else { c };
		let part = |c1: f32, u: f32| ((c1 * c.a + u * (1.0 - c.a)) * 255.0).round() as u8;
		Some(format!("#{:02x}{:02x}{:02x}", part(c.r, under.r), part(c.g, under.g), part(c.b, under.b)))
	}

	// the colors that a theme sets, by name, and "#rrggbb"
	fn theme_color(&mut self, name: &str) -> Option<Rgba> {
		match name {
			"tab" => Some(self.theme.tab.unwrap_or(self.theme.cborder)),
			"tabselected" => Some(self.theme.tabselected.unwrap_or(self.theme.background)),
			_ if name.starts_with("window") => COLORS.iter().position(|c| *c == &name["window".len()..]).map(|i| self.theme.window_colors(&[None; 5])[i]),
			_ => crate::parse_hex(name).filter(|_| name.starts_with('#')).or_else(|| self.color_slot(name).copied()),
		}
	}
}
