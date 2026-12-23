// The panel below the text, with the terminals in it: `:!`, `:term` and what they do. How it is drawn is in
// view/terminal.rs, how a terminal works in terminal.rs.
//
// The terminals are numbered and stand side by side. One can be hidden, and so can the whole panel: what runs in them
// goes on. While a terminal has the keyboard, `:q`, `:w name`, `:e` and `/` are about it instead of the text.
//
// `:term full` puts one in a buffer instead, where the text would be (`full` in Jot and Doc is its number).

use std::path::Path;

use crate::terminal::{self, ANSI, Palette, Size, Terminal};
use crate::editor::Editor;
use crate::{Doc, Error, Jot, Mode, NO_NAME, key_label, new_id};

pub struct Pane {
	pub n: usize,                // its number: the lowest that was free, and it stays the same
	pub shown: bool,             // it has a place in the panel (while that is open)
	pub full: bool,              // it is in a buffer and not in the panel (then `shown` is false)
	pub term: Terminal,
}

impl Pane {
	pub fn title(&self) -> String {
		let state = match (self.term.exit(), &self.term.title) {
			(Some(e), _) if e.ok() => " (done)".to_owned(),
			(Some(e), _) => format!(" ({e})"),
			(None, Some(title)) if self.term.cmd.is_none() => format!(" ({title})"),
			(None, _) => String::new(),
		};
		format!("{} {}{state}", self.n, self.term.cmd.as_ref().map_or_else(|| "shell".to_owned(), |c| format!("!{c}")))
	}
}

pub struct Panel {
	pub panes: Vec<Pane>,        // in the order of their numbers
	pub open: bool,
	pub focus: bool,             // the keyboard goes to `cur`, not to the text
	cur: usize,                  // the number of the terminal that has, or last had, the keyboard
	pub rows: u16,               // how high it is
	pub size: Size,              // how much fits in it, side to side, as of the last frame
	pub full_size: Size,         // how much fits in the place of the text
}

impl Default for Panel {
	fn default() -> Self {
		Self { panes: Vec::new(), open: false, focus: false, cur: 0, rows: 12, size: Size { rows: 12, ..Size::default() }, full_size: Size::default() }
	}
}

impl Panel {
	pub fn get(&self, n: usize) -> Option<&Pane> {
		self.panes.iter().find(|p| p.n == n)
	}

	// the terminals on screen, left to right
	pub fn visible(&self) -> impl Iterator<Item = &Pane> {
		self.panes.iter().filter(|p| self.open && p.shown)
	}

	pub fn is_visible(&self) -> bool {
		self.visible().next().is_some()
	}

	// the terminal that has the keyboard
	pub fn focused(&self) -> Option<&Pane> {
		self.visible().find(|p| self.focus && p.n == self.cur)
	}

	// show a terminal and give it the keyboard (one in a buffer has it when the panel does not)
	pub fn go_to(&mut self, n: usize) {
		if let Some(p) = self.panes.iter_mut().find(|p| p.n == n) {
			if p.full {
				self.focus = false;
				return;
			}
			if !self.open {
				self.open = true;
			}
			p.shown = true;
			(self.cur, self.focus) = (n, true);
		}
	}

	// the keyboard goes to the panel, if there is one on screen
	pub fn enter(&mut self) -> bool {
		let n = self.visible().find(|p| p.n == self.cur).or(self.visible().next()).map(|p| p.n);
		if let Some(n) = n {
			self.go_to(n);
		}
		n.is_some()
	}

	// the terminal to the right (or left) of the one with the keyboard
	pub fn step(&mut self, right: bool) {
		let all: Vec<usize> = self.visible().map(|p| p.n).collect();
		let Some(i) = all.iter().position(|n| *n == self.cur) else { return };
		self.go_to(all[if right { (i + 1).min(all.len() - 1) } else { i.saturating_sub(1) }]);
	}

	// The next (or previous) terminal of the panel, wrapping around. One that is out of sight takes the place of this one.
	pub fn cycle(&mut self, forward: bool) {
		let all: Vec<usize> = self.panes.iter().filter(|p| !p.full).map(|p| p.n).collect();
		let Some(i) = all.iter().position(|n| *n == self.cur) else { return };
		let next = all[if forward { i + 1 } else { i + all.len() - 1 } % all.len()];
		if !self.get(next).is_some_and(|p| p.shown) {
			self.panes.iter_mut().filter(|p| p.n == all[i]).for_each(|p| p.shown = false);
		}
		self.go_to(next);
	}

