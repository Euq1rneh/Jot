//! A folder in a buffer (:e folder), after Vim's netrw: Enter opens what the caret is on, Backspace goes up.
//!
//! Like the tutor, such a buffer is known by its file name: only a folder's ends in "/". The text is the listing and
//! nothing else is stored, so the entry at the caret is read from the text:
//!
//!   ../               the folder above, unless there is none
//!   src/              the folders, then the files
//!   Cargo.toml
//!
//! Which folder it is stands in the status bar.

use std::fs;
use std::path::Path;

use crate::buffer::Buffer;
use crate::editor::Editor;
use crate::{Doc, Error, Jot, Message, new_id, path_key};

impl Jot {
	pub fn in_folder(&self) -> bool {
		self.filename.ends_with('/')
	}

	// The list of a folder that is not the current buffer any more. It does not stay open.
	pub fn is_left_list(&self, i: usize) -> bool {
		i != self.cur && self.doc_path(i).ends_with('/')
	}

	pub fn close_left_lists(&mut self) {
		while let Some(i) = (0..self.docs.len()).find(|&i| self.is_left_list(i)) {
			self.remove_doc(i);
		}
	}

	// Esc: close the list and go back to where it was opened
	pub fn leave_folder(&mut self) {
		self.remove_doc(self.cur);
		if let Some(i) = (0..self.docs.len()).find(|&i| self.doc_id(i) == self.before_list) {
			self.switch_to(i);
		}
		self.announce_buffer();
	}

	fn entry(&self) -> String {
		self.ed.buf.line_text(self.ed.buf.line_col(self.ed.caret).0).into_owned()
	}

	// List `dir` (an absolute path with "/") with the caret on the entry `at`. In a folder's buffer the new list takes the
	// place of the old one. A folder that is open already is listed again, and the caret stays on its entry.
	pub fn open_folder(&mut self, dir: &str, at: Option<String>) {
		let mut dir = dir.to_owned();
		if !dir.ends_with('/') {
			dir.push('/');
		}
		let entries = match fs::read_dir(&dir) {
			Ok(e) => e,
			Err(e) => return self.error_log(Error::FileSystemError(e.to_string())),
		};
		let mut list: Vec<(bool, String)> = entries.flatten().map(|e| {
			let is_file = !e.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink() && e.path().is_dir());
			(is_file, format!("{}{}", e.file_name().to_string_lossy(), if is_file { "" } else { "/" }))
		}).collect();
		list.sort_by_cached_key(|(is_file, name)| (*is_file, name.to_lowercase()));
		let files = list.iter().filter(|e| e.0).count();
		let folders = list.len() - files;

		let mut lines: Vec<String> = Path::new(&dir).parent().map(|_| "../".to_owned()).into_iter().collect();
		let first = lines.len();
		lines.extend(list.into_iter().map(|e| e.1));

		self.panel.focus = false;
		self.cancel_search();
		if !self.in_folder() {
			self.before_list = self.edit_id;
		}
		let key = path_key(Path::new(&dir));
		let open = (0..self.docs.len()).find(|&i| path_key(Path::new(&self.doc_path(i))) == key);
		if let Some(i) = open {
			self.switch_to(i);
		} else if !self.in_folder() && !self.pristine() {
			self.add_doc(Doc { ed: Editor::new(), id: new_id(), filename: String::new(), dirty: false, loading: None, full: None });
		}
		let at = at.or_else(|| open.map(|_| self.entry()));
		let line = at.and_then(|at| lines.iter().position(|l| *l == at)).unwrap_or(if lines.len() > first { first } else { 0 });

		// it ends in an empty line: that is where a click below the list goes
		self.ed.load(Buffer::from_text(&(lines.join("\n") + "\n")));
		self.ed.readonly = true;
		self.ed.goto_line(line + 1);
		self.filename = dir.clone();
		self.loading = None;
		self.swap_stale = false;
		self.message_log(Message::Folder { path: dir, folders, files });
	}

	// Enter, or a double click
	pub fn open_entry(&mut self) {
		let entry = self.entry();
		if entry.is_empty() {
			return;
		}
		if entry == "../" {
			return self.folder_up();
		}
		let path = format!("{}{entry}", self.filename);
		if entry.ends_with('/') {
			self.open_folder(&path, None);
		} else if Path::new(&path).exists() {
			self.open_file(Path::new(&path), false);
		} else {
			self.error_log(Error::NoSuchFile(path));      // deleted since it was listed: not a new file
		}
	}

	// Backspace or "-": the folder above, with the caret on the one we come from
	pub fn folder_up(&mut self) {
		let here = self.filename.clone();
		if let Some(up) = Path::new(&here).parent() {
			let name = self.doc_name(self.cur);
			self.open_folder(&up.to_string_lossy(), Some(name));
		}
	}
}

