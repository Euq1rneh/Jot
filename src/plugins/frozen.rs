// jot.run with `wait`: Jot stands still until the program is done, as Neovim does for vim.system(...):wait(). And the end
// of Jot, which waits for that.
//
// The window goes on drawing, but it hands no input over: view.rs keeps the keys that are pressed meanwhile for
// afterwards, except for Ctrl+C, which stops the program. No other code of a plugin runs either.

use std::time::{Duration, Instant};

use super::{Event, Running};
use crate::Jot;

const SAY_AFTER: Duration = Duration::from_millis(300);      // most programs are done sooner: no flicker for those
pub const TIMED_OUT: i32 = 124;                              // the exit code Neovim gives, and the `timeout` program

pub struct Frozen {
	n: i64,                      // the jot.run
	program: String,
	since: Instant,
	until: Option<Instant>,
}

impl Frozen {
	pub fn is(&self, n: i64) -> bool {
		self.n == n
	}
}

impl Jot {
	pub fn frozen(&self) -> bool {
		self.plugins.frozen.is_some()
	}

	pub fn freeze(&mut self, n: i64, program: &str, time: Option<Duration>) {
		let since = Instant::now();
		self.plugins.frozen = Some(Frozen { n, program: program.to_owned(), since, until: time.map(|t| since + t) });
		self.wake.now();
	}

	// what the command bar says meanwhile
	pub fn frozen_label(&self) -> Option<String> {
		let f = self.plugins.frozen.as_ref().filter(|f| f.since.elapsed() >= SAY_AFTER)?;
		Some(format!("waiting for {}, Ctrl+C stops it", f.program))
	}

	// Goes on when the program is done or its time is up. False: not yet.
	pub(super) fn thaw(&mut self) -> bool {
		let Some(f) = &self.plugins.frozen else { return true };
		let (n, now) = (f.n, Instant::now());
		if let Some(i) = self.plugins.finished.iter().position(|d| d.0 == n) {
			let (_, code) = self.plugins.finished.remove(i);
			self.plugins.frozen = None;
			self.program_done(n, code);
		} else if f.until.is_some_and(|t| t <= now) {
			self.plugins.frozen = None;
			self.stop_program(n);
			self.program_done(n, TIMED_OUT);
		} else {
			let say = Some(f.since + SAY_AFTER).filter(|t| *t > now);
			if let Some(next) = say.into_iter().chain(f.until).min() {
				self.wake.after(next - now + Duration::from_millis(1));
			}
			return false;
		}
		true
	}

	// Ctrl+C: the program is stopped, and jot.run fails with "interrupted"
	pub fn interrupt(&mut self) {
		if let Some(f) = self.plugins.frozen.take() {
			self.stop_program(f.n);
			self.plugins.running.retain(|r| r.n != f.n);
			self.go_on_with(("done", f.n));
		}
	}

	fn stop_program(&mut self, n: i64) {
		if let Some(r) = self.plugins.running.iter().find(|r| r.n == n) {
			r.kill();
		}
	}

	pub(super) fn program_done(&mut self, n: i64, code: i32) {
		if let Some(i) = self.plugins.running.iter().position(|r| r.n == n) {
			let r: Running = self.plugins.running.remove(i);
			self.go_on_with(("done", n, code, r.out.text(), r.err.text()));
		}
	}

	// Jot is going to close (`close` is set, nothing can refuse any more): can the window go now? Code that runs after a
	// save, at "close" (of each buffer) or at "quit" comes first, and is waited for as far as it asks for that.
	pub fn may_close(&mut self) -> bool {
		self.poll_save(true);
		self.poll_plugins();
		if !self.frozen() && !std::mem::replace(&mut self.plugins.quit_told, true) {
			for i in 0..self.docs.len() {
				self.event("close", i);          // they are still there, so its code can read them
			}
			let path = self.doc_file(self.cur).unwrap_or_default();
			self.plugins.events.push_back(Event { what: "quit", id: self.edit_id, path, chain: ",".to_owned() });
			self.poll_plugins();
		}
		if self.frozen() {
			return false;
		}
		self.disk.wait();                        // a recovery file that is not deleted would be offered at the next start
		true
	}
}
