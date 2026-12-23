//! Creating, renaming and deleting files and folders: jot.create, jot.rename and jot.delete. The keys % d R D in a folder's
//! list (folder.rs) are netrw's. They ask first, so they run as Lua (folder_key in config/prelude.lua).

use std::fs::{self, File};
use std::path::Path;

use crate::lsp::{self, FileOp};
use crate::{Jot, simplify};

fn text_of(path: &Path) -> String {
	path.to_string_lossy().replace('\\', "/")
}

// Windows would make "notes: today" a hidden part of a file "notes"
fn good_name(path: &Path) -> Result<(), String> {
	if cfg!(windows) && path.file_name().is_some_and(|n| n.to_string_lossy().contains(':')) {
		return Err(format!("{}: a name cannot have a ':' in it", path.display()));
	}
	Ok(())
}

impl Jot {
	pub fn change_file(&mut self, what: &str, a: &str, b: &str) -> Result<(), String> {
		let path = simplify(&self.resolve(a));         // without a "/" at the end: a link is the link, and not what it leads to
		match what {
			"create" => self.create(&path, a.ends_with(['/', '\\'])),
			"rename" => {
				let to = simplify(&self.resolve(b));
				good_name(&to)?;
				self.not_above_work_dir(&path)?;
				// open buffers go along, with what is not saved in them
				self.apply_ops(vec![FileOp::Rename { from: text_of(&path), to: text_of(&to) }]).map(|_| ())
			}
			_ => self.delete(&path),
		}
	}

	// with the folders above it, and never over something that is there
	fn create(&mut self, path: &Path, folder: bool) -> Result<(), String> {
		good_name(path)?;
		if path.symlink_metadata().is_ok() {
			return Err(format!("{} exists already", path.display()));
		}
		if self.doc_at(&text_of(path)).is_some() {
			return Err(format!("{} is open already, :w there creates it", path.display()));
		}
		let above = if folder { Some(path) } else { path.parent() };
		above.map_or(Ok(()), fs::create_dir_all)
			.and_then(|_| if folder { Ok(()) } else { File::create_new(path).map(|_| ()) })
			.map_err(|e| format!("cannot create {}: {e}", path.display()))
	}

	// A buffer with the file stays open, as in Neovim, so :w brings it back.
	// ponytail: Jot stands still meanwhile, which a folder with very many files will show. A thread if that hurts
	fn delete(&mut self, path: &Path) -> Result<(), String> {
		self.not_above_work_dir(path)?;
		self.poll_save(true);                          // an autosave on its thread would write it again
		path.symlink_metadata().and_then(|m| {
			if m.is_dir() {
				fs::remove_dir_all(path)               // links in it are removed, not followed
			} else {
				// on Windows a link to a folder is removed like a folder
				fs::remove_file(path).or_else(|e| if m.is_symlink() { fs::remove_dir(path) } else { Err(e) })
			}
		}).map_err(|e| format!("cannot delete {}: {e}", path.display()))
	}

	// "", "..", "/": more often a slip than a wish
	fn not_above_work_dir(&self, path: &Path) -> Result<(), String> {
		let inside = |p: &str| format!("{}/", lsp::key(p).trim_end_matches('/'));
		if inside(&self.work_dir).starts_with(&inside(&text_of(path))) {
			return Err(format!("{} holds the working folder, go to another one first (:cd)", path.display()));
		}
		Ok(())
	}

	// ---------------------------------------------------------------- the keys of a folder's list

	// a character that was typed in the list
	pub fn folder_key(&mut self, key: &str) {
		let name = self.ed.buf.line_text(self.ed.buf.line_col(self.ed.caret).0).into_owned();
		if ["%", "d"].contains(&key) || ["R", "D"].contains(&key) && !name.is_empty() && name != "../" {
			self.call_lua(("folder", key, self.filename.clone(), name));
		}
	}