#[cfg(test)]
mod tests {
	use crate::buffer::Buffer;
	use crate::{Jot, new_jot};
	use std::fs;

	fn line(j: &Jot) -> String {
		j.entry()
	}

	#[test]
	fn a_folder_is_listed_walked_and_left() {
		let dir = std::env::temp_dir().join("jot_folder_test");
		let _ = fs::remove_dir_all(&dir);
		fs::create_dir_all(dir.join("sub.rs/ deep ")).unwrap();
		fs::create_dir_all(dir.join("Zoo")).unwrap();
		for f in ["b.txt", "A.txt", "sub.rs/inner.txt"] {
			fs::write(dir.join(f), "text\n").unwrap();
		}
		let root = dir.to_string_lossy().replace('\\', "/");
		let mut j = new_jot();
		j.work_dir = root.clone();

		j.run(":e .");
		let list = |j: &Jot| j.ed.buf.slice_string(0, 9999);
		assert_eq!(list(&j), "../\nsub.rs/\nZoo/\nA.txt\nb.txt\n");      // folders first, any case
		assert_eq!((j.docs.len(), line(&j).as_str(), j.doc_name(0).as_str()), (1, "sub.rs/", "jot_folder_test/"));
		assert!(j.cmd.contains("2 folders, 2 files"), "{}", j.cmd);

		// in and out again: the same buffer, and the caret is on the folder we were in
		j.open_entry();
		assert_eq!(list(&j), "../\n deep /\ninner.txt\n");
		j.open_entry();                                    // blanks around a name are part of it
		assert_eq!(j.filename, format!("{root}/sub.rs/ deep /"));
		assert_eq!(line(&j), "../");                       // an empty folder
		j.open_entry();
		assert_eq!(line(&j), " deep /");
		j.folder_up();
		assert_eq!((j.docs.len(), line(&j).as_str()), (1, "sub.rs/"));

		// a file takes the place of the list; :e in a list reads the folder again and keeps the caret where it was
		j.ed.goto_line(5);
		j.open_entry();
		j.close_left_lists();
		assert_eq!((j.docs.len(), j.filename.clone(), list(&j).as_str()), (1, format!("{root}/b.txt"), "text\n"));
		j.run(&format!(":e {root}"));
		j.ed.goto_line(5);
		fs::write(dir.join("aa.txt"), "").unwrap();
		j.run(&format!(":e {root}"));                      // open already: the same list, with what is new
		assert_eq!((j.docs.len(), j.cur, line(&j).as_str()), (2, 1, "b.txt"));
		assert!(list(&j).contains("A.txt\naa.txt\nb.txt"));

		// what is gone by now does not become a new file, and the empty last line is nothing
		fs::remove_file(dir.join("b.txt")).unwrap();
		j.open_entry();
		assert!(j.cmd.starts_with("E: ") && j.docs.len() == 2, "{}", j.cmd);
		j.ed.goto_line(usize::MAX);
		j.cmd.clear();
		j.open_entry();
		assert_eq!((j.cmd.as_str(), j.docs.len()), ("", 2));
	}

	#[test]
	fn a_folder_is_never_written_and_never_in_the_way() {
		let mut j = new_jot();
		j.ed.load(Buffer::from_text("text"));
		j.run(":e /");
		assert!(!j.write("") && !j.any_dirty());
		j.run(":e nowhere/");
		assert!(j.cmd.starts_with("E: Could not find"), "{}", j.cmd);
		assert!(j.in_folder());
		j.run(":wq");
		assert_eq!((j.docs.len(), j.in_folder()), (1, false));
		j.run(":e /");
		assert_eq!(j.docs.len(), 2);
		j.folder_up();                                     // nothing above the root
		assert!(j.in_folder() && j.filename.len() <= 3);
	}
}
