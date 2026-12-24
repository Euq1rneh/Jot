// The text of the document, independent of the UI. Two storages behind one interface:
//   - a rope (normal files): editable, positions are CHAR indices
//   - a memory-mapped file (files >= LARGE_FILE): a piece table over the file, positions are BYTE offsets
// Callers treat a position as an opaque number and only ever combine it through the methods here
// (idx_at, line_end, next_idx, ...), never by adding a column to it.
//
// Lines end with "\n" or "\r\n"; a lone "\r" is not a line break. A caret may never sit between
// the "\r" and "\n" of a CRLF pair: `normalize` takes care of that.

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use regex::Regex;
use ropey::{Rope, RopeSlice};

use crate::encoding::{self, Format};
use crate::mapped::Mapped;

const MAX_UNDO: usize = 20_000;
pub const LARGE_FILE: u64 = 64 << 20;   // files this big or bigger are memory-mapped instead of loaded
const NEAR_MAX: usize = 8 << 20;        // matches_near looks at this much text

type Lines<'a> = Box<dyn Iterator<Item = (usize, Cow<'a, str>)> + 'a>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditKind {
	Typing,     // one typed character (consecutive ones merge into one undo step)
	Backspace,  // one char deleted before the caret (consecutive ones merge)
	Delete,     // one char deleted after the caret (consecutive ones merge)
	Other,      // its own undo step
}

struct Edit {
	at: usize,
	removed: String,
	inserted: String,
	caret_before: usize,
	caret_after: usize,
	kind: EditKind,
	crlf: Option<bool>,       // set_crlf made it: what `crlf` is on the other side of it
	chained: bool,            // undone and redone together with the edit before it (one step of several cursors)
}

// One edit as a language server wants it: where it happened as (line, UTF-16 column) in the text as it was just
// before this edit, and what replaced it. Recorded only while `track` is on (see Buffer::track).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
	pub start: (usize, usize),
	pub end: (usize, usize),
	pub text: String,
}

// One edit that an undo or redo made: chars a..b of `before` became `added` bytes. The highlighting follows them.
pub struct Replayed {
	pub before: Rope,
	pub a: usize,
	pub b: usize,
	pub added: usize,
}

// What a file looks like from outside: another program that writes to it changes at least one of these.
pub type Stamp = (SystemTime, u64);     // last change, size

// None: there is no such file (or it cannot be looked at)
pub fn stamp(path: &Path) -> Option<Stamp> {
	let m = std::fs::metadata(path).ok()?;
	Some((m.modified().ok()?, m.len()))
}

// A file with several names (hard links) would lose the others when it is replaced, and one of another user its owner.
#[cfg(unix)]
fn can_replace(old: &fs::Metadata, tmp: &Path) -> bool {
	use std::os::unix::fs::MetadataExt;
	old.nlink() == 1 && fs::metadata(tmp).is_ok_and(|t| (t.uid(), t.gid()) == (old.uid(), old.gid()))
}

#[cfg(not(unix))]
fn can_replace(_: &fs::Metadata, _: &Path) -> bool {
	true
}

// the whole file, on the disk when this returns
fn write_to(mut file: &File, bytes: &[u8]) -> io::Result<()> {
	file.write_all(bytes)?;
	file.sync_all()
}

pub struct Buffer {
	pub disk: Option<Stamp>,  // the buffer's file when it was last read or saved (None: it was not there)
	rope: Rope,
	mapped: Option<Mapped>,   // Some: the text lives in the file, and rope is empty (it keeps its own undo history)
	undo: Vec<Edit>,
	redo: Vec<Edit>,
	pub replayed: Vec<Replayed>,   // what the last undo or redo did, in order (a large file: nothing)
	group_open: bool,         // the next edit may merge into the last undo step
	crlf: bool,               // the file uses "\r\n", so Enter inserts "\r\n"
	pub format: Format,       // how the file is encoded; the text here is not. (A large file is always taken for UTF-8)
	step: u8,                 // 0: edits stand alone; 1: inside begin_step, no edit yet; 2: inside it, edits are chained
	track: bool,              // record every edit in `changes` (a language server follows this text); never on a large file
	changes: Vec<Change>,
}

fn class(c: char) -> u8 {
	if c.is_whitespace() { 0 } else if c.is_alphanumeric() || c == '_' { 1 } else { 2 }
}

