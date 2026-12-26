// A program running on a pseudo terminal (pty), and the screen it draws: the buffer behind `:!`.
//
// Nothing in here knows about the window. The owner draws `frame()`, passes keys and mouse events in, calls `resize()`
// when the size of the view changes and `poll()` once per redraw. `wake` is called (from another thread) when there is
// something new to draw.
//
// Three threads per terminal: one reads what the program prints, one writes to it (a program that does not read its
// input must not block Jot), and one waits for it to end.
use std::borrow::Cow;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::{Flags, LineLength};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{Config, Term, TermMode, viewport_to_point};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb};
use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

const HISTORY: usize = 10_000;      // lines kept above the screen

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Size {
	pub cols: u16,
	pub rows: u16,
	pub cell_w: u16,       // the size of a cell in pixels; only programs that draw pictures ask for it
	pub cell_h: u16,
}

impl Default for Size {
	fn default() -> Self {
		Self { cols: 80, rows: 24, cell_w: 8, cell_h: 16 }
	}
}

impl Size {
	// a view that is hidden or tiny still needs a screen (and the parser one that holds a wide char)
	fn sane(self) -> Self {
		Self { cols: self.cols.max(2), rows: self.rows.max(1), ..self }
	}
	fn pty(self) -> PtySize {
		PtySize { rows: self.rows, cols: self.cols, pixel_width: self.cell_w.saturating_mul(self.cols), pixel_height: self.cell_h.saturating_mul(self.rows) }
	}
}

impl Dimensions for Size {
	fn total_lines(&self) -> usize {
		self.rows as usize
	}
	fn screen_lines(&self) -> usize {
		self.rows as usize
	}
	fn columns(&self) -> usize {
		self.cols as usize
	}
}

pub type Rgb8 = [u8; 3];

// the colors programs name by number: the text and background colors of the theme, and the 16 of ANSI
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Palette {
	pub fg: Rgb8,
	pub bg: Rgb8,
	pub cursor: Rgb8,
	pub ansi: [Rgb8; 16],
}

// Dracula, like the default theme, but a lighter "bright black": PowerShell writes parameters with it
pub const ANSI: [Rgb8; 16] = [
	[33, 34, 44], [255, 85, 85], [80, 250, 123], [241, 250, 140], [189, 147, 249], [255, 121, 198], [139, 233, 253], [248, 248, 242],
	[139, 153, 200], [255, 110, 110], [105, 255, 148], [255, 255, 165], [214, 172, 255], [255, 146, 223], [164, 255, 255], [255, 255, 255],
];

impl Palette {
	// 0-15 ANSI, 16-231 a 6x6x6 cube, 232-255 greys, then the named ones
	fn index(&self, i: usize) -> Rgb8 {
		match i {
			0..=15 => self.ansi[i],
			16..=231 => {
				let step = |v: usize| if v == 0 { 0 } else { (v * 40 + 55) as u8 };
				let i = i - 16;
				[step(i / 36), step(i / 6 % 6), step(i % 6)]
			}
			232..=255 => [((i - 232) * 10 + 8) as u8; 3],
			_ if i == NamedColor::Background as usize => self.bg,
			_ if i == NamedColor::Cursor as usize => self.cursor,
			_ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => self.dim(self.ansi[i - NamedColor::DimBlack as usize]),
			_ if i == NamedColor::DimForeground as usize => self.dim(self.fg),
			_ => self.fg,
		}
	}

	// `set`: the colors the program has changed
	fn color(&self, c: Color, set: &Colors) -> Rgb8 {
		let i = match c {
			Color::Spec(rgb) => return [rgb.r, rgb.g, rgb.b],
			Color::Indexed(i) => i as usize,
			Color::Named(n) => n as usize,
		};
		self.numbered(i, set)
	}

	fn numbered(&self, i: usize, set: &Colors) -> Rgb8 {
		set[i].map_or_else(|| self.index(i), |rgb| [rgb.r, rgb.g, rgb.b])
	}

	fn dim(&self, c: Rgb8) -> Rgb8 {
		std::array::from_fn(|i| ((c[i] as u16 * 2 + self.bg[i] as u16) / 3) as u8)
	}
}