	// `dir` has changed. The caret goes to the entry `at`, or stays on its line when there is none
	pub fn list_again(&mut self, dir: &str, at: &str) {
		if self.filename != dir {
			return;                                    // the user went on to something else
		}
		let line = self.ed.buf.line_col(self.ed.caret).0 + 1;
		self.open_folder(dir, Some(at.to_owned()));
		let here = |j: &Jot| j.ed.buf.line_text(j.ed.buf.line_col(j.ed.caret).0).into_owned();
		if here(self) != at {
			self.ed.goto_line(line);
			if here(self).is_empty() {                 // it was the last one
				self.ed.goto_line(line - 1);
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use crate::{Jot, new_jot};
	use std::fs;
	use std::path::{Path, PathBuf};

	fn jot_in(name: &str) -> (Jot, PathBuf) {
		let dir = std::env::temp_dir().join(name);
		let _ = fs::remove_dir_all(&dir);
		fs::create_dir_all(&dir).unwrap();
		let mut j = new_jot();
		j.config_dir = dir.join("cfg");
		j.work_dir = dir.to_string_lossy().replace('\\', "/");
		(j, dir)
	}

	fn lua(j: &mut Jot, code: &str) -> Result<(), String> {
		crate::config::run(&j.lua.clone(), "t.lua", code, &mut |what, a, b| j.host(what, a, b))
	}

	// asks the guard only: nothing is deleted here, should it ever be wrong
	#[test]
	fn the_working_folder_and_what_is_above_it_is_kept() {
		let mut j = new_jot();
		j.work_dir = "/some/where/work".to_owned();
		for path in ["/some/where/work", "/some/where", "/some", "/"] {
			assert!(j.not_above_work_dir(Path::new(path)).unwrap_err().contains("working folder"), "{path}");
		}
		for path in ["/some/where/work/a", "/some/where/wor", "/some/where/work2", "/other"] {
			assert!(j.not_above_work_dir(Path::new(path)).is_ok(), "{path}");
		}
	}

	#[test]
	fn files_are_created_renamed_and_deleted() {
		let (mut j, dir) = jot_in("jot_files_test");
		lua(&mut j, "jot.create('a/b/one.txt') jot.create('empty/')").unwrap();
		assert!(dir.join("a/b/one.txt").is_file() && dir.join("empty").is_dir());
		fs::write(dir.join("a/b/one.txt"), "text\n").unwrap();
		fs::write(dir.join("two.txt"), "two\n").unwrap();

		// never over something that is there
		for code in ["jot.create('two.txt')", "jot.create('a/')", "jot.rename('two.txt', 'a/b/one.txt')"] {
			assert!(lua(&mut j, code).unwrap_err().contains("exists already"), "{code}");
		}
		for code in ["jot.create('')", "jot.delete()", "jot.rename('a')"] {
			assert!(lua(&mut j, code).unwrap_err().contains("usage: "), "{code}");
		}
		assert!(lua(&mut j, "jot.delete('nothing')").unwrap_err().contains("cannot delete"));
		assert_eq!(fs::read_to_string(dir.join("a/b/one.txt")).unwrap(), "text\n");

		// a buffer goes along with the folder it is in, and what is not saved stays in it
		j.run(":e a/b/one.txt");
		lua(&mut j, "jot.buf():insert('new ')").unwrap();
		j.run(":e two.txt");
		lua(&mut j, "jot.rename('a', 'moved/c')").unwrap();
		assert!(j.filename.ends_with("/two.txt"));
		j.run(":b one.txt");
		assert!(j.filename.ends_with("/moved/c/b/one.txt") && j.dirty, "{}", j.filename);
		assert!(j.write(""), "{}", j.cmd);
		assert_eq!(fs::read_to_string(dir.join("moved/c/b/one.txt")).unwrap(), "new text\n");

		// one that is deleted can be written again
		lua(&mut j, "jot.delete('moved/c/b/one.txt')").unwrap();
		assert!(!dir.join("moved/c/b/one.txt").exists());
		assert!(j.write(""), "{}", j.cmd);
		assert!(dir.join("moved/c/b/one.txt").exists());
	}

	#[cfg(unix)]
	#[test]
	fn deleting_a_link_leaves_what_it_leads_to() {
		use std::os::unix::fs::symlink;
		let (mut j, dir) = jot_in("jot_files_link_test");
		fs::create_dir_all(dir.join("real")).unwrap();
		fs::create_dir_all(dir.join("gone")).unwrap();
		fs::write(dir.join("real/keep.txt"), "").unwrap();
		symlink(dir.join("real"), dir.join("link")).unwrap();
		symlink(dir.join("real"), dir.join("gone/link")).unwrap();
		lua(&mut j, "jot.delete('link/') jot.delete('gone')").unwrap();
		assert!(dir.join("link").symlink_metadata().is_err() && !dir.join("gone").exists());
		assert!(dir.join("real/keep.txt").exists());
	}
}
