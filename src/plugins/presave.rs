// jot.on("presave"): a command that saves waits for these functions, which can still change the text (BufWritePre in
// Neovim). As far as a function asks Jot to wait (jot.run with `wait`), the command goes on in a later frame.
// Autosave does not ask: the text would change under the fingers of whoever types.

use std::collections::VecDeque;

use super::Handler;
use crate::Jot;

pub struct Saving {
	line: String,                // the command
	id: Option<u64>,             // the buffer that it saves, if it is only this one
	calls: VecDeque<(i64, String, String)>,      // the functions to run: number, buffer, the file it is saved to
	chain: String,
	failed: Option<String>,      // the first error: the text is saved as it is
}

impl Jot {
	// `line` is ":name arg". True: it is done, or will be when the functions are.
	pub fn before_save(&mut self, line: &str, name: &str, arg: &str) -> bool {
		let chain = self.plugins.chain.clone();
		let known = |h: &&Handler| h.event == "presave" && !chain.contains(&format!(",{},", h.n));
		let numbers: Vec<i64> = self.plugins.handlers.iter().filter(known).map(|h| h.n).collect();
		if numbers.is_empty() || self.plugins.saving.is_some() {
			return false;
		}
		self.poll_save(true);
		// what will be refused is left alone
		let force = name.ends_with('!');
		let one = name.starts_with('w') && !name.contains('a');
		let mut files = Vec::new();
		if one {
			if self.output_index() == Some(self.cur) || self.in_folder() || self.term().is_some() {
				return false;
			}
			match self.save_target(arg, false, force) {
				Some((full, unnamed, same_file)) if unnamed || same_file => files.push((self.edit_id, full.to_string_lossy().replace('\\', "/"))),
				_ => return false,
			}
		} else {
			for i in (0..self.docs.len()).filter(|&i| self.doc_dirty(i)) {
				let buf = self.docs[i].as_ref().map_or(&self.ed.buf, |d| &d.ed.buf);
				if let Some(path) = self.doc_file(i).filter(|p| force || !buf.changed_outside(std::path::Path::new(p))) {
					files.push((self.doc_id(i), path));
				}
			}
		}
		let calls = files.iter().flat_map(|(id, path)| numbers.iter().map(move |n| (*n, id.to_string(), path.clone()))).collect();
		self.cmd.clear();
		self.plugins.saving = Some(Saving { line: line.to_owned(), id: one.then_some(self.edit_id), calls, chain, failed: None });
		self.go_on_saving();
		true
	}

	pub(super) fn go_on_saving(&mut self) {
		loop {
			let Some(s) = &mut self.plugins.saving else { return };
			if let Some(e) = self.cmd.strip_prefix("E: ") {
				s.failed.get_or_insert(e.to_owned());
				self.cmd.clear();
			}
			if self.plugins.frozen.is_some() {
				return;
			}
			let Some((n, id, path)) = s.calls.pop_front() else { break };
			let chain = s.chain.clone();
			self.run_lua(("event", n, id, path, chain));
		}
		let Some(Saving { line, id, chain, failed, .. }) = &self.plugins.saving else { return };
		let (line, id, chain, failed) = (line.clone(), *id, chain.clone(), failed.clone());
		// a function may have gone to another buffer
		if let Some(id) = id.filter(|id| *id != self.edit_id) {
			match (0..self.docs.len()).find(|&i| self.doc_id(i) == id) {
				Some(i) => self.switch_to(i),
				None => {
					self.plugins.saving = None;
					self.cmd = "E: not saved, a plugin has closed the buffer".to_owned();
					return;
				}
			}
		}
		self.caused_by(&chain, |j| j.run(&line));            // `saving` is still there, so it does not ask again
		self.plugins.saving = None;
		if let Some(e) = failed.filter(|_| !self.cmd.starts_with("E: ")) {
			self.cmd = format!("{} | {e}", self.cmd);
		}
	}
}