	// Hide or show all of it. The terminals that were on screen come back.
	fn toggle(&mut self) {
		if self.is_visible() {
			(self.open, self.focus) = (false, false);
		} else {
			self.open = true;
			if !self.is_visible() {
				self.panes.iter_mut().for_each(|p| p.shown = !p.full);
			}
			self.enter();
		}
	}

	// `n` leaves the screen: the keyboard goes to its neighbor, or back to the text
	fn hide(&mut self, n: usize) {
		let had = self.focus && self.cur == n;
		let next = self.visible().filter(|p| p.n != n).min_by_key(|p| p.n.abs_diff(n)).map(|p| p.n);
		if let Some(p) = self.panes.iter_mut().find(|p| p.n == n) {
			p.shown = false;
		}
		match next {
			Some(next) if had => self.go_to(next),
			Some(_) => {}
			None => (self.open, self.focus) = (false, false),
		}
	}

	// ends what runs in it
	pub fn close(&mut self, n: usize) {
		self.hide(n);
		self.panes.retain(|p| p.n != n);
	}

	fn add(&mut self, n: usize, term: Terminal) {
		if !self.open {                   // only this one: the others stay out of sight until they are asked for
			self.panes.iter_mut().for_each(|p| p.shown = false);
		}
		self.insert(Pane { n, shown: true, full: false, term });
		self.go_to(n);
	}

	fn insert(&mut self, p: Pane) {
		let at = self.panes.partition_point(|q| q.n < p.n);
		self.panes.insert(at, p);
	}

	fn free(&self) -> usize {
		(1..).find(|n| self.get(*n).is_none()).expect("there are not that many")
	}
}

impl Jot {
	// the terminal that has the keyboard, in the panel or in the current buffer
	pub fn pane(&self) -> Option<&Pane> {
		self.panel.focused().or_else(|| self.panel.get(self.full?))
	}

	// what the commands are about, if it is not the text
	pub fn term(&self) -> Option<&Terminal> {
		self.pane().map(|p| &p.term)
	}

	// :!cmd runs it in a terminal, :!! runs the last one again, :! goes to the shell (or starts one)
	pub fn terminal_cmd(&mut self, cmd: &str) {
		if !self.source_stack.is_empty() {
			return self.error_log(Error::ShellInSource);   // a sourced file could be someone else's
		}
		match cmd {
			"" => match self.panel.panes.iter().find(|p| !p.full && p.term.cmd.is_none()).map(|p| p.n) {
				Some(n) => self.panel.go_to(n),
				None => self.open_terminal(None, None),
			},
			"!" if self.last_shell.is_empty() => self.error_log(Error::ShellUsage),
			"!" => self.open_terminal(Some(&self.last_shell.clone()), None),
			_ => self.open_terminal(Some(cmd), None),
		}
	}

	// :term hides the panel or brings it back, :term 2 does that with one terminal (and starts it if there is none),
	// :term new starts another shell, :term full does it in a buffer
	pub fn term_cmd(&mut self, arg: &str) {
		if !self.source_stack.is_empty() {
			return self.error_log(Error::ShellInSource);
		}
		match arg.trim() {
			"" if self.panel.panes.iter().all(|p| p.full) => self.open_terminal(None, None),
			"" => self.panel.toggle(),
			"new" => self.open_terminal(None, None),
			arg if arg.split_whitespace().next() == Some("full") => self.full_cmd(arg["full".len()..].trim()),
			arg => match arg.parse::<usize>() {
				Ok(n @ 1..=99) if self.panel.get(n).is_some_and(|p| p.full) => self.show_full(n),
				Ok(n @ 1..=99) if self.panel.visible().any(|p| p.n == n) => self.panel.hide(n),
				Ok(n @ 1..=99) if self.panel.get(n).is_some() => {
					if !self.panel.open {
						self.panel.panes.iter_mut().for_each(|p| p.shown = false);
					}
					self.panel.go_to(n);
				}
				Ok(n @ 1..=99) => self.open_terminal(None, Some(n)),
				_ => self.error_log(Error::WrongArgument { arg: arg.to_owned(), cmd: "term".to_owned() }),
			},
		}
	}

	// :mode edit, :mode command, :mode terminal and :mode window. In the mode that is asked for already, nothing changes.
	pub fn mode_cmd(&mut self, arg: &str) {
		match arg {
			"command" if self.mode == Mode::Command && !self.cmd.is_empty() => {}      // what is being typed stays
			"command" => self.set_mode(Mode::Command),
			"edit" | "terminal" | "window" => {
				if self.mode == Mode::Command {
					self.set_mode(Mode::Edit);
				}
				match arg {
					"edit" => self.go_to_text(),
					"terminal" => self.go_to_terminal(),
					_ => self.next_window(),
				}
			}
			_ => {
				self.set_mode(Mode::Edit);
				self.error_log(Error::WrongArgument { arg: arg.to_owned(), cmd: "mode (edit, command, terminal or window)".to_owned() });
			}
		}
	}