// Text that looks the same all along. A wide char (CJK, emoji) is a span of its own, so that a font whose wide chars
// are not exactly two cells cannot shift what follows: draw every span at its own column.
#[derive(Clone, PartialEq, Debug)]
pub struct Span {
	pub col: usize,
	pub cells: usize,          // how many columns it covers
	pub text: String,
	pub fg: Rgb8,
	pub bg: Option<Rgb8>,      // None: the background of the view
	pub bold: bool,
	pub italic: bool,
	pub underline: bool,
	pub strike: bool,
	pub selected: bool,
}

// what there is to draw
pub struct Frame {
	pub rows: Vec<Vec<Span>>,
	pub cursor: Option<(usize, usize, CursorShape)>,   // row, column; None when it is hidden or scrolled away
	pub offset: usize,                                 // lines scrolled up into the history
	pub history: usize,                                // lines there are above the screen
}

#[derive(Clone, PartialEq, Debug)]
pub struct Exit {
	pub code: u32,
	pub signal: Option<String>,
}

impl Exit {
	pub fn ok(&self) -> bool {
		self.code == 0 && self.signal.is_none()
	}
}

impl std::fmt::Display for Exit {
	fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
		match &self.signal {
			Some(s) => write!(f, "stopped: {s}"),
			None => write!(f, "exit code {}", self.code),
		}
	}
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Mods {
	pub ctrl: bool,
	pub alt: bool,
	pub shift: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mouse {
	Press(u8),            // 0 left, 1 middle, 2 right
	Release(u8),
	Drag(u8),
}

// Answers what the terminal itself has to answer, and keeps the rest for `poll`. It is called while the screen is
// locked, so it must not lock it.
#[derive(Clone)]
struct Proxy {
	input: mpsc::Sender<Cow<'static, [u8]>>,
	events: mpsc::Sender<Event>,
	size: Arc<Mutex<Size>>,
}

impl EventListener for Proxy {
	fn send_event(&self, event: Event) {
		match event {
			Event::PtyWrite(s) => {
				let _ = self.input.send(s.into_bytes().into());
			}
			Event::TextAreaSizeRequest(f) => {
				let s = *self.size.lock().unwrap();
				let s = f(WindowSize { num_lines: s.rows, num_cols: s.cols, cell_width: s.cell_w, cell_height: s.cell_h });
				let _ = self.input.send(s.into_bytes().into());
			}
			Event::Title(_) | Event::ResetTitle | Event::ColorRequest(..) | Event::ClipboardStore(..) => {
				let _ = self.events.send(event);
			}
			_ => {}
		}
	}
}

pub struct Terminal {
	pub cmd: Option<String>,        // the command of `:!`; None: a shell to type in
	pub title: Option<String>,      // what the program calls itself
	pub reported: bool,             // the owner has seen that it ended
	term: Arc<FairMutex<Term<Proxy>>>,
	input: mpsc::Sender<Cow<'static, [u8]>>,
	events: mpsc::Receiver<Event>,
	master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,     // None once the program ended
	killer: Box<dyn ChildKiller + Send + Sync>,
	exit: Arc<OnceLock<Exit>>,
	size: Arc<Mutex<Size>>,
	woken: Arc<AtomicBool>,         // `wake` was called and `poll` has not run since: no need to call it again
}

// what `spawn` starts
fn program(cmd: Option<&str>) -> CommandBuilder {
	match cmd {
		Some(cmd) => {
			let (program, args) = shell(cmd);
			let mut c = CommandBuilder::new(program);
			c.args(args);
			c
		}
		#[cfg(not(windows))]
		None => CommandBuilder::new_default_prog(),
		#[cfg(windows)]
		None => {
			let mut c = CommandBuilder::new(powershell());
			c.arg("-NoLogo");
			c
		}
	}
}

// The three threads of a terminal: what is typed goes to the program, what it writes goes to the screen, and the last
// one waits for its end.
fn write_input(input: mpsc::Receiver<Cow<'static, [u8]>>, mut to: Box<dyn Write + Send>) {
	for data in input {
		if to.write_all(&data).and_then(|()| to.flush()).is_err() {
			break;
		}
	}
}

// `_done` is dropped when it is all read
fn read_output(mut out: Box<dyn Read + Send>, term: &FairMutex<Term<Proxy>>, wake: &(dyn Fn() + Send + Sync), _done: mpsc::Sender<()>) {
	let mut parser: Processor = Processor::new();
	let mut buf = vec![0u8; 0x10000];
	loop {
		let n = match out.read(&mut buf) {
			Ok(0) => break,
			Ok(n) => n,
			Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
			Err(_) => break,              // Linux: EIO, nothing has the terminal open any more
		};
		let mut term = term.lock();
		// a program that was stopped halfway through a synchronized update would freeze the screen
		if parser.sync_timeout().sync_timeout().is_some_and(|t| t <= Instant::now()) {
			parser.stop_sync(&mut *term);
		}
		parser.advance(&mut *term, &buf[..n]);
		drop(term);
		wake();
	}
	parser.stop_sync(&mut *term.lock());
}

fn wait_for_end(mut child: Box<dyn Child + Send + Sync>, master: &Mutex<Option<Box<dyn MasterPty + Send>>>, all_read: &mpsc::Receiver<()>) -> Exit {
	let e = match child.wait() {
		Ok(s) => Exit { code: s.exit_code(), signal: s.signal().map(str::to_owned) },
		Err(e) => Exit { code: 1, signal: Some(e.to_string()) },
	};
	// Windows: closing the console ends the reading. It is meant to write out what is left first; it draws only
	// every few milliseconds, so the moment here is there in case it does not.
	#[cfg(windows)]
	std::thread::sleep(Duration::from_millis(100));
	let master = master.lock().unwrap().take();
	drop(master);
	// Unix: something the program left running may keep the terminal open, so this wait has an end.
	let _ = all_read.recv_timeout(Duration::from_millis(500));
	e
}

impl Terminal {
	// `cmd`: a command line for sh, or PowerShell on Windows. None: a shell to type in, the user's own (PowerShell on Windows).
	// `before`: one that has ended, of the same size. The new one goes on below what that shows.
	pub fn spawn(cmd: Option<&str>, before: Option<&Self>, dir: &Path, size: Size, wake: impl Fn() + Send + Sync + 'static) -> Result<Self, String> {
		let size = size.sane();
		let pty = native_pty_system().openpty(size.pty()).map_err(|e| e.to_string())?;
		let mut c = program(cmd);
		c.cwd(dir);
		c.env("TERM", "xterm-256color");
		c.env("COLORTERM", "truecolor");
		c.env("TERM_PROGRAM", "Jot");
		let out = pty.master.try_clone_reader().map_err(|e| e.to_string())?;
		let to = pty.master.take_writer().map_err(|e| e.to_string())?;
		let child = pty.slave.spawn_command(c).map_err(|e| e.to_string())?;
		drop(pty.slave);             // the program has its own; reading ends when that one is closed
		let killer = child.clone_killer();

		let (input, input_rx) = mpsc::channel::<Cow<'static, [u8]>>();
		let (events_tx, events) = mpsc::channel();
		let size = Arc::new(Mutex::new(size));
		let proxy = Proxy { input: input.clone(), events: events_tx, size: size.clone() };
		let config = Config { scrolling_history: HISTORY, ..Config::default() };
		let mut term = Term::new(config, &*size.lock().unwrap(), proxy);
		if let Some(old) = before {
			*term.grid_mut() = old.term.lock().grid().clone();
			term.scroll_display(Scroll::Bottom);
			fresh_line(&mut term, "");
		}
		let term = Arc::new(FairMutex::new(term));
		let master = Arc::new(Mutex::new(Some(pty.master)));
		let exit = Arc::new(OnceLock::new());
		let woken = Arc::new(AtomicBool::new(false));
		let wake: Arc<dyn Fn() + Send + Sync> = {
			let woken = woken.clone();
			Arc::new(move || if !woken.swap(true, Ordering::AcqRel) { wake() })
		};

		std::thread::spawn(move || write_input(input_rx, to));
		let (read_done, all_read) = mpsc::channel();
		std::thread::spawn({
			let (term, wake) = (term.clone(), wake.clone());
			move || read_output(out, &term, &*wake, read_done)
		});
		std::thread::spawn({
			let (term, master, exit) = (term.clone(), master.clone(), exit.clone());
			let show_exit = cmd.is_some();
			move || {
				let e = wait_for_end(child, &master, &all_read);
				if show_exit && !e.ok() {
					fresh_line(&mut term.lock(), &format!("[{e}]\r\n"));
				}
				let _ = exit.set(e);
				wake();
			}
		});
		Ok(Self { cmd: cmd.map(str::to_owned), title: None, reported: false, term, input, events, master, killer, exit, size, woken })
	}

	// Once per redraw, before `frame`: answers what the program asked. Returns text it wants on the clipboard.
	pub fn poll(&mut self, palette: &Palette) -> Option<String> {
		self.woken.store(false, Ordering::Release);
		let mut clip = None;
		while let Ok(e) = self.events.try_recv() {
			match e {
				Event::Title(t) => self.title = Some(t),
				Event::ResetTitle => self.title = None,
				Event::ClipboardStore(_, text) => clip = Some(text),
				Event::ColorRequest(i, f) => {
					let [r, g, b] = palette.numbered(i, self.term.lock().colors());
					self.send(f(Rgb { r, g, b }).into_bytes());
				}
				_ => {}
			}
		}
		clip
	}

	// how it ended, once it has
	pub fn exit(&self) -> Option<&Exit> {
		self.exit.get()
	}

	pub fn size(&self) -> Size {
		*self.size.lock().unwrap()
	}

	pub fn resize(&mut self, size: Size) {
		let size = size.sane();
		if std::mem::replace(&mut *self.size.lock().unwrap(), size) == size {
			return;
		}
		self.term.lock().resize(size);
		if let Some(m) = &*self.master.lock().unwrap() {
			let _ = m.resize(size.pty());
		}
	}

	pub fn frame(&self, palette: &Palette) -> Frame {
		let term = self.term.lock();
		let content = term.renderable_content();
		let (offset, colors) = (content.display_offset, content.colors);
		let mut rows: Vec<Vec<Span>> = vec![Vec::new(); term.screen_lines()];
		for cell in content.display_iter {
			let flags = cell.flags;
			if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
				continue;
			}
			let row = (cell.point.line.0 + offset as i32) as usize;
			let mut fg = palette.color(cell.fg, colors);
			if flags.contains(Flags::DIM) {
				fg = palette.dim(fg);
			}
			let mut bg = palette.color(cell.bg, colors);
			if flags.contains(Flags::INVERSE) {
				std::mem::swap(&mut fg, &mut bg);
			}
			if flags.contains(Flags::HIDDEN) {
				fg = bg;
			}
			let wide = flags.contains(Flags::WIDE_CHAR);
			let mut span = Span {
				col: cell.point.column.0,
				cells: if wide { 2 } else { 1 },
				text: if cell.c == '\t' { ' ' } else { cell.c }.to_string(),
				fg,
				bg: (bg != palette.bg).then_some(bg),
				bold: flags.contains(Flags::BOLD),
				italic: flags.contains(Flags::ITALIC),
				underline: flags.intersects(Flags::ALL_UNDERLINES),
				strike: flags.contains(Flags::STRIKEOUT),
				selected: content.selection.is_some_and(|s| s.contains(cell.point)),
			};
			span.text.extend(cell.zerowidth().into_iter().flatten());
			match rows[row].last_mut() {
				Some(last) if !wide && last.cells == last.text.chars().count() && last.same_look(&span) => {
					last.cells += 1;
					last.text += &span.text;
				}
				_ => rows[row].push(span),
			}
		}
		for row in &mut rows {
			while row.last().is_some_and(Span::blank) {
				row.pop();
			}
		}
		let c = content.cursor;
		let row = c.point.line.0 + offset as i32;
		let shown = c.shape != CursorShape::Hidden && (0..rows.len() as i32).contains(&row) && self.exit().is_none();
		Frame {
			cursor: shown.then_some((row as usize, c.point.column.0, c.shape)),
			rows,
			offset,
			history: term.history_size(),
		}
	}

	// everything it printed that is still in the history, as text (long lines are whole again)
	pub fn text(&self) -> String {
		let term = self.term.lock();
		let s = term.bounds_to_string(Point::new(term.topmost_line(), Column(0)), Point::new(term.bottommost_line(), term.last_column()));
		let s = s.trim_end();
		if s.is_empty() { String::new() } else { format!("{s}\n") }
	}

	// ---------------------------------------------------------------- input

	fn send(&self, bytes: impl Into<Cow<'static, [u8]>>) {
		if self.exit().is_none() {
			let _ = self.input.send(bytes.into());
		}
	}

	// what the user types goes to the end of the text, and is not about a selection any more
	fn typed(&self, bytes: Vec<u8>) {
		if self.exit().is_some() {
			return;
		}
		let mut term = self.term.lock();
		term.scroll_display(Scroll::Bottom);
		term.selection = None;
		drop(term);
		self.send(bytes);
	}

	// text from the keyboard (or an input method)
	pub fn input(&self, text: &str) {
		self.typed(text.as_bytes().to_vec());
	}

	// A key that is not plain text. False: it means nothing to a terminal, or it is text and `input` takes it.
	pub fn key(&self, key: &str, mods: Mods) -> bool {
		let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);
		let Some(bytes) = key_bytes(key, mods, app_cursor) else { return false };
		self.typed(bytes);
		true
	}

	pub fn paste(&self, text: &str) {
		let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
		self.typed(paste_bytes(text, bracketed));
	}

	// ---------------------------------------------------------------- scrolling, mouse, selection, search

	// The mouse wheel over a cell, up is positive: the history scrolls, unless a program with a screen of its own (vim,
	// less, htop) is running. That gets the wheel, or arrow keys when it does not know about mice.
	pub fn wheel(&self, lines: i32, row: usize, col: usize) {
		let mut term = self.term.lock();
		let mode = *term.mode();
		if self.exit().is_some() {             // it may have ended without switching its mouse or its screen off
			term.scroll_display(Scroll::Delta(lines));
		} else if mode.intersects(TermMode::MOUSE_MODE) && mode.contains(TermMode::SGR_MOUSE) {
			let button = if lines > 0 { 64 } else { 65 };
			self.send(format!("\x1b[<{button};{};{}M", col + 1, row + 1).repeat(lines.unsigned_abs() as usize).into_bytes());
		} else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
			let arrow = if lines > 0 { "\x1bOA" } else { "\x1bOB" };
			self.send(arrow.repeat(lines.unsigned_abs() as usize).into_bytes());
		} else {
			term.scroll_display(Scroll::Delta(lines));
		}
	}

	// Shift+PageUp / Shift+PageDown
	pub fn scroll_page(&self, up: bool) {
		self.term.lock().scroll_display(if up { Scroll::PageUp } else { Scroll::PageDown });
	}

	// how many lines there are above the screen, and how many of them it is scrolled up
	pub fn history(&self) -> (usize, usize) {
		let term = self.term.lock();
		(term.history_size(), term.grid().display_offset())
	}

	// the scroll bar: `offset` lines up from the end
	pub fn scroll_to(&self, offset: usize) {
		let mut term = self.term.lock();
		let now = term.grid().display_offset() as i32;
		term.scroll_display(Scroll::Delta(offset as i32 - now));
	}

	// Offers a mouse event to the program. False: it does not want it (or Shift is held), so it selects text.
	pub fn mouse(&self, event: Mouse, row: usize, col: usize, mods: Mods) -> bool {
		let mode = *self.term.lock().mode();
		// (the encodings from before SGR are not spoken: programs have asked for SGR for many years)
		if mods.shift || !mode.intersects(TermMode::MOUSE_MODE) || !mode.contains(TermMode::SGR_MOUSE) || self.exit().is_some() {
			return false;
		}
		let (button, end) = match event {
			Mouse::Press(b) => (b, 'M'),
			Mouse::Release(b) => (b, 'm'),
			Mouse::Drag(_) if !mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) => return true,
			Mouse::Drag(b) => (b + 32, 'M'),
		};
		let button = button + if mods.alt { 8 } else { 0 } + if mods.ctrl { 16 } else { 0 };
		self.send(format!("\x1b[<{button};{};{}{end}", col + 1, row + 1).into_bytes());
		true
	}

	// `clicks`: 1 selects chars, 2 words, 3 lines. `right`: the right half of the cell.
	pub fn select_start(&self, row: usize, col: usize, right: bool, clicks: usize) {
		let ty = match clicks {
			0 | 1 => SelectionType::Simple,
			2 => SelectionType::Semantic,
			_ => SelectionType::Lines,
		};
		let mut term = self.term.lock();
		let p = view_point(&term, row, col);
		term.selection = Some(Selection::new(ty, p, side(right)));
	}

	pub fn select_to(&self, row: usize, col: usize, right: bool) {
		let mut term = self.term.lock();
		let p = view_point(&term, row, col);
		if let Some(s) = &mut term.selection {
			s.update(p, side(right));
		}
	}

	pub fn selected_text(&self) -> Option<String> {
		self.term.lock().selection_to_string().filter(|s| !s.is_empty())
	}

	// Selects the next match (going round at the ends) and scrolls it to the middle. It starts at the selection, or at the cursor.
	pub fn search(&self, re: &regex::Regex, forward: bool) -> bool {
		let mut term = self.term.lock();
		// the text, and where in it every cell starts (alacritty has a search too, but it does not know ^ and $)
		let (mut text, mut cells) = (String::new(), Vec::new());
		for line in term.topmost_line().0..=term.bottommost_line().0 {
			let row = &term.grid()[Line(line)];
			let len = row.line_length();
			for col in 0..len.0 {
				let cell = &row[Column(col)];
				if !cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
					cells.push((text.len(), Point::new(Line(line), Column(col))));
					text.push(cell.c);
					text.extend(cell.zerowidth().into_iter().flatten());
				}
			}
			if len.0 == 0 || !row[len - 1].flags.contains(Flags::WRAPLINE) {
				text.push('\n');
			}
		}
		let from = term.selection.as_ref().and_then(|s| s.to_range(&*term)).map(|r| r.start);
		let at = from.unwrap_or(term.grid().cursor.point);
		let here = cells.iter().find(|c| c.1 >= at).map_or(text.len(), |c| c.0);
		let all: Vec<_> = re.find_iter(&text).filter(|m| !m.as_str().trim_matches('\n').is_empty()).map(|m| (m.start(), m.end())).collect();
		let found = if forward {
			all.iter().find(|m| m.0 > here || (m.0 == here && from.is_none())).or(all.first()).copied()
		} else {
			all.iter().rfind(|m| m.0 < here).or(all.last()).copied()
		};
		let Some((a, b)) = found else { return false };
		let first = cells.partition_point(|c| c.0 < a).min(cells.len() - 1);
		let last = cells.partition_point(|c| c.0 < b).saturating_sub(1).max(first);
		let mut s = Selection::new(SelectionType::Simple, cells[first].1, Side::Left);
		s.update(cells[last].1, Side::Right);
		term.selection = Some(s);
		let offset = (term.screen_lines() as i32 / 2 - cells[first].1.line.0).clamp(0, term.history_size() as i32);
		let now = term.grid().display_offset() as i32;
		term.scroll_display(Scroll::Delta(offset - now));
		true
	}
}

