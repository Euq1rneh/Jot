// The text of the document, independent of egui. Two storages behind one interface:
//   - a rope (normal files): editable, positions are CHAR indices
//   - a memory-mapped file (files >= LARGE_FILE): a piece table over the file, positions are BYTE offsets
// Callers treat a position as an opaque number and only ever combine it through the methods here
// (idx_at, line_end, next_idx, ...), never by adding a column to it.
//
// Lines end with "\n" or "\r\n"; a lone "\r" is not a line break. A caret may never sit between
// the "\r" and "\n" of a CRLF pair: `normalize` takes care of that.

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use regex::Regex;
use ropey::{Rope, RopeSlice};

use crate::mapped::Mapped;

const MAX_UNDO: usize = 20_000;
pub const LARGE_FILE: u64 = 64 << 20;   // files this big or bigger are memory-mapped instead of loaded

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

pub struct Buffer {
	rope: Rope,
	mapped: Option<Mapped>,   // Some: the text lives in the file, and rope is empty (it keeps its own undo history)
	undo: Vec<Edit>,
	redo: Vec<Edit>,
	group_open: bool,         // the next edit may merge into the last undo step
	crlf: bool,               // the file uses "\r\n", so Enter inserts "\r\n"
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
		Self { rope: Rope::new(), mapped: None, undo: Vec::new(), redo: Vec::new(), group_open: false, crlf: false, step: 0, track: false, changes: Vec::new() }
	}

	pub fn from_text(text: &str) -> Self {
		let mut b = Self::new();
		b.rope = Rope::from_str(text);
		b.crlf = b.detect_crlf();
		b
	}

	// Errors: NotFound for a missing file, InvalidData for text that is not valid UTF-8 (rope only).
	pub fn open(path: &Path) -> io::Result<Self> {
		if std::fs::metadata(path)?.len() >= LARGE_FILE {
			return Self::open_mapped(path);
		}
		let mut rope = Rope::from_reader(BufReader::new(File::open(path)?))?;
		if rope.len_chars() > 0 && rope.char(0) == '\u{feff}' {
			rope.remove(0..1);   // the invisible BOM Notepad adds
		}
		let mut b = Self::new();
		b.rope = rope;
		b.crlf = b.detect_crlf();
		Ok(b)
	}

	pub fn open_mapped(path: &Path) -> io::Result<Self> {
		let m = Mapped::open(path)?;
		let mut b = Self::new();
		b.crlf = m.crlf();
		b.mapped = Some(m);
		Ok(b)
	}

	// A large file is saved through a temp file and then swapped in (its undo history is kept).
	pub fn save(&mut self, path: &Path) -> io::Result<()> {
		if let Some(m) = &mut self.mapped {
			return m.save(path);
		}
		let mut w = BufWriter::new(File::create(path)?);
		self.rope.write_to(&mut w)?;
		w.flush()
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

	// chars in the longest line (one pass over the text; 0 for a large file, it is not worth a scan)
	pub fn longest_line(&self) -> usize {
		if self.mapped.is_some() {
			return 0;
		}
		self.rope.lines().map(|l| strip_eol(l).len_chars()).max().unwrap_or(0)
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
			self.undo.push(Edit { at, removed, inserted: insert.to_owned(), caret_before, caret_after, kind, chained });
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
	// ponytail: such edits never merge with typing, so each multi-cursor keystroke is its own undo step.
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
		let mut caret;
		loop {
			let e = self.undo.pop()?;
			let ins = e.inserted.chars().count();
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
		let mut e = self.redo.pop()?;
		let caret = loop {
			let rem = e.removed.chars().count();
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
	// ponytail: in a large file with invalid UTF-8 this is off after the first bad byte; normalize hides it
	fn to_idx(&self, base: usize, text: &str, byte: usize) -> usize {
		if self.mapped.is_some() { base + byte } else { base + text[..byte].chars().count() }
	}

	// Next match after (or before) the caret as (start, end, wrapped).
	// Searched one line at a time (without the line ending): no match spans lines, ^ and $ are line ends.
	// ponytail: on a large file this runs on the UI thread and blocks until it finds something;
	// move it to a background thread if searching a rare pattern in gigabytes needs to stay responsive.
	pub fn find(&self, re: &Regex, caret: usize, forward: bool) -> Option<(usize, usize, bool)> {
		self.find_until(re, caret, forward, &AtomicBool::new(false))
	}

	// A frozen copy of a large file's document that can be searched on another thread. None for a rope
	// (a normal file is searched on the spot, it is small).
	pub fn snapshot(&self) -> Option<Buffer> {
		let m = self.mapped.as_ref()?.snapshot();
		let mut b = Self::new();
		b.crlf = self.crlf;
		b.mapped = Some(m);
		Some(b)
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
}

#[cfg(test)]
mod tests {
	use super::*;

	fn re(p: &str) -> Regex {
		regex::RegexBuilder::new(p).multi_line(true).build().unwrap()
	}

	#[test]
	fn lines_and_positions() {
		let b = Buffer::from_text("ab\ncde\n\nf");
		assert_eq!(b.len_lines(), 4);
		assert_eq!(b.text_lines(), 4);
		assert_eq!(b.line_len(1), 3);
		assert_eq!(b.line_col(4), (1, 1));
		assert_eq!(b.line_to_char(3), 8);
		assert_eq!((b.idx_at(1, 99), b.line_end(1)), (6, 6));
		let b = Buffer::from_text("a\n");
		assert_eq!((b.len_lines(), b.text_lines()), (2, 1));
		assert_eq!(Buffer::new().text_lines(), 0);
		assert_eq!(Buffer::from_text("a\rb\nc").len_lines(), 2);   // lone \r is no break
	}

	#[test]
	fn crlf_is_one_step() {
		let b = Buffer::from_text("ab\r\ncd");
		assert_eq!(b.newline(), "\r\n");
		assert_eq!(b.line_len(0), 2);
		assert_eq!(b.normalize(3), 2);
		assert_eq!(b.next_idx(2), 4);
		assert_eq!(b.prev_idx(4), 2);
		assert_eq!(&*b.line_text(0), "ab");
	}

	#[test]
	fn word_movement() {
		let b = Buffer::from_text("foo  bar.baz");
		assert_eq!((b.word_right(0), b.word_right(5), b.word_right(8)), (5, 8, 9));
		assert_eq!((b.word_left(12), b.word_left(9), b.word_left(5)), (9, 8, 0));
		assert_eq!((b.word_range(6), b.word_range(3)), ((5, 8), (3, 5)));
	}

	#[test]
	fn undo_merges_typing() {
		let mut b = Buffer::new();
		for (i, c) in "hello".chars().enumerate() {
			b.edit(i, 0, &c.to_string(), i, i + 1, EditKind::Typing);
		}
		assert_eq!(b.slice_string(0, 99), "hello");
		assert_eq!(b.undo(), Some(0));
		assert_eq!(b.slice_string(0, 99), "");
		assert_eq!(b.undo(), None);
		assert_eq!(b.redo(), Some(5));
		assert_eq!(b.slice_string(0, 99), "hello");
	}

	#[test]
	fn undo_backspace_run_and_break() {
		let mut b = Buffer::from_text("abcdef");
		b.edit(5, 1, "", 6, 5, EditKind::Backspace);
		b.edit(4, 1, "", 5, 4, EditKind::Backspace);
		b.break_group();
		b.edit(3, 1, "", 4, 3, EditKind::Backspace);
		assert_eq!(b.slice_string(0, 99), "abc");
		assert_eq!(b.undo(), Some(4));
		assert_eq!(b.slice_string(0, 99), "abcd");
		assert_eq!(b.undo(), Some(6));
		assert_eq!(b.slice_string(0, 99), "abcdef");
	}

	#[test]
	fn find_forward_backward_and_wrap() {
		let b = Buffer::from_text("foo bar\nbaz foo\nqux");
		let r = re("foo");
		assert_eq!(b.find(&r, 0, true), Some((12, 15, false)));
		assert_eq!(b.find(&r, 12, true), Some((0, 3, true)));
		assert_eq!(b.find(&r, 12, false), Some((0, 3, false)));
		assert_eq!(b.find(&r, 0, false), Some((12, 15, true)));
		assert_eq!(b.find(&re("^baz"), 0, true), Some((8, 11, false)));
		assert_eq!(b.find(&re("bar$"), 0, true), Some((4, 7, false)));
		assert_eq!(b.find(&re("nope"), 0, true), None);
	}

	#[test]
	fn find_with_crlf_and_utf8() {
		let b = Buffer::from_text("héllo\r\nwörld\r\n");
		assert_eq!(b.find(&re("ö"), 0, true), Some((8, 9, false)));
		assert_eq!(b.find(&re("o$"), 0, true), Some((4, 5, false)));
		assert_eq!(b.find(&re("d$"), 0, true), Some((11, 12, false)));
	}

	#[test]
	fn save_and_open_roundtrip() {
		let dir = std::env::temp_dir().join("jot_buffer_test");
		std::fs::create_dir_all(&dir).unwrap();
		let p = dir.join("a.txt");
		std::fs::write(&p, "\u{feff}one\r\ntwo\r\n").unwrap();
		let mut b = Buffer::open(&p).unwrap();
		assert_eq!((b.len_lines(), b.newline(), b.read_only()), (3, "\r\n", false));
		b.save(&p).unwrap();
		assert_eq!(std::fs::read_to_string(&p).unwrap(), "one\r\ntwo\r\n");
		std::fs::write(&p, [0xff, 0xfe, 0x00]).unwrap();
		assert_eq!(Buffer::open(&p).err().map(|e| e.kind()), Some(io::ErrorKind::InvalidData));
	}

	// ---- the mapped (large file) storage must behave exactly like the rope

	fn open_both(name: &str, text: &str) -> (Buffer, Buffer) {
		let dir = std::env::temp_dir().join("jot_buffer_test");
		std::fs::create_dir_all(&dir).unwrap();
		let p = dir.join(name);
		std::fs::write(&p, text).unwrap();
		let m = Buffer::open_mapped(&p).unwrap();
		while m.scanning() {
			std::thread::sleep(std::time::Duration::from_millis(2));
		}
		(Buffer::from_text(text), m)
	}

	fn sample(crlf: bool) -> String {
		let nl = if crlf { "\r\n" } else { "\n" };
		let mut s = String::new();
		for i in 0..3500 {    // more than STRIDE lines, so the checkpoints are used
			match i % 11 {
				0 => s.push_str(nl),
				5 => s.push_str(&format!("  tab\there héllo 日本 😀 foo{}{nl}", i % 7)),
				_ => s.push_str(&format!("line {i} some_text foo.bar{}{nl}", i % 5)),
			}
		}
		s.push_str("last line no newline foo");
		s
	}

	fn check_same(r: &Buffer, m: &Buffer) {
		assert_eq!(r.len_lines(), m.len_lines());
		assert_eq!(r.text_lines(), m.text_lines());
		assert_eq!(r.len_bytes(), m.len_bytes());
		assert_eq!(r.newline(), m.newline());
		let n = r.len_lines();
		for line in (0..n).step_by(7).chain([0, 1, 1023, 1024, 1025, 2047, 2048, n - 1]) {
			assert_eq!(r.line_len(line), m.line_len(line), "line_len {line}");
			assert_eq!(r.line_text(line), m.line_text(line), "line_text {line}");
			assert_eq!(r.line_slice(line, 2, 9), m.line_slice(line, 2, 9), "line_slice {line}");
			assert_eq!(m.line_col(m.line_to_char(line)), (line, 0), "start of {line}");
			for col in [0, 1, 4, 5, 6, 12, 99] {
				let (ri, mi) = (r.idx_at(line, col), m.idx_at(line, col));
				assert_eq!(r.line_col(ri), m.line_col(mi), "idx_at {line}:{col}");
				for (name, rp, mp) in [
					("normalize", r.normalize(ri), m.normalize(mi)),
					("next", r.next_idx(ri), m.next_idx(mi)),
					("prev", r.prev_idx(ri), m.prev_idx(mi)),
					("word_left", r.word_left(ri), m.word_left(mi)),
					("word_right", r.word_right(ri), m.word_right(mi)),
					("range.0", r.word_range(ri).0, m.word_range(mi).0),
					("range.1", r.word_range(ri).1, m.word_range(mi).1),
				] {
					assert_eq!(r.line_col(rp), m.line_col(mp), "{name} at {line}:{col}");
				}
			}
			let (ra, mb) = (r.idx_at(line, 3), m.idx_at(line, 3));
			let (rb, mc) = (r.next_idx(r.line_end(line)), m.next_idx(m.line_end(line)));
			assert_eq!(r.slice_string(ra, rb), m.slice_string(mb, mc), "slice {line}");
		}
		for pat in ["foo", "foo\\.bar3$", "^line 17", "日本", "h.llo", "nope", "^$"] {
			let rx = re(pat);
			for line in [0, 3, 1024, 2500, n - 1] {
				for col in [0, 5] {
					for fwd in [true, false] {
						let (rc, mc) = (r.idx_at(line, col), m.idx_at(line, col));
						let (a, b) = (r.find(&rx, rc, fwd), m.find(&rx, mc, fwd));
						let (a, b) = (a.map(|(s, e, w)| (r.line_col(s), r.line_col(e), w)), b.map(|(s, e, w)| (m.line_col(s), m.line_col(e), w)));
						assert_eq!(a, b, "find {pat} from {line}:{col} fwd={fwd}");
					}
				}
			}
		}
	}

	#[test]
	fn mapped_matches_rope() {
		let (r, m) = open_both("m_lf.txt", &sample(false));
		assert!(m.large() && !r.large());
		check_same(&r, &m);
	}

	#[test]
	fn mapped_matches_rope_crlf() {
		let (r, m) = open_both("m_crlf.txt", &sample(true));
		assert_eq!(m.newline(), "\r\n");
		check_same(&r, &m);
	}

	#[test]
	fn mapped_edge_cases() {
		// invalid UTF-8: every bad byte is one char, nothing panics
		let dir = std::env::temp_dir().join("jot_buffer_test");
		let p = dir.join("m_bad.txt");
		std::fs::write(&p, [b'a', 0xff, b'b', 0xE2, 0x82, b'\n', b'x']).unwrap();
		let m = Buffer::open_mapped(&p).unwrap();
		while m.scanning() {}
		assert_eq!((m.line_len(0), m.line_text(0).chars().count()), (5, 5));
		assert_eq!(m.next_idx(m.next_idx(0)), 2);
		assert_eq!(m.prev_idx(m.line_end(0)), 4);
		// files that end with a newline, and an empty-ish one
		for text in ["a\n", "\n", "a", "a\n\n"] {
			let (r, m) = open_both("m_edge.txt", text);
			assert_eq!((r.len_lines(), r.text_lines()), (m.len_lines(), m.text_lines()), "{text:?}");
			assert_eq!(r.find(&re("a"), 0, false).is_some(), m.find(&re("a"), 0, false).is_some());
		}
		// invalid bytes survive an edit and a save untouched
		let (_, mut m) = open_both("m_raw.txt", "ab\n");
		std::fs::write(dir.join("m_raw2.txt"), [b'a', 0xff, b'\n', b'z']).unwrap();
		let mut m2 = Buffer::open_mapped(&dir.join("m_raw2.txt")).unwrap();
		while m2.scanning() {}
		m2.edit(m2.line_end(1), 0, "!", 0, 0, EditKind::Typing);
		m2.save(&dir.join("m_raw3.txt")).unwrap();
		assert_eq!(std::fs::read(dir.join("m_raw3.txt")).unwrap(), [b'a', 0xff, b'\n', b'z', b'!']);
		m.edit(0, 0, "x", 0, 1, EditKind::Typing);
		assert_eq!(m.slice_string(0, 99), "xab\n");
	}

	// ---- editing a large file: the same edits on a rope and on the piece table must agree

	// a tiny deterministic random number generator, so a failure can be replayed
	struct Lcg(u64);
	impl Lcg {
		fn next(&mut self, n: usize) -> usize {
			self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
			((self.0 >> 33) as usize) % n
		}
	}

	fn same_text(r: &Buffer, m: &Buffer, what: &str) {
		assert_eq!(r.len_lines(), m.len_lines(), "{what}: len_lines");
		assert_eq!(r.slice_string(0, r.len_chars()), m.slice_string(0, m.len_chars()), "{what}: text");
		let n = r.len_lines();
		for line in (0..n).step_by(13).chain([0, n - 1]) {
			assert_eq!(r.line_text(line), m.line_text(line), "{what}: line {line}");
			assert_eq!(m.line_col(m.line_to_char(line)), (line, 0), "{what}: line start {line}");
		}
		assert_eq!(r.text_lines(), m.text_lines(), "{what}: text_lines");
	}

	fn edits_match(name: &str, text: &str) {
		let (mut r, mut m) = open_both(name, text);
		let mut rng = Lcg(7);
		let inserts = ["x", "héllo", "\n", "a\nb\n\nc", "日本😀", "", "foo bar", "\n\n"];
		let big: String = (0..3000).map(|i| format!("pasted {i} foo é\n")).collect();   // more lines than STRIDE
		let mut states = vec![];
		for step in 0..400 {
			let n = r.len_lines();
			let (l1, c1) = (rng.next(n), rng.next(30));
			let (l2, c2) = if rng.next(3) == 0 { (rng.next(n), rng.next(30)) } else { (l1, c1 + rng.next(6)) };
			let (mut ra, mut rb) = (r.idx_at(l1, c1), r.idx_at(l2, c2));
			let (mut ma, mut mb) = (m.idx_at(l1, c1), m.idx_at(l2, c2));
			if ra > rb { std::mem::swap(&mut ra, &mut rb); std::mem::swap(&mut ma, &mut mb); }
			let ins = if step == 50 { &big } else { inserts[rng.next(inserts.len())] };
			let kind = [EditKind::Other, EditKind::Typing, EditKind::Backspace, EditKind::Delete][rng.next(4)];
			r.edit(ra, rb - ra, ins, ra, ra + ins.chars().count(), kind);
			m.edit(ma, mb - ma, ins, ma, ma + ins.len(), kind);
			if rng.next(4) == 0 { r.break_group(); m.break_group(); }
			if step % 40 == 0 { same_text(&r, &m, &format!("{name} step {step}")); }
			if step % 100 == 99 { states.push(r.slice_string(0, r.len_chars())); }
		}
		same_text(&r, &m, &format!("{name} after edits"));
		let after = r.slice_string(0, r.len_chars());
		// undo everything, then redo everything
		let mut undone = 0;
		while r.undo().is_some() {
			assert!(m.undo().is_some());
			undone += 1;
		}
		assert!(m.undo().is_none() && undone > 0);
		same_text(&r, &m, &format!("{name} undone"));
		assert_eq!(m.slice_string(0, m.len_chars()), text);
		while r.redo().is_some() {
			assert!(m.redo().is_some());
		}
		assert!(m.redo().is_none());
		assert_eq!(m.slice_string(0, m.len_chars()), after);
		// searching and lines still work on the edited document
		let rx = re("foo");
		for fwd in [true, false] {
			let a = r.find(&rx, 0, fwd).map(|(s, e, w)| (r.line_col(s), r.line_col(e), w));
			let b = m.find(&rx, 0, fwd).map(|(s, e, w)| (m.line_col(s), m.line_col(e), w));
			assert_eq!(a, b, "find fwd={fwd}");
		}
		// saving: a copy, then in place; the saved file is what the rope holds, and editing goes on
		let dir = std::env::temp_dir().join("jot_buffer_test");
		let copy = dir.join(format!("{name}.copy"));
		m.save(&copy).unwrap();
		assert_eq!(std::fs::read_to_string(&copy).unwrap(), after);
		m.save(&dir.join(name)).unwrap();
		assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), after);
		assert!(!dir.join(format!("{name}.jot-tmp")).exists());
		while m.scanning() { std::thread::sleep(std::time::Duration::from_millis(2)); }
		same_text(&r, &m, &format!("{name} after save"));
		// the history survived the save: undo everything again, then redo everything
		while r.undo().is_some() {
			assert!(m.undo().is_some());
		}
		assert!(m.undo().is_none());
		assert_eq!(m.slice_string(0, m.len_chars()), text);
		while r.redo().is_some() {
			assert!(m.redo().is_some());
		}
		assert_eq!(m.slice_string(0, m.len_chars()), after);
		same_text(&r, &m, &format!("{name} undone and redone after save"));
		m.edit(0, 0, "NEW", 0, 3, EditKind::Other);
		assert_eq!(&m.slice_string(0, 5)[..3], "NEW");
	}

	#[test]
	fn mapped_edits_match_rope() {
		edits_match("e_lf.txt", &sample(false));
	}

	#[test]
	fn mapped_edits_match_rope_crlf() {
		edits_match("e_crlf.txt", &sample(true));
	}

	// big deletions out of the file, an undone step waiting in the redo stack, then a save in place
	#[test]
	fn undo_and_redo_survive_a_save_in_place() {
		let (mut r, mut m) = open_both("p_undo.txt", &sample(false));
		let original = sample(false);
		let path = std::env::temp_dir().join("jot_buffer_test").join("p_undo.txt");
		fn cut(b: &mut Buffer, l1: usize, l2: usize) {
			let (a, z) = (b.idx_at(l1, 0), b.idx_at(l2, 0));
			b.edit(a, z - a, "", a, a, EditKind::Other);
		}
		fn put(b: &mut Buffer, line: usize, text: &str) {
			let a = b.idx_at(line, 0);
			b.edit(a, 0, text, a, a, EditKind::Other);
		}
		for b in [&mut r, &mut m] {
			cut(b, 100, 2000);
			put(b, 5, "typed line\n日本\n");
			cut(b, 50, 400);
		}
		assert!(r.undo().is_some() && m.undo().is_some());        // the last cut waits in the redo stack
		m.save(&path).unwrap();
		while m.scanning() { std::thread::sleep(std::time::Duration::from_millis(2)); }
		same_text(&r, &m, "after save");
		assert!(m.redo().is_some() && r.redo().is_some());         // the step that was undone before the save
		same_text(&r, &m, "redo after save");
		while r.undo().is_some() {
			assert!(m.undo().is_some());
		}
		assert!(m.undo().is_none());
		assert_eq!(m.slice_string(0, m.len_chars()), original);    // all the way back to the file as it was opened
		same_text(&r, &m, "undone after save");
		while r.redo().is_some() {
			assert!(m.redo().is_some());
		}
		same_text(&r, &m, "redone after save");
		m.save(&path).unwrap();                                    // and again: the history keeps going through a second save
		while m.scanning() { std::thread::sleep(std::time::Duration::from_millis(2)); }
		while r.undo().is_some() {
			assert!(m.undo().is_some());
		}
		assert_eq!(m.slice_string(0, m.len_chars()), original);
	}

	#[test]
	fn snapshot_search_matches_and_stops() {
		let (mut r, mut m) = open_both("e_snap.txt", &sample(false));
		let big: String = (0..3000).map(|i| format!("pasted {i} zzz\n")).collect();
		let (ra, ma) = (r.idx_at(10, 0), m.idx_at(10, 0));
		r.edit(ra, 0, &big, ra, ra, EditKind::Other);
		m.edit(ma, 0, &big, ma, ma, EditKind::Other);
		let snap = m.snapshot().unwrap();
		m.edit(0, 0, "changed after the snapshot\n", 0, 0, EditKind::Other);   // must not show up in the copy
		let rx = re("pasted 2999 zzz");
		let stop = AtomicBool::new(false);
		let a = r.find(&rx, 0, true).map(|(s, e, _)| (r.line_col(s), r.line_col(e)));
		let b = std::thread::spawn(move || snap.find_until(&rx, 0, true, &stop).map(|(s, e, _)| (snap.line_col(s), snap.line_col(e)))).join().unwrap();
		assert_eq!(a, b);
		assert!(a.is_some());
		let stopped = AtomicBool::new(true);
		assert!(m.snapshot().unwrap().find_until(&re("foo"), 0, true, &stopped).is_none());
		assert!(r.snapshot().is_none());
	}

	#[test]
	fn mapped_edits_wait_for_the_index() {
		let dir = std::env::temp_dir().join("jot_buffer_test");
		std::fs::create_dir_all(&dir).unwrap();
		std::fs::write(dir.join("e_wait.txt"), "abc\n").unwrap();
		let mut m = Buffer::open_mapped(&dir.join("e_wait.txt")).unwrap();
		while m.scanning() {}
		assert!(!m.read_only());
		m.edit(0, 1, "", 0, 0, EditKind::Other);          // delete everything, one piece at a time
		m.edit(0, 3, "", 0, 0, EditKind::Other);
		assert_eq!((m.len_lines(), m.len_chars(), m.line_text(0).into_owned()), (1, 0, String::new()));
		m.undo();
		assert_eq!(m.slice_string(0, 99), "bc\n");
	}

	#[test]
	fn small_files_stay_ropes() {
		let (_, m) = open_both("m_small.txt", "hi\n");
		assert!(m.large());
		let b = Buffer::open(&std::env::temp_dir().join("jot_buffer_test").join("m_small.txt")).unwrap();
		assert!(!b.read_only());
	}

	// ---- what a language server is told

	// the byte offset in `s` of an LSP position (line, UTF-16 column)
	fn lsp_offset(s: &str, (line, units): (usize, usize)) -> usize {
		let start = s.split_inclusive('\n').take(line).map(str::len).sum::<usize>();
		let mut n = 0;
		for (i, c) in s[start..].char_indices() {
			if n >= units {
				return start + i;
			}
			n += c.len_utf16();
		}
		s.len()
	}

	// a server's copy of the text, kept by applying the Changes the way a server does
	fn mirror(b: &mut Buffer, shadow: &mut String, what: &str) {
		for c in b.take_changes() {
			let (a, z) = (lsp_offset(shadow, c.start), lsp_offset(shadow, c.end));
			assert!(a <= z, "{what}: {c:?}");
			shadow.replace_range(a..z, &c.text);
		}
		assert_eq!(*shadow, b.slice_string(0, b.len_chars()), "{what}");
	}

	#[test]
	fn lsp_positions_count_utf16() {
		let b = Buffer::from_text("a😀b\r\nhé日本\n");
		assert_eq!(b.lsp_position(0), (0, 0));
		assert_eq!(b.lsp_position(2), (0, 3));         // after the emoji: two UTF-16 units
		assert_eq!(b.lsp_position(3), (0, 4));         // end of line 0, before the \r\n
		assert_eq!(b.lsp_position(5), (1, 0));
		assert_eq!(b.lsp_position(9), (1, 4));
		assert_eq!(b.lsp_position(99), (2, 0));        // clamped to the end
		assert_eq!(b.idx_from_lsp(0, 3), 2);
		assert_eq!(b.idx_from_lsp(0, 2), 2);           // inside the pair: rounded up
		assert_eq!(b.idx_from_lsp(0, 99), 3);          // clamped to the end of the line
		assert_eq!(b.idx_from_lsp(1, 2), 7);
		assert_eq!(b.idx_from_lsp(9, 0), b.len_chars());
		for idx in 0..=b.len_chars() {
			if b.normalize(idx) == idx {
				let (l, u) = b.lsp_position(idx);
				assert_eq!(b.idx_from_lsp(l, u), idx, "round trip of {idx}");
			}
		}
	}

	#[test]
	fn tracked_changes_rebuild_the_text() {
		for text in ["a😀b\nhé日本\n\nlast", "a😀b\r\nhé日本\r\n\r\nlast", ""] {
			let mut b = Buffer::from_text(text);
			assert!(!b.tracking());
			b.edit(0, 0, "ignored", 0, 0, EditKind::Other);   // not tracked yet: nothing is recorded
			assert!(b.take_changes().is_empty());
			b.undo();
			b.track(true);
			let mut shadow = text.to_owned();
			let mut rng = Lcg(11);
			let inserts = ["x", "😀é", "\n", "a\nb\n\nc", "日本", "", "foo bar", "\r\n"];
			for step in 0..300 {
				let n = b.len_chars();
				let a = b.normalize(rng.next(n + 1));
				let z = b.normalize((a + rng.next(8)).min(n));
				let ins = inserts[rng.next(inserts.len())];
				let kind = [EditKind::Other, EditKind::Typing, EditKind::Backspace, EditKind::Delete][rng.next(4)];
				if step % 7 == 0 {
					b.begin_step();
				}
				b.edit(a, z - a, ins, a, a, kind);
				if step % 7 == 3 {
					b.end_step();
				}
				if rng.next(5) == 0 {
					b.break_group();
				}
				if step % 10 == 0 {
					mirror(&mut b, &mut shadow, &format!("{text:?} step {step}"));
				}
			}
			mirror(&mut b, &mut shadow, "after the edits");
			while b.undo().is_some() {
				mirror(&mut b, &mut shadow, "undo");
			}
			assert_eq!(shadow, text);
			while b.redo().is_some() {
				mirror(&mut b, &mut shadow, "redo");
			}
			b.append("output");
			mirror(&mut b, &mut shadow, "append");
			b.track(false);
			b.edit(0, 0, "y", 0, 0, EditKind::Other);
			assert!(b.take_changes().is_empty() && !b.tracking());
		}
	}

	#[test]
	fn a_large_file_is_never_tracked() {
		let (_, mut m) = open_both("t_large.txt", "abc\n");
		m.track(true);
		assert!(!m.tracking());
		m.edit(0, 0, "x", 0, 1, EditKind::Typing);
		assert!(m.take_changes().is_empty());
		assert_eq!(m.lsp_position(m.idx_at(0, 2)), (0, 2));
		assert_eq!(m.idx_from_lsp(0, 2), m.idx_at(0, 2));
	}
}