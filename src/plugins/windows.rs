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

// Where the plugin wants it, in cells; None: in the middle.
#[derive(Clone, Copy)]
struct Wish {
	x: Option<i64>,
	y: Option<i64>,
	cols: i64,
	rows: i64,
	margin: [i64; 4],            // top, right, bottom, left, as in CSS
	padding: [i64; 4],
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
	pub footer: String,          // the same in the lower line of the frame
	pub footer_pos: TitlePos,
	pub border: Option<Border>,  // None: the one of :set winborder
	pub colors: [Option<Rgba>; 5],       // in the order of COLORS; None: the one of the theme
	pub input: bool,             // a line to type in
	pub multiline: bool,         // ... or a box for a longer text; `input` is set too
	chosen: bool,                // of the windows of its call, this one was given the keyboard (w:focus, a click)
	gap: usize,                  // empty rows between two lines, which the plugin does not have to count
	pub ed: Editor,
	pub selected: Option<usize>, // the highlighted line, from 0
	pub file: Option<PathBuf>,   // what `ed` shows, for its colors and line numbers
	stamp: Option<Stamp>,        // of that file, when it was read
	coming: Option<(PathBuf, Option<usize>)>,    // a file that is being read, and the line to highlight
	newest: Arc<AtomicU64>,      // the number of that, to skip the ones before it
	pub hover: Option<usize>,    // the line under the pointer, from 1
	pub wheel_rest: f32,         // the part of a line that the wheel has moved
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
	pub what: &'static str,      // "key", "text", "click", "hover", "wheel", "size", "outside", or "results" of a list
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
	side_rows: usize,            // how many rows there are beside the text
}

impl Default for Windows {
	fn default() -> Self {
		Self { list: Vec::new(), lists: Vec::new(), holders: Vec::new(), closed: Vec::new(), focus: None, border: Border::Rounded, size: (80, 24), side_rows: 24 }
	}
}

impl Win {
	// The frame around the text takes a cell on each side, unless there is no border. x and y are where the text starts without margin and padding,
	// which move it from there. When there is no room for them they are left out, so that some of the text can be seen.
	fn place(&self, (cols, rows): (usize, usize), border: Border) -> Place {
		let frame = (border != Border::None) as i64;
		let w = &self.wish;
		// `a` and `b`: the side where the window starts, and the opposite one
		let fit = |at: Option<i64>, len: i64, all: usize, a: usize, b: usize| {
			let all = all.max(3) as i64;
			let or_none = |s: [i64; 4], room: i64| if s[a] + s[b] <= room { (s[a], s[b]) } else { (0, 0) };
			let (pa, pb) = or_none(w.padding, all - 2 * frame - 1);
			let (ma, mb) = or_none(w.margin, all - 2 * frame - 1 - pa - pb);
			let (before, after) = (ma + pa, mb + pb);
			let len = len.clamp(1, all - 2 * frame - before - after);
			let at = at.map_or((all - len - before - after) / 2, |at| at.max(0)) + before;
			(at.clamp(frame + before, all - frame - len - after) as usize, len as usize, pa as usize, pb as usize)
		};
		let (x, cols, left, right) = fit(w.x, w.cols, cols, 3, 1);
		let (y, rows, top, bottom) = fit(w.y, w.rows, rows, 0, 2);
		Place { x, y, cols, rows, padding: [top, right, bottom, left] }
	}

	// Beside the text, from the top left corner of its own strip: as many columns as it wants, and all rows. x, y, rows and
	// margin do not count.
	// ponytail: at most 4 of 10 columns for each, so a few on one side can leave no room for the text
	fn place_beside(&self, cols: usize, rows: usize, border: Border) -> Place {
		let frame = (border != Border::None) as i64;
		let (cols, rows) = (cols as i64 * 4 / 10 - 2 * frame, rows as i64 - 2 * frame);
		let or_none = |s: [i64; 4]| if s[1] + s[3] < cols && s[0] + s[2] < rows { s } else { [0; 4] };
		let p = or_none(self.wish.padding);
		Place {
			x: (frame + p[3]) as usize,
			y: (frame + p[0]) as usize,
			cols: self.wish.cols.min(cols - p[1] - p[3]).max(1) as usize,
			rows: (rows - p[0] - p[2]).max(1) as usize,
			padding: p.map(|n| n as usize),
		}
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
		self.ed.changed = false;
		if self.input {
			self.ed.jump_to(self.ed.buf.len_chars());
		} else {
			self.ed.scroll = scroll;
			self.select(self.selected, false);
		}
	}

	// w:put: `text` over what is there, from the line `line` (from 0). `col` counts cells from 0, or is "center" or "right".
	// ponytail: a character is taken for one cell, so wide ones (Chinese, emoji) push what comes after them to the right
	fn put(&mut self, line: usize, col: &str, cols: usize, text: &str, color: Option<Rgba>) {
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
			for (l, f, t, c) in colors {
				if l != row {
					kept.push((l, f, t, c));
					continue;
				}
				if f < a {
					kept.push((l, f, t.min(a), c));
				}
				if t > b {
					kept.push((l, f.max(b) - b + end, if t == usize::MAX { t } else { t - b + end }, c));
				}
			}
			kept.extend(color.map(|c| (row, a, end, c)));
			colors = kept;
		}
		self.replace(&lines.join("\n"));
		self.ed.colors = colors;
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
		// asked for the same again, it stays scrolled where the user put it
		if fresh || self.selected != line.map(|l| l - 1) {
			self.select(line.map(|l| l - 1), true);
		}
	}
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
		let Some(parent) = w.parent.and_then(|id| self.windows.list.iter().find(|w| w.id == id)) else { return w.place(self.windows.size, border) };
		let p = self.place(parent);
		let own = w.place((p.cols, p.rows), border);
		Place { x: p.x + own.x, y: p.y + own.y, ..own }
	}

	pub fn border(&self, w: &Win) -> Border {
		w.border.unwrap_or(self.windows.border)
	}

	// the window beside the text that this one is, or is in
	pub fn beside(&self, w: &Win) -> Option<u64> {
		match w.parent.and_then(|id| self.windows.list.iter().find(|w| w.id == id)) {
			Some(parent) => self.beside(parent),
			None => w.side.map(|_| w.id),
		}
	}

	// a window goes with everything that is in it
	fn close_window(&mut self, id: u64) {
		self.windows.list.retain(|w| w.id != id);
		while let Some(w) = self.windows.list.iter().find(|w| w.parent == Some(id)) {
			self.close_window(w.id);
		}
	}

	// the size of Jot, from the frame that is being drawn
	pub fn set_size(&mut self, size: (usize, usize), side_rows: usize) -> bool {
		if self.windows.size == size && self.windows.side_rows == side_rows {
			return false;
		}
		(self.windows.size, self.windows.side_rows) = (size, side_rows);
		for h in &mut self.windows.holders {
			h.events.retain(|e| e.what != "size");
			h.events.push_back(WinEvent::new(0, "size"));
		}
		!self.windows.holders.is_empty()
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
		if matches!(e.what, "hover" | "text") && h.events.back().is_some_and(|b| b.what == e.what && b.win == e.win) {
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

	// `a` starts with the number of the window, or of the call for "open" and "end". The prelude has checked the rest.
	pub fn window_host(&mut self, what: &str, a: &str, b: &str) -> Result<String, String> {
		let mut parts = a.split('\0');
		let id = parts.next().unwrap_or("");
		if what == "open?" {
			return Ok(if self.plugins.windows.list.iter().any(|w| w.id.to_string() == id) { "yes" } else { "" }.to_owned());
		}
		let n: Vec<Option<i64>> = parts.next().unwrap_or("").split_whitespace().map(|d| d.parse().ok()).collect();
		// four numbers from the one with index `i`, or what it was
		let sides = |i: usize, old: [i64; 4]| std::array::from_fn(|k| n.get(i + k).copied().flatten().map_or(old[k], |v| v.clamp(0, 10_000)));
		match what {
			"open" => {
				let parent = parts.next().and_then(|p| p.parse().ok());
				if parent.is_some_and(|p| self.plugins.window(p).is_none()) {
					return Err("the parent window is closed".to_owned());
				}
				// "i" or "m" (more than one line) in front of its text
				let input = parts.next();
				let multiline = input.is_some_and(|t| t.starts_with('m'));
				let mut ed = Editor::new();
				ed.boxed = true;
				let wish = Wish { x: n[0], y: n[1], cols: n[2].unwrap_or(40), rows: if input.is_some() && !multiline { 1 } else { n[3].unwrap_or(10) }, margin: sides(4, [0; 4]), padding: sides(8, [0; 4]) };
				let (owner, keep) = parent.and_then(|p| self.plugins.window(p)).map_or((String::new(), false), |p| (p.owner.clone(), p.keep));
				let mut w = Win { id: crate::new_id(), call: id.parse().unwrap_or(0), owner, keep, over: false, side: None, parent, wish, title: one_line(b), title_pos: TitlePos::Left, footer: String::new(), footer_pos: TitlePos::Left, border: None, colors: [None; 5], input: input.is_some(), multiline, chosen: false, gap: if input.is_some() { 0 } else { n[12].unwrap_or(0).clamp(0, 100) as usize }, ed, selected: None, file: None, stamp: None, coming: None, newest: Arc::default(), hover: None, wheel_rest: 0.0 };
				if let Some(text) = input {
					w.set_input(&text[1..]);
				}
				let id = w.id.to_string();
				self.plugins.windows.list.push(w);
				return Ok(id);
			}
			"end" => {
				self.plugins.end_windows(id.parse().unwrap_or(0), b == "failed");
				return Ok(String::new());
			}
			_ => {}
		}

		let path = self.resolve(b);
		// w:put has the text after the color
		let (name, rest) = b.split_once('\0').unwrap_or((b, ""));
		let color = self.theme_color(name);
		let id: u64 = id.parse().unwrap_or(0);
		let place = self.plugins.windows.list.iter().find(|w| w.id == id).map(|w| self.plugins.place(w));
		let (Some(w), Some(p)) = (self.plugins.windows.list.iter_mut().find(|w| w.id == id), place) else { return Err("this window is closed".to_owned()) };
		let no_color = || format!("'{name}' is not a color: a name of jot.color, or \"#282a36\"");
		let number = |i: usize| n[i].unwrap_or(1).max(1) as usize;
		match what {
			"size" => return Ok(format!("{} {}", p.cols, p.rows)),
			"keep" => (w.keep, w.owner) = (true, b.to_owned()),
			"focus" => {
				if w.keep && !self.go_to_window(id) {
					return Err("the function that opened this window has ended, so nobody waits for its keys (jot.wait)".to_owned());
				}
				self.plugins.choose_window(id);
			}
			"text" => return Ok(w.text()),
			"set" if w.input => w.set_input(b),
			"set" => w.set(b),
			"select" => {
				if let Some(c) = &mut w.coming {
					c.1 = n[0].map(|l| l.max(1) as usize);
				} else {
					w.select(n[0].map(|l| (l.max(1) - 1) as usize * w.step()), false);
				}
			}
			"file" => {
				w.ed.colors.clear();
				let has = w.stamp.filter(|_| w.file.as_ref() == Some(&path));
				w.coming = Some((path.clone(), n[0].map(|l| l.max(1) as usize)));
				let n = w.newest.fetch_add(1, Relaxed) + 1;
				let (newest, tx, wake) = (w.newest.clone(), self.plugins.shown_tx.clone(), self.wake.clone());
				self.plugins.reader.run(move || {
					if newest.load(Relaxed) == n {
						let (stamp, read) = read_file(&path, has);
						let _ = tx.send(Shown { win: id, n, stamp, read });
						wake.now();
					}
				});
			}
			"color" => {
				let color = color.ok_or_else(no_color)?;
				w.ed.colors.push(((number(0) - 1) * w.step(), number(1) - 1, n[2].map_or(usize::MAX, |to| to.max(0) as usize), color));
			}
			"put" => {
				if w.input {
					return Err("a window with input has only its text (w:set)".to_owned());
				}
				if color.is_none() && !name.is_empty() {
					return Err(no_color());
				}
				let col = parts.next().unwrap_or("");
				if number(0) > 100_000 || col.parse().is_ok_and(|c: usize| c > 10_000) {
					return Err("this place is too far away".to_owned());
				}
				w.put(number(0) - 1, col, p.cols, rest, color);
			}
			"move" => {
				let old = w.wish;
				w.wish = Wish { x: n[0].or(old.x), y: n[1].or(old.y), cols: n[2].unwrap_or(old.cols), rows: if w.input && !w.multiline { 1 } else { n[3].unwrap_or(old.rows) }, margin: sides(4, old.margin), padding: sides(8, old.padding) };
				if n[12].is_some() {
					w.title = one_line(b);
				}
			}
			"look" => match parts.next().unwrap_or("") {
				"side" if w.parent.is_some() => return Err("a window in another one has no side".to_owned()),
				"side" => w.side = Some(match b {
					"left" => Side::Left,
					"right" => Side::Right,
					_ => return Err(format!("side can be left or right, not '{b}'")),
				}),
				"border" => w.border = Some(Border::new(b).ok_or_else(|| format!("'{b}' is not a border: rounded, single, double, bold, solid or none"))?),
				"footer" => w.footer = one_line(b),
				part @ ("title_pos" | "footer_pos") => {
					let pos = TitlePos::new(b).ok_or_else(|| format!("{part} can be left, center or right, not '{b}'"))?;
					*(if part == "title_pos" { &mut w.title_pos } else { &mut w.footer_pos }) = pos;
				}
				part => {
					let part = part.strip_prefix("color ").expect("the prelude sends nothing else");
					let i = COLORS.iter().position(|c| *c == part).ok_or_else(|| format!("a window has no color '{part}', only {}", COLORS.join(", ")))?;
					if b != "default" && color.is_none() {
						return Err(no_color());
					}
					w.colors[i] = color;             // "default": the one of the theme
				}
			},
			"close" => {
				self.plugins.close_window(id);
				// another call waits for it: it has to know
				let Windows { list, holders, closed, .. } = &mut self.plugins.windows;
				for h in holders {
					let gone = |(_, ids): &(i64, Vec<u64>)| ids.contains(&id) && !list.iter().any(|w| w.id == id);
					if let Some((n, _)) = h.waits.take_if(|w| gone(w)) {
						closed.push((n, WinEvent::new(id, "closed")));
					}
				}
				self.plugins.tidy_holders();
				self.wake.now();
			}
			other => unreachable!("prelude.lua asked for win {other}"),
		}
		Ok(String::new())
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