// closing the buffer stops what runs in it, as closing a terminal window does
impl Drop for Terminal {
	fn drop(&mut self) {
		if self.exit().is_none() {
			let _ = self.killer.kill();
		}
	}
}

impl Span {
	fn same_look(&self, o: &Span) -> bool {
		(self.fg, self.bg, self.bold, self.italic, self.underline, self.strike, self.selected)
			== (o.fg, o.bg, o.bold, o.italic, o.underline, o.strike, o.selected)
	}
	fn blank(&self) -> bool {
		self.bg.is_none() && !self.underline && !self.strike && !self.selected && self.text.bytes().all(|b| b == b' ')
	}
}

fn side(right: bool) -> Side {
	if right { Side::Right } else { Side::Left }
}

// a cell of the view (clamped to it) as a place in the text
fn view_point(term: &Term<Proxy>, row: usize, col: usize) -> Point {
	let p = Point::new(row.min(term.screen_lines() - 1), Column(col.min(term.columns() - 1)));
	viewport_to_point(term.grid().display_offset(), p)
}

// write something of Jot's own at the start of a line, in the plain colors
fn fresh_line(term: &mut Term<Proxy>, text: &str) {
	let end = if term.grid().cursor.point.column.0 > 0 { "\r\n" } else { "" };
	let mut parser: Processor = Processor::new();
	parser.advance(term, format!("\x1b[0m{end}{text}").as_bytes());
}