	// the keyboard goes to the text; from a terminal in a buffer that is the nearest buffer before it with text
	fn go_to_text(&mut self) {
		self.focus_text();
		if self.full.is_none() {
			return;
		}
		let n = self.docs.len();
		match (1..n).map(|d| (self.cur + n - d) % n).find(|&i| self.doc_full(i).is_none()) {
			Some(i) => self.switch_to(i),
			None => self.add_doc(Doc { ed: Editor::new(), id: new_id(), filename: NO_NAME.to_owned(), dirty: false, loading: None, full: None }),
		}
	}

	// The keyboard goes to a terminal: the one that had it last in the panel (which opens if it is closed), else one
	// in a buffer. The first time it starts a shell.
	fn go_to_terminal(&mut self) {
		if !self.source_stack.is_empty() {
			return self.error_log(Error::ShellInSource);
		}
		if self.pane().is_some() {
			return;
		}
		if self.panel.panes.iter().any(|p| !p.full) {
			if !self.panel.enter() {
				self.panel.toggle();
			}
		} else if let Some(n) = self.panel.panes.first().map(|p| p.n) {
			self.show_full(n);
		} else {
			self.open_terminal(None, None);
		}
	}

	// the shortcut that goes to a mode, for messages; `other` works without one
	fn mode_key(&self, mode: &str, other: &str) -> String {
		self.keymap.iter().find(|k| k.1 == format!(":mode {mode}<CR>")).map_or_else(|| other.to_owned(), |k| key_label(&k.0))
	}

	// :kill ends the terminal that has the keyboard, or else the one that had it last; :kill 2 and :kill all
	pub fn kill_cmd(&mut self, arg: &str) {
		if !self.source_stack.is_empty() {
			return self.error_log(Error::ShellInSource);
		}
		let p = &self.panel;
		let which: Vec<usize> = match arg.trim() {
			"" => self.pane().or_else(|| p.visible().find(|q| q.n == p.cur)).or_else(|| p.visible().next()).map(|q| q.n).into_iter().collect(),
			"all" => p.panes.iter().map(|q| q.n).collect(),
			arg => match arg.parse().ok().filter(|n| p.get(*n).is_some()) {
				Some(n) => vec![n],
				None => return self.error_log(Error::WrongArgument { arg: arg.to_owned(), cmd: "kill".to_owned() }),
			},
		};
		for n in &which {
			self.end(*n);
		}
		self.cmd = match which[..] {
			[] => "no terminal on screen (:kill 2 ends terminal 2, :kill all ends all)".to_owned(),
			[n] => format!("terminal {n} closed"),
			_ => format!("{} terminals closed", which.len()),
		};
	}

	// closes a terminal, and its buffer if it has one
	fn end(&mut self, n: usize) {
		self.panel.close(n);
		if let Some(i) = (0..self.docs.len()).find(|&i| self.doc_full(i) == Some(n)) {
			self.remove_doc(i);
		}
	}

	// Enter, where a command has ended: a shell takes over, below the output
	pub fn go_on(&mut self) {
		let Some((n, size)) = self.pane().map(|p| (p.n, p.term.size())) else { return };
		if let Some(term) = self.start(None, Some(n), size) {
			self.panel.panes.iter_mut().find(|p| p.n == n).expect("it was just found").term = term;
		}
	}

	// :term full starts a shell, :term full cmd runs a command, and :term full 2 takes terminal 2 out of the panel
	fn full_cmd(&mut self, arg: &str) {
		let n = arg.parse::<usize>().ok().filter(|n| self.panel.get(*n).is_some());
		let n = match n {
			Some(n) => n,
			None => {
				let cmd = arg.strip_prefix('!').unwrap_or(arg).trim();
				let Some(term) = self.start(Some(cmd).filter(|c| !c.is_empty()), None, self.panel.full_size) else { return };
				let n = self.panel.free();
				self.panel.insert(Pane { n, shown: false, full: true, term });
				n
			}
		};
		self.show_full(n);
	}

	// go to the buffer of a terminal, or give it one
	fn show_full(&mut self, n: usize) {
		if let Some(i) = (0..self.docs.len()).find(|&i| self.doc_full(i) == Some(n)) {
			return self.switch_to(i);
		}
		self.panel.hide(n);
		if let Some(p) = self.panel.panes.iter_mut().find(|p| p.n == n) {
			p.full = true;
		}
		if !self.pristine() {
			self.add_doc(Doc { ed: Editor::new(), id: new_id(), filename: NO_NAME.to_owned(), dirty: false, loading: None, full: None });
		}
		self.full = Some(n);
		self.ed.readonly = true;          // there is no text in it, and none is going to be
		self.focus_text();
	}