fn is_eol_char(c: char) -> bool {
	c == '\n' || c == '\r'
}

fn strip_eol(line: RopeSlice<'_>) -> RopeSlice<'_> {
	let n = line.len_chars();
	if n > 0 && line.char(n - 1) == '\n' {
		if n > 1 && line.char(n - 2) == '\r' { line.slice(..n - 2) } else { line.slice(..n - 1) }
	} else {
		line
	}
}

impl Default for Buffer {
	fn default() -> Self {
		Self::new()
	}
}

impl Buffer {
	pub fn new() -> Self {
		Self { disk: None, rope: Rope::new(), mapped: None, undo: Vec::new(), redo: Vec::new(), replayed: Vec::new(), group_open: false, crlf: false, format: Format::default(), step: 0, track: false, changes: Vec::new() }
	}

	pub fn from_text(text: &str) -> Self {
		let mut b = Self::new();
		b.rope = Rope::from_str(text);
		b.crlf = b.detect_crlf();
		b
	}

	// Errors: NotFound for a missing file, InvalidData for what is not a text (rope only).
	pub fn open(path: &Path) -> io::Result<Self> {
		let disk = stamp(path);   // before reading: a change made meanwhile is noticed later
		if std::fs::metadata(path)?.len() >= LARGE_FILE {
			let mut b = Self::open_mapped(path)?;
			b.disk = disk;
			return Ok(b);
		}
		let Some((text, format)) = encoding::decode(fs::read(path)?) else {
			return Err(io::Error::new(io::ErrorKind::InvalidData, "this is not a text, or its encoding is not one of utf-8, utf-16le, utf-16be and ansi (cp1252)"));
		};
		let mut b = Self::from_text(&text);
		b.disk = disk;
		b.format = format;
		Ok(b)
	}

	pub fn open_mapped(path: &Path) -> io::Result<Self> {
		let m = Mapped::open(path)?;
		let mut b = Self::new();
		b.crlf = m.crlf();
		b.mapped = Some(m);
		Ok(b)
	}

	// Did another program write to the buffer's file (`path`), or make it, since it was last read or saved?
	// A file that was deleted does not count: there is nothing left to overwrite.
	pub fn changed_outside(&self, path: &Path) -> bool {
		let now = stamp(path);
		now.is_some() && now != self.disk
	}

	// A file that is already there is saved through a temp file (<name>.jot-tmp, next to it), which then takes its place:
	// when anything fails before that, the old file is untouched. A large file does the same in Mapped::save.
	//  on Windows the new file gets the folder's permissions; ReplaceFileW would keep ones set on the file itself.
	pub fn save(&mut self, path: &Path) -> io::Result<()> {
		let stale = self.changed_outside(path);
		if let Some(m) = &mut self.mapped {
			return m.save(path, stale);
		}
		let bytes = self.format.encode(&self.rope)?;             // before any file is touched
		let Ok(path) = fs::canonicalize(path) else {
			return write_to(&File::create(path)?, &bytes);          // a new file: there is nothing to lose
		};
		// through a link the file it points to is replaced, not the link
		let old = File::options().write(true).open(&path)?.metadata()?;      // a file that may not be written stays as it is
		let mut name = path.file_name().unwrap_or_default().to_os_string();
		name.push(".jot-tmp");
		let tmp = path.with_file_name(name);
		let file = match File::create(&tmp) {
			Ok(f) => f,
			// the folder takes no new files: the only way is to write the file itself
			Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return write_to(&File::create(&path)?, &bytes),
			Err(e) => return Err(e),
		};
		if let Err(e) = write_to(&file, &bytes) {
			let _ = fs::remove_file(&tmp);
			return Err(e);
		}
		if can_replace(&old, &tmp) && fs::set_permissions(&tmp, old.permissions()).is_ok() && fs::rename(&tmp, &path).is_ok() {
			return Ok(());
		}
		// it cannot be replaced (on Windows: another program has it open), so write the file itself; the temp file is the safety copy
		match File::create(&path).and_then(|f| write_to(&f, &bytes)) {
			Ok(()) => {
				let _ = fs::remove_file(&tmp);
				Ok(())
			}
			Err(e) => Err(io::Error::new(e.kind(), format!("{e} (your text is in {})", tmp.display()))),
		}
	}

	// Like save, but a file that is already there stays the same file and only its text changes. A file that takes the place
	// of the old one is a new icon to the Windows desktop, which puts it in the first free spot.
	// A crash halfway would leave a broken file, so the text first goes to `copy`: a complete recovery file (`head` is how
	// one starts), which :recover opens. It is deleted once the file is written.
	// ponytail: a large file still goes through save, in place it would have to be written twice.
	pub fn save_in_place(&mut self, path: &Path, copy: &Path, head: &str) -> io::Result<()> {
		if self.mapped.is_some() {
			return self.save(path);
		}
		let bytes = self.format.encode(&self.rope)?;             // before any file is touched
		let Ok(file) = File::options().write(true).open(path) else {
			return self.save(path);              // a new file, or one that may not be written
		};
		let (old, new) = (file.metadata()?.len(), bytes.len() as u64);
		if self.write_copy(copy, head).is_err() {
			drop(file);
			return self.save(path);              // no safety copy: the way that does not need one
		}
		// the size first: on a full disk this fails while the old text is still whole
		if let Err(e) = file.set_len(new) {
			let _ = file.set_len(old);
			let _ = fs::remove_file(copy);
			return Err(e);
		}
		match write_to(&file, &bytes) {
			Ok(()) => {
				let _ = fs::remove_file(copy);
				Ok(())
			}
			Err(e) => Err(io::Error::new(e.kind(), format!("{e} (your text is in {})", copy.display()))),
		}
	}

	// under another name until it is complete, so that :recover never finds half a text. Always UTF-8: `head` says what the
	// file is.
	fn write_copy(&self, copy: &Path, head: &str) -> io::Result<()> {
		if let Some(dir) = copy.parent() {
			fs::create_dir_all(dir)?;
		}
		let part = copy.with_extension("part");
		let written = File::create(&part).and_then(|mut f| {
			f.write_all(head.as_bytes())?;
			write_to(&f, &Format::default().encode(&self.rope)?)
		}).and_then(|()| fs::rename(&part, copy));
		if written.is_err() {
			let _ = fs::remove_file(&part);
		}
		written
	}

	fn detect_crlf(&self) -> bool {
		if self.rope.len_lines() < 2 {
			return false;
		}
		let first = self.rope.line(0);
		let n = first.len_chars();
		n >= 2 && first.char(n - 1) == '\n' && first.char(n - 2) == '\r'
	}

	// edits are ignored: a large file whose line index is still being built
	pub fn read_only(&self) -> bool {
		self.scanning()
	}

	pub fn large(&self) -> bool {
		self.mapped.is_some()
	}

	// the text, when it is held in a rope (a large file is not: syntax highlighting needs the rope)
	pub fn rope(&self) -> Option<&Rope> {
		self.mapped.is_none().then_some(&self.rope)
	}

	// how much a text moves a position: bytes in a large file, chars in a rope
	pub fn units(&self, s: &str) -> usize {
		if self.mapped.is_some() { s.len() } else { s.chars().count() }
	}

	// ---------------------------------------------------------------- language server

	// Start (or stop) recording every edit as a Change, from an empty list. Only a rope can be followed:
	// a large file never is. Call it together with the server's didOpen, so the list starts where the server's copy does.
	pub fn track(&mut self, on: bool) {
		self.track = on && self.mapped.is_none();
		self.changes.clear();
	}

	pub fn tracking(&self) -> bool {
		self.track
	}

	// the edits made since the last call, oldest first; each is relative to the text after the one before it
	pub fn take_changes(&mut self) -> Vec<Change> {
		std::mem::take(&mut self.changes)
	}

	// (line, UTF-16 column) of a position: how a language server counts
	pub fn lsp_position(&self, idx: usize) -> (usize, usize) {
		let idx = idx.min(self.len_chars());
		match &self.mapped {
			Some(_) => {
				let (line, col) = self.line_col(idx);
				(line, self.line_slice(line, 0, col).chars().map(char::len_utf16).sum())
			}
			None => {
				let line = self.rope.char_to_line(idx);
				let from = self.rope.line_to_char(line);
				(line, self.rope.slice(from..idx).chars().map(char::len_utf16).sum())
			}
		}
	}

	// the column in chars of a UTF-16 column of a line (rounded up inside a surrogate pair, clamped to the line)
	pub fn col_from_lsp(&self, line: usize, utf16: usize) -> usize {
		if line >= self.len_lines() {
			return 0;
		}
		let (mut units, mut col) = (0, 0);
		for c in self.line_text(line).chars() {
			if units >= utf16 {
				break;
			}
			units += c.len_utf16();
			col += 1;
		}
		col
	}

	// the position of a (line, UTF-16 column) a server gave; a line past the end is the end of the text
	pub fn idx_from_lsp(&self, line: usize, utf16: usize) -> usize {
		if line >= self.len_lines() {
			return self.len_chars();
		}
		self.idx_at(line, self.col_from_lsp(line, utf16))
	}

	// call BEFORE the text changes: the edit is described in the text as it is now
	fn record(&mut self, at: usize, remove_len: usize, insert: &str) {
		if self.track {
			let c = Change { start: self.lsp_position(at), end: self.lsp_position(at + remove_len), text: insert.to_owned() };
			self.changes.push(c);
		}
	}

	// the line index of a large file is still being built in the background
	pub fn scanning(&self) -> bool {
		self.mapped.as_ref().is_some_and(|m| m.scanning())
	}

	// ---------------------------------------------------------------- sizes

	// the position just past the last char
	pub fn len_chars(&self) -> usize {
		match &self.mapped {
			Some(m) => m.len(),
			None => self.rope.len_chars(),
		}
	}

	pub fn len_bytes(&self) -> usize {
		match &self.mapped {
			Some(m) => m.len(),
			None => self.rope.len_bytes(),
		}
	}

	// always at least 1; text ending in a newline has an empty last line
	// (for a large file that is still being scanned: the lines found so far)
	pub fn len_lines(&self) -> usize {
		match &self.mapped {
			Some(m) => m.lines(),
			None => self.rope.len_lines(),
		}
	}

	// what str::lines() would count (for the "123L, 456B" messages)
	pub fn text_lines(&self) -> usize {
		let n = self.len_lines();
		let ends_nl = match &self.mapped {
			Some(m) => m.ends_with_newline(),
			None => self.rope.len_chars() > 0 && self.rope.char(self.rope.len_chars() - 1) == '\n',
		};
		if self.len_bytes() == 0 || ends_nl { n - 1 } else { n }
	}

	pub fn newline(&self) -> &'static str {
		if self.crlf { "\r\n" } else { "\n" }
	}

	// The text with the other line endings, and Enter makes them from now on. None: they all are like that already (then only
	// Enter changes). The caller puts it in place with one edit, and calls crlf_changed after it.
	pub fn with_crlf(&mut self, crlf: bool) -> Option<String> {
		let was = std::mem::replace(&mut self.crlf, crlf);
		let old = self.slice_string(0, self.len_chars());
		let new = old.replace("\r\n", "\n");
		let new = if crlf { new.replace('\n', "\r\n") } else { new };
		if new == old {
			return None;
		}
		self.crlf = was;
		Some(new)
	}

	// the last edit gave every line this ending: undoing it takes this back too
	pub fn crlf_changed(&mut self, crlf: bool) {
		let was = std::mem::replace(&mut self.crlf, crlf);
		if let Some(e) = self.undo.last_mut() {
			e.crlf = Some(was);
		}
	}

	// the line with the most chars (one pass over the text; None for a large file, it is not worth a scan)
	pub fn longest_line(&self) -> Option<usize> {
		if self.mapped.is_some() {
			return None;
		}
		self.rope.lines().map(|l| strip_eol(l).len_chars()).enumerate().max_by_key(|l| l.1).map(|l| l.0)
	}

	// ---------------------------------------------------------------- lines

	pub fn line_len(&self, line: usize) -> usize {
		match &self.mapped {
			Some(m) => m.line_len(line),
			None => strip_eol(self.rope.line(line)).len_chars(),
		}
	}

	pub fn line_text(&self, line: usize) -> Cow<'_, str> {
		match &self.mapped {
			Some(m) => m.line_text(line),
			None => Cow::from(strip_eol(self.rope.line(line))),
		}
	}

	// chars from_col..to_col of the line (clamped)
	pub fn line_slice(&self, line: usize, from_col: usize, to_col: usize) -> String {
		match &self.mapped {
			Some(m) => m.line_slice(line, from_col, to_col),
			None => {
				let l = strip_eol(self.rope.line(line));
				let to = to_col.min(l.len_chars());
				l.slice(from_col.min(to)..to).to_string()
			}
		}
	}

	// the position where a line starts
	pub fn line_to_char(&self, line: usize) -> usize {
		match &self.mapped {
			Some(m) => m.line_start(line),
			None => self.rope.line_to_char(line.min(self.rope.len_lines() - 1)),
		}
	}

	// the position of a column of a line, clamped to the end of the line's text
	pub fn idx_at(&self, line: usize, col: usize) -> usize {
		match &self.mapped {
			Some(m) => m.idx_at(line, col),
			None => self.rope.line_to_char(line.min(self.rope.len_lines() - 1)) + col.min(self.line_len(line)),
		}
	}

	// the position at the end of a line's text, before its line ending
	pub fn line_end(&self, line: usize) -> usize {
		self.idx_at(line, usize::MAX)
	}

	pub fn char_to_line(&self, idx: usize) -> usize {
		match &self.mapped {
			Some(m) => m.char_to_line(idx),
			None => self.rope.char_to_line(idx.min(self.rope.len_chars())),
		}
	}

	// (line, column in chars), both from 0
	pub fn line_col(&self, idx: usize) -> (usize, usize) {
		match &self.mapped {
			Some(m) => m.line_col(idx),
			None => {
				let idx = idx.min(self.rope.len_chars());
				let line = self.rope.char_to_line(idx);
				(line, idx - self.rope.line_to_char(line))
			}
		}
	}

	pub fn slice_string(&self, a: usize, b: usize) -> String {
		match &self.mapped {
			Some(m) => m.slice_string(a, b),
			None => {
				let n = self.rope.len_chars();
				let (a, b) = (a.min(n), b.min(n));
				if a >= b { String::new() } else { self.rope.slice(a..b).to_string() }
			}
		}
	}

	// ---------------------------------------------------------------- positions

	// the char at a position (None at the end)
	pub fn char_at(&self, idx: usize) -> Option<char> {
		self.ch_at(idx).map(|c| c.0)
	}

	// the char just before a position (None at the start)
	pub fn char_before(&self, idx: usize) -> Option<char> {
		self.ch_before(idx).map(|c| c.0)
	}

	// the char at a position and how far the position moves past it
	fn ch_at(&self, idx: usize) -> Option<(char, usize)> {
		match &self.mapped {
			Some(m) => m.ch_at(idx),
			None => (idx < self.rope.len_chars()).then(|| (self.rope.char(idx), 1)),
		}
	}

	// the char just before a position and how far the position moves back over it
	fn ch_before(&self, idx: usize) -> Option<(char, usize)> {
		match &self.mapped {
			Some(m) => m.ch_before(idx),
			None => (idx > 0 && idx <= self.rope.len_chars()).then(|| (self.rope.char(idx - 1), 1)),
		}
	}

	// clamp to the text, never stop inside a multi-byte char or between the \r and \n of a CRLF
	pub fn normalize(&self, idx: usize) -> usize {
		let mut i = idx.min(self.len_chars());
		if let Some(m) = &self.mapped {
			i = m.snap(i);
		}
		if matches!(self.ch_at(i), Some(('\n', _))) && matches!(self.ch_before(i), Some(('\r', _))) {
			i -= 1;
		}
		i
	}

	// one char to the right (a CRLF counts as one)
	pub fn next_idx(&self, idx: usize) -> usize {
		match self.ch_at(idx) {
			None => self.len_chars(),
			Some((c, w)) => {
				let j = idx + w;
				if c == '\r' && matches!(self.ch_at(j), Some(('\n', _))) { j + 1 } else { j }
			}
		}
	}

	pub fn prev_idx(&self, idx: usize) -> usize {
		match self.ch_before(idx) {
			None => 0,
			Some((_, w)) => self.normalize(idx - w),
		}
	}

	// Ctrl+Left: skip spaces, then one run of word (or punctuation) chars
	pub fn word_left(&self, idx: usize) -> usize {
		let mut i = idx.min(self.len_chars());
		while let Some((c, w)) = self.ch_before(i) {
			if class(c) != 0 {
				break;
			}
			i -= w;
		}
		let Some((first, _)) = self.ch_before(i) else { return 0; };
		let cl = class(first);
		while let Some((c, w)) = self.ch_before(i) {
			if class(c) != cl {
				break;
			}
			i -= w;
		}
		self.normalize(i)
	}

	// Ctrl+Right: skip one run of word (or punctuation) chars, then the spaces after it
	pub fn word_right(&self, idx: usize) -> usize {
		let mut i = idx.min(self.len_chars());
		let Some((first, _)) = self.ch_at(i) else { return i; };
		let cl = class(first);
		if cl != 0 {
			while let Some((c, w)) = self.ch_at(i) {
				if class(c) != cl {
					break;
				}
				i += w;
			}
		}
		while let Some((c, w)) = self.ch_at(i) {
			if class(c) != 0 {
				break;
			}
			i += w;
		}
		self.normalize(i)
	}

	// the word (or run of spaces / punctuation) around idx, for double click
	pub fn word_range(&self, idx: usize) -> (usize, usize) {
		let n = self.len_chars();
		if n == 0 {
			return (0, 0);
		}
		let i = if idx >= n { self.prev_idx(n) } else { self.normalize(idx) };
		let Some((ch, w0)) = self.ch_at(i) else { return (n, n); };
		if is_eol_char(ch) {
			return (idx.min(n), idx.min(n));
		}
		let cl = class(ch);
		let (mut a, mut b) = (i, i + w0);
		while let Some((c, w)) = self.ch_before(a) {
			if class(c) != cl || is_eol_char(c) {
				break;
			}
			a -= w;
		}
		while let Some((c, w)) = self.ch_at(b) {
			if class(c) != cl || is_eol_char(c) {
				break;
			}
			b += w;
		}
		(a, b)
	}

	// ---------------------------------------------------------------- editing

	// Replace `remove_len` positions at `at` with `insert`, and record it for undo.
	// Does nothing on a large file whose line index is still being built.
	pub fn edit(&mut self, at: usize, remove_len: usize, insert: &str, caret_before: usize, caret_after: usize, kind: EditKind) {
		if let Some(m) = &mut self.mapped {
			m.edit(at, remove_len, insert, caret_before, caret_after, kind);
			return;
		}
		if remove_len == 0 && insert.is_empty() {
			return;
		}
		let chained = self.step == 2;
		let alone = self.step == 0;
		if self.step == 1 {
			self.step = 2;
		}
		self.record(at, remove_len, insert);
		let removed = if remove_len > 0 { self.rope.slice(at..at + remove_len).to_string() } else { String::new() };
		if remove_len > 0 {
			self.rope.remove(at..at + remove_len);
		}
		if !insert.is_empty() {
			self.rope.insert(at, insert);
		}
		self.redo.clear();

		if !(alone && self.group_open && self.try_merge(at, &removed, insert, caret_after, kind)) {
			self.undo.push(Edit { at, removed, inserted: insert.to_owned(), caret_before, caret_after, kind, crlf: None, chained });
			if self.undo.len() > MAX_UNDO {
				self.undo.drain(..MAX_UNDO / 10);
			}
		}
		self.group_open = true;
	}

	fn try_merge(&mut self, at: usize, removed: &str, insert: &str, caret_after: usize, kind: EditKind) -> bool {
		let Some(last) = self.undo.last_mut() else { return false; };
		if last.kind != kind {
			return false;
		}
		match kind {
			EditKind::Typing if removed.is_empty() && last.removed.is_empty()
				&& last.at + last.inserted.chars().count() == at => {
				last.inserted.push_str(insert);
			}
			EditKind::Backspace if insert.is_empty() && last.inserted.is_empty()
				&& at + removed.chars().count() == last.at => {
				last.removed.insert_str(0, removed);
				last.at = at;
			}
			EditKind::Delete if insert.is_empty() && last.inserted.is_empty() && at == last.at => {
				last.removed.push_str(removed);
			}
			_ => return false,
		}
		last.caret_after = caret_after;
		true
	}

	// Every edit between begin_step and end_step is one undo step (the cursors of a multi-cursor edit).
	//  such edits never merge with typing, so each multi-cursor keystroke is its own undo step.
	pub fn begin_step(&mut self) {
		self.step = 1;
		self.group_open = false;
	}

	pub fn end_step(&mut self) {
		self.step = 0;
		self.group_open = false;
	}

	// the next edit starts a new undo step (called when the caret moves)
	pub fn break_group(&mut self) {
		self.group_open = false;
		if let Some(m) = &mut self.mapped {
			m.break_group();
		}
	}

	// Add text at the end without recording it for undo (rope only: for text that is not the user's work)
	pub fn append(&mut self, text: &str) {
		if self.mapped.is_none() {
			self.record(self.rope.len_chars(), 0, text);
			self.rope.insert(self.rope.len_chars(), text);
		}
	}

	// Returns the caret position to go to, or None when there is nothing to undo.
	pub fn undo(&mut self) -> Option<usize> {
		if let Some(m) = &mut self.mapped {
			return m.undo();
		}
		self.replayed.clear();
		let mut caret;
		loop {
			let mut e = self.undo.pop()?;
			if let Some(other) = &mut e.crlf {
				std::mem::swap(other, &mut self.crlf);
			}
			let ins = e.inserted.chars().count();
			self.replayed.push(Replayed { before: self.rope.clone(), a: e.at, b: e.at + ins, added: e.removed.len() });
			self.record(e.at, ins, &e.removed);
			if ins > 0 {
				self.rope.remove(e.at..e.at + ins);
			}
			if !e.removed.is_empty() {
				self.rope.insert(e.at, &e.removed);
			}
			caret = e.caret_before;
			let more = e.chained;
			self.redo.push(e);
			if !more {
				break;
			}
		}
		self.group_open = false;
		Some(caret)
	}

	pub fn redo(&mut self) -> Option<usize> {
		if let Some(m) = &mut self.mapped {
			return m.redo();
		}
		self.replayed.clear();
		let mut e = self.redo.pop()?;
		let caret = loop {
			if let Some(other) = &mut e.crlf {
				std::mem::swap(other, &mut self.crlf);
			}
			let rem = e.removed.chars().count();
			self.replayed.push(Replayed { before: self.rope.clone(), a: e.at, b: e.at + rem, added: e.inserted.len() });
			self.record(e.at, rem, &e.inserted);
			if rem > 0 {
				self.rope.remove(e.at..e.at + rem);
			}
			if !e.inserted.is_empty() {
				self.rope.insert(e.at, &e.inserted);
			}
			let caret = e.caret_after;
			self.undo.push(e);
			match self.redo.pop_if(|n| n.chained) {
				Some(n) => e = n,
				None => break caret,
			}
		};
		self.group_open = false;
		Some(caret)
	}

	// ---------------------------------------------------------------- search

	// (start position, text) of every line from `line` to the end
	pub fn lines_from(&self, line: usize) -> Lines<'_> {
		match &self.mapped {
			Some(m) => Box::new(m.lines_from(line)),
			None => {
				let mut base = self.rope.line_to_char(line);
				Box::new(self.rope.lines_at(line).map(move |sl| {
					let b = base;
					base += sl.len_chars();
					(b, Cow::from(strip_eol(sl)))
				}))
			}
		}
	}

	// (start position, text) of the lines before `before`, last one first (usize::MAX = from the end)
	fn rev_lines(&self, before: usize) -> Lines<'_> {
		match &self.mapped {
			Some(m) => Box::new(m.rev_lines(before)),
			None => {
				let n = before.min(self.rope.len_lines());
				Box::new((0..n).rev().map(move |i| (self.rope.line_to_char(i), Cow::from(strip_eol(self.rope.line(i))))))
			}
		}
	}

	// the position of a byte offset in a line's text
	//  in a large file with invalid UTF-8 this is off after the first bad byte; normalize hides it
	fn to_idx(&self, base: usize, text: &str, byte: usize) -> usize {
		if self.mapped.is_some() { base + byte } else { base + text[..byte].chars().count() }
	}

	// Next match after (or before) the caret as (start, end, wrapped).
	// Searched one line at a time (without the line ending): no match spans lines, ^ and $ are line ends.
	//  on a large file this runs on the UI thread and blocks until it finds something;
	// move it to a background thread if searching a rare pattern in gigabytes needs to stay responsive.
	pub fn find(&self, re: &Regex, caret: usize, forward: bool) -> Option<(usize, usize, bool)> {
		self.find_until(re, caret, forward, &AtomicBool::new(false))
	}

	// A frozen copy of the text for another thread, without the undo history. It shares the memory of the text, so it is
	// made in a moment whatever the size.
	pub fn snapshot(&self) -> Buffer {
		Self { disk: self.disk, rope: self.rope.clone(), mapped: self.mapped.as_ref().map(Mapped::snapshot), crlf: self.crlf, format: self.format, ..Self::new() }
	}

	// nothing was edited since the snapshot was made (an edit and its undo count as edits), and it is saved the same way; never true for a large file
	pub fn same_text(&self, snapshot: &Buffer) -> bool {
		self.mapped.is_none() && self.format == snapshot.format && self.rope.is_instance(&snapshot.rope)
	}

	// `find` that gives up (returning None) as soon as `stop` is set
	pub fn find_until(&self, re: &Regex, caret: usize, forward: bool, stop: &AtomicBool) -> Option<(usize, usize, bool)> {
		let stopped = || stop.load(Ordering::Relaxed);
		let caret = self.normalize(caret);
		let (caret_line, caret_col) = self.line_col(caret);
		let caret_start = self.line_to_char(caret_line);
		let span = |base: usize, text: &str, m: regex::Match<'_>| (self.to_idx(base, text, m.start()), self.to_idx(base, text, m.end()));

		if forward {
			// start after the char under the caret, or we would find the match we are on
			let (line, col) = self.line_col(self.next_idx(caret));
			for (i, (base, text)) in self.lines_from(line).enumerate() {
				if stopped() {
					return None;
				}
				let found = if i == 0 {
					let byte = text.char_indices().nth(col).map_or(text.len(), |(b, _)| b);
					re.find_at(&text, byte)
				} else {
					re.find(&text)
				};
				if let Some(m) = found {
					let (s, e) = span(base, &text, m);
					return Some((s, e, false));
				}
			}
			// wrapscan: from the top down to the caret line
			for (base, text) in self.lines_from(0) {
				if stopped() {
					return None;
				}
				if base > caret_start {
					break;
				}
				if let Some(m) = re.find(&text) {
					let (s, e) = span(base, &text, m);
					return Some((s, e, true));
				}
			}
			return None;
		}

		// backward: the last match starting before the caret
		let last_in = |base: usize, text: &str, limit: Option<usize>| -> Option<(usize, usize)> {
			let mut best = None;
			for m in re.find_iter(text) {
				if limit.is_some_and(|l| text[..m.start()].chars().count() >= l) {
					break;
				}
				best = Some(span(base, text, m));
			}
			best
		};

		if let Some((s, e)) = last_in(caret_start, &self.line_text(caret_line), Some(caret_col)) {
			return Some((s, e, false));
		}
		for (base, text) in self.rev_lines(caret_line) {
			if stopped() {
				return None;
			}
			if let Some((s, e)) = last_in(base, &text, None) {
				return Some((s, e, false));
			}
		}
		for (base, text) in self.rev_lines(usize::MAX) {
			if stopped() {
				return None;
			}
			if base < caret_start {
				break;
			}
			if let Some((s, e)) = last_in(base, &text, None) {
				return Some((s, e, true));
			}
		}
		None
	}

	// Up to `n` matches as (start, end): the one at the caret, then the next ones in the direction of the search, going
	// round at the end like F3 does.
	// ponytail: gives up after NEAR_MAX bytes of text; a thread (like find_until) would find the ones further away.
	pub fn matches_near(&self, re: &Regex, caret: usize, forward: bool, n: usize) -> Vec<(usize, usize)> {
		let line = self.line_col(caret).0;
		let start = self.line_to_char(line);
		// every line once, and the caret's line again at the end for the matches on the other side of the caret
		let lines: Lines = if forward {
			Box::new(self.lines_from(line))
		} else {
			Box::new(self.rev_lines(line + 1))
		};
		let round: Lines = if forward {
			Box::new(self.lines_from(0).take_while(move |l| l.0 <= start))
		} else {
			Box::new(self.rev_lines(usize::MAX).take_while(move |l| l.0 >= start))
		};
		let (mut out, mut read) = (Vec::new(), 0);
		for (first, (base, text)) in lines.map(|l| (true, l)).chain(round.map(|l| (false, l))) {
			let (mut at, mut last) = (base, 0);
			let mut found = Vec::new();
			for m in re.find_iter(&text).filter(|m| !m.is_empty()) {
				let a = at + self.units(&text[last..m.start()]);
				at = a + self.units(m.as_str());
				last = m.end();
				let ahead = if forward { at > caret } else { a <= caret };
				if ahead == first {
					found.push((a, at));
				}
			}
			if !forward {
				found.reverse();
			}
			out.extend(found);
			read += text.len() + 1;
			if out.len() >= n || read > NEAR_MAX {
				break;
			}
		}
		out.truncate(n);
		out
	}
}

#[cfg(test)]
mod tests;