// The program that runs a command line, and its arguments.
#[cfg(not(windows))]
pub fn shell(cmd: &str) -> (PathBuf, Vec<String>) {
	("sh".into(), vec!["-c".to_owned(), cmd.to_owned()])
}

// PowerShell would say 1 for every exit code that is not 0, so the last line passes on the real one.
#[cfg(windows)]
pub fn shell(cmd: &str) -> (PathBuf, Vec<String>) {
	let cmd = format!("{cmd}\nif (!$?) {{ if ($LASTEXITCODE) {{ exit $LASTEXITCODE }} else {{ exit 1 }} }}");
	(powershell(), ["-NoLogo", "-NoProfile", "-Command", &cmd].map(str::to_owned).into())
}

// PowerShell 7 if it is installed, else the 5.1 that comes with Windows.
//  symlink_metadata, because the pwsh.exe of the Microsoft Store is a kind of link that exists() cannot follow
#[cfg(windows)]
fn powershell() -> PathBuf {
	let path = std::env::var_os("PATH").unwrap_or_default();
	std::env::split_paths(&path).map(|dir| dir.join("pwsh.exe")).find(|p| p.is_absolute() && p.symlink_metadata().is_ok()).unwrap_or_else(|| {
		let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
		Path::new(&windows).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe")
	})
}

fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
	let text = text.replace("\r\n", "\r").replace('\n', "\r");
	if bracketed {
		// without the escapes, pasted text cannot end the paste early and have the rest run as if it was typed
		format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
	} else {
		text.into_bytes()
	}
}

// What xterm sends for a key. The names are gpui's: "enter", "up", "f5", "a".
fn key_bytes(key: &str, m: Mods, app_cursor: bool) -> Option<Vec<u8>> {
	let n = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8;
	let alt = |s: &str| if m.alt { format!("\x1b{s}") } else { s.to_owned() };
	// CSI number ~, or CSI number ; mods ~
	let tilde = |code: u8| if n > 1 { format!("\x1b[{code};{n}~") } else { format!("\x1b[{code}~") };
	let letter = |c: char, ss3: bool| match (n > 1, ss3) {
		(true, _) => format!("\x1b[1;{n}{c}"),
		(false, true) => format!("\x1bO{c}"),
		(false, false) => format!("\x1b[{c}"),
	};
	let s = match key {
		"enter" => alt("\r"),
		"tab" if m.shift => "\x1b[Z".to_owned(),
		"tab" => alt("\t"),
		"escape" => alt("\x1b"),
		"backspace" => alt(if m.ctrl { "\x08" } else { "\x7f" }),
		"space" if m.ctrl => alt("\0"),
		"space" if m.alt => "\x1b ".to_owned(),
		"up" => letter('A', app_cursor),
		"down" => letter('B', app_cursor),
		"right" => letter('C', app_cursor),
		"left" => letter('D', app_cursor),
		"home" => letter('H', app_cursor),
		"end" => letter('F', app_cursor),
		"insert" => tilde(2),
		"delete" => tilde(3),
		"pageup" => tilde(5),
		"pagedown" => tilde(6),
		"f1" => letter('P', true),
		"f2" => letter('Q', true),
		"f3" => letter('R', true),
		"f4" => letter('S', true),
		"f5" => tilde(15),
		"f6" => tilde(17),
		"f7" => tilde(18),
		"f8" => tilde(19),
		"f9" => tilde(20),
		"f10" => tilde(21),
		"f11" => tilde(23),
		"f12" => tilde(24),
		_ => {
			let mut chars = key.chars();
			let c = chars.next().filter(|_| chars.next().is_none())?;
			match c.to_ascii_lowercase() {
				l @ ('a'..='z' | '@' | '[' | '\\' | ']' | '^' | '_') if m.ctrl => alt(&((l as u8 & 0x1f) as char).to_string()),
				'/' if m.ctrl => alt("\x1f"),
				_ if m.alt && !m.ctrl => alt(&if m.shift { c.to_uppercase().to_string() } else { c.to_string() }),
				_ => return None,
			}
		}
	};
	Some(s.into_bytes())
}

#[cfg(test)]
mod tests;
