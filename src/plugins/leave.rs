// jot.on("leave"): before another buffer is shown (BufLeave in Neovim). By the time a frame notices, Jot has gone to the
// other buffer already, so for these functions it goes back for a moment: jot.buf() and jot.cmd("w") are about the one
// that is left. Nothing has been drawn yet, and nothing hears of these moves.

use std::collections::VecDeque;

use super::Event;
use crate::{Jot, is_page};

pub struct Leaving {
	id: u64,
	path: String,
	chain: String,
	to: u64,
	flags: (bool, bool),         // of the buffer to go to, see edit_doc
	calls: VecDeque<i64>,
}

impl Jot {
	pub(super) fn leave(&mut self, e: Event, calls: VecDeque<i64>) {
		let to = self.edit_id;
		let Some(i) = (0..self.docs.len()).find(|&i| self.doc_id(i) == e.id).filter(|_| !calls.is_empty()) else { return };
		let flags = (self.swap_stale, self.show_ls);
		if i != self.cur {
			self.put_aside(i);
		}
		self.plugins.leaving = Some(Leaving { id: e.id, path: e.path, chain: e.chain, to, flags, calls });
		self.go_on_leaving();
	}

	pub(super) fn go_on_leaving(&mut self) {
		while !self.frozen() && self.plugins.saving.is_none() {
			let Some(l) = &mut self.plugins.leaving else { return };
			if let Some(n) = l.calls.pop_front() {
				let args = ("event", n, l.id.to_string(), l.path.clone(), l.chain.clone());
				self.go_on_with(args);
				continue;
			}
			let (to, flags) = (l.to, l.flags);
			if let Some(i) = (0..self.docs.len()).find(|&i| self.doc_id(i) == to && i != self.cur) {
				if self.swap_stale && !is_page(&self.filename) {
					self.write_swap();
				}
				self.put_aside(i);
				(self.swap_stale, self.show_ls) = flags;
			}
			self.plugins.leaving = None;
		}
	}
}