	// what ran in a buffer's terminal runs again
	pub fn rerun(&mut self, cmd: &str) {
		match self.pane().filter(|p| p.full).map(|p| p.n) {
			Some(n) => {
				if let Some(term) = self.start(Some(cmd), None, self.panel.full_size) {
					self.panel.panes.iter_mut().find(|p| p.n == n).expect("it was just found").term = term;
				}
			}
			None => self.open_terminal(Some(cmd), None),
		}
	}

	// `before`: the terminal that it takes over from (Terminal::spawn)
	fn start(&mut self, cmd: Option<&str>, before: Option<usize>, size: Size) -> Option<Terminal> {
		let wake = self.wake.clone();
		let before = before.and_then(|n| self.panel.get(n)).map(|p| &p.term);
		let term = Terminal::spawn(cmd, before, Path::new(&self.work_dir), size, move || wake.now())
			.map_err(|e| self.error_log(Error::ShellFailed(e))).ok()?;
		if let Some(cmd) = cmd {
			self.last_shell = cmd.to_owned();
		}
		self.cancel_search();
		self.show_ls = false;
		self.cmd = format!("terminal: {} goes back to the text, {} opens the command bar", self.mode_key("edit", "a click"), self.mode_key("command", "ctrl+g"));
		Some(term)
	}

	// A command takes the place of one that has ended, so that they do not pile up. Those that still run are left alone.
	fn open_terminal(&mut self, cmd: Option<&str>, n: Option<usize>) {
		// As wide as it is going to be: when a terminal gets narrower, what it has shown moves up and out of sight.
		// (One that takes the place of another has room for one more this way, and then gets a little wider.)
		let size = Size { cols: self.panel.size.cols / (self.panel.visible().count() as u16 + 1), ..self.panel.size };
		let Some(term) = self.start(cmd, None, size) else { return };
		let p = &mut self.panel;
		let ended = |p: &&Pane| !p.full && p.term.exit().is_some();
		let old = p.focused().filter(ended).or_else(|| p.panes.iter().find(ended)).map(|p| p.n).filter(|_| cmd.is_some());
		match old {
			Some(n) => {
				if !p.open {
					p.panes.iter_mut().for_each(|p| p.shown = false);
				}
				p.panes.iter_mut().find(|p| p.n == n).expect("it was just found").term = term;
				p.go_to(n);
			}
			None => {
				let n = n.unwrap_or_else(|| p.free());
				p.add(n, term);
			}
		}
	}

	// Called every frame, for the terminals that are hidden too: they have questions to answer, and may end.
	// Returns text that a program wants on the clipboard.
	pub fn poll_terminals(&mut self) -> Option<String> {
		let palette = self.term_palette();
		let here = self.pane().map(|p| p.n);
		let leave = self.mode_key("edit", "a click on the text");
		let (mut clip, mut msg, mut gone) = (None, None, Vec::new());
		for p in &mut self.panel.panes {
			let t = &mut p.term;
			clip = t.poll(&palette).or(clip);
			let Some(exit) = t.exit().cloned().filter(|_| !t.reported) else { continue };
			t.reported = true;
			msg = Some(match &t.cmd {
				Some(cmd) => {
					let keys = if here == Some(p.n) { format!(" (Enter goes on with a shell here, {leave} leaves it)") } else { String::new() };
					format!("!{cmd}: {}{keys}", if exit.ok() { "done".to_owned() } else { exit.to_string() })
				}
				None => {
					gone.push(p.n);           // `exit` in a shell closes it
					format!("shell {} ended{}", p.n, if exit.ok() { String::new() } else { format!(" ({exit})") })
				}
			});
		}
		for n in gone {
			self.end(n);
		}
		if let Some(msg) = msg.filter(|_| self.mode == Mode::Edit) {      // not over a command that is being typed
			self.cmd = msg;
		}
		clip
	}

	// a little darker than the text, so that you see where it ends
	pub fn term_background(&self) -> gpui::Rgba {
		let c = self.theme.background;
		gpui::Rgba { r: c.r * 0.8, g: c.g * 0.8, b: c.b * 0.8, a: c.a }
	}

	pub fn term_palette(&self) -> terminal::Palette {
		let rgb = |c: gpui::Rgba| [c.r, c.g, c.b].map(|v| (v * 255.0).round() as u8);
		Palette { fg: rgb(self.theme.font), bg: rgb(self.term_background()), cursor: rgb(self.theme.caret), ansi: ANSI }
	}
}
