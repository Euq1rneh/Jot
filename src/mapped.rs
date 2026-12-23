// A huge file, edited without reading it. The file is memory-mapped (the OS loads only the pages
// that are looked at) and the document is a PIECE TABLE: a list of byte ranges, each pointing into
// either the untouched file (Orig) or a buffer holding everything typed since (Add). Editing splits
// and swaps pieces; the file is never copied or rewritten until you save.
//
// A background thread builds a sparse line index of the ORIGINAL file: the start of every STRIDE-th
// line. Finding line N is a jump to the nearest checkpoint plus at most STRIDE-1 memchr calls. Each
// piece knows how many newlines it holds, so a line lookup is: binary search over the pieces, then
// the same checkpoint trick inside one piece.
//
// Positions here are BYTE offsets in the document (Buffer's positions are chars when it holds a
// rope). Text is decoded one byte at a time: every invalid UTF-8 byte shows as one U+FFFD, so
// columns stay consistent between decode_at, decode_before, count_chars and skip_chars. Saving
// writes the raw bytes, so invalid bytes survive untouched.
//
// Undo records the pieces that were cut and the pieces that were put in, so deleting a gigabyte
// costs a few descriptors, not a gigabyte of memory.

use std::borrow::Cow;
use std::cell::Cell;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use memchr::{memchr, memchr_iter, memrchr};
use memmap2::{Mmap, MmapMut};

use crate::buffer::EditKind;

const STRIDE: usize = 1024;        // one checkpoint per this many lines
const SCAN_CHUNK: usize = 16 << 20;
const MAX_UNDO: usize = 20_000;
const UNDO_KEEP: usize = 64 << 20;   // per undo / redo stack: how much deleted file text is kept in memory across a save

struct IndexState {
	checkpoints: Vec<usize>,       // checkpoints[k] = byte offset where ORIGINAL line k * STRIDE starts
	newlines: usize,               // newlines found so far
	done: bool,
}

// the same line index as IndexState, for the typed-text buffer (which only ever grows)
#[derive(Clone)]
struct AddIdx {
	cps: Vec<usize>,               // cps[k] = offset in the buffer where its line k * STRIDE starts
	newlines: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Src {
	Orig,
	Add,
}

// bytes start..start+len of the file (Orig) or of the typed-text buffer (Add)
#[derive(Clone, Copy, Debug)]
struct Piece {
	src: Src,
	start: usize,
	len: usize,
	nl: usize,                     // newlines inside the piece (only valid once editing started)
	l0: usize,                     // newlines in its source (file or typed text) before `start`
}

// one undo step: `inserted` replaced `removed` at `at`
struct Rec {
	at: usize,
	removed: Vec<Piece>,
	inserted: Vec<Piece>,
	caret_before: usize,
	caret_after: usize,
	kind: EditKind,
}

pub struct Mapped {
	path: PathBuf,
	map: Arc<Mmap>,
	index: Arc<Mutex<IndexState>>,
	cancel: Arc<AtomicBool>,       // stops the scan when the buffer is dropped (:e another file)
	cache: Cell<(usize, usize)>,   // (orig line, start offset) of the last orig_line_start lookup
	crlf: bool,
	add: Arc<Vec<u8>>,             // shared with search snapshots; a copy is made only if edited while one runs
	add_idx: AddIdx,
	pieces: Vec<Piece>,
	starts: Vec<(usize, usize)>,   // per piece: (document offset where it starts, newlines before it)
	total: usize,                  // document size in bytes
	total_nl: usize,               // newlines in the document (valid once editing started)
	edited: bool,                  // false: the document is the file, and `nl` of its piece is unknown
	undo: Vec<Rec>,
	redo: Vec<Rec>,
	group_open: bool,
}

impl Drop for Mapped {
	fn drop(&mut self) {
		self.cancel.store(true, Ordering::Relaxed);
	}
}

fn scan(map: Arc<Mmap>, index: Arc<Mutex<IndexState>>, cancel: Arc<AtomicBool>) {
	let (mut newlines, mut off) = (0, 0);
	while off < map.len() {
		if cancel.load(Ordering::Relaxed) {
			return;
		}
		let end = (off + SCAN_CHUNK).min(map.len());
		let mut found = Vec::new();
		for p in memchr_iter(b'\n', &map[off..end]) {
			newlines += 1;
			if newlines % STRIDE == 0 {
				found.push(off + p + 1);
			}
		}
		let mut st = index.lock().unwrap();
		st.checkpoints.extend(found);
		st.newlines = newlines;
		drop(st);
		off = end;
	}
	index.lock().unwrap().done = true;
}

// ---------------------------------------------------------------- decoding

// the char at byte offset i and how many bytes it takes
pub fn decode_at(b: &[u8], i: usize) -> (char, usize) {
	let c = b[i];
	if c < 0x80 {
		return (c as char, 1);
	}
	let w = match c {
		0xC2..=0xDF => 2,
		0xE0..=0xEF => 3,
		0xF0..=0xF4 => 4,
		_ => return ('\u{FFFD}', 1),
	};
	match b.get(i..i + w).and_then(|s| std::str::from_utf8(s).ok()) {
		Some(s) => (s.chars().next().unwrap(), w),
		None => ('\u{FFFD}', 1),
	}
}

// the char that ends at byte offset i (i > 0) and how many bytes it takes
pub fn decode_before(b: &[u8], i: usize) -> (char, usize) {
	if b[i - 1] < 0x80 {
		return (b[i - 1] as char, 1);
	}
	for w in 2..=4 {
		if i >= w {
			let (c, cw) = decode_at(b, i - w);
			if cw == w {
				return (c, w);
			}
		}
	}
	('\u{FFFD}', 1)
}

fn chars(b: &[u8]) -> impl Iterator<Item = (char, usize)> + '_ {
	let mut i = 0;
	std::iter::from_fn(move || {
		if i >= b.len() {
			return None;
		}
		let (c, w) = decode_at(b, i);
		i += w;
		Some((c, w))
	})
}

pub fn count_chars(b: &[u8]) -> usize {
	match std::str::from_utf8(b) {
		Ok(s) => s.chars().count(),
		Err(_) => chars(b).count(),
	}
}

// byte offset after the first n chars (or the end)
fn skip_chars(b: &[u8], n: usize) -> usize {
	let mut i = 0;
	for _ in 0..n {
		if i >= b.len() {
			break;
		}
		i += decode_at(b, i).1;
	}
	i
}

fn text_of(b: &[u8]) -> Cow<'_, str> {
	match std::str::from_utf8(b) {
		Ok(s) => Cow::Borrowed(s),
		Err(_) => Cow::Owned(chars(b).map(|(c, _)| c).collect()),
	}
}

// ---------------------------------------------------------------- pieces and undo records

// append a piece, joining it to the previous one when they are neighbours in the same source
fn push_merge(v: &mut Vec<Piece>, p: Piece) {
	if p.len == 0 {
		return;
	}
	if let Some(l) = v.last_mut() {
		if l.src == p.src && l.start + l.len == p.start {
			l.len += p.len;
			l.nl += p.nl;
			return;
		}
	}
	v.push(p);
}

fn plen(v: &[Piece]) -> usize {
	v.iter().map(|p| p.len).sum()
}

// fold a new edit into the last undo step (typing, backspacing, deleting in a row)
fn merge_rec(last: &mut Rec, new: &Rec) -> bool {
	if last.kind != new.kind {
		return false;
	}
	match new.kind {
		EditKind::Typing if new.removed.is_empty() && last.removed.is_empty() && last.at + plen(&last.inserted) == new.at => {
			match (last.inserted.last_mut(), new.inserted.first()) {
				(Some(a), Some(b)) if a.src == Src::Add && a.start + a.len == b.start => {
					a.len += b.len;
					a.nl += b.nl;
				}
				_ => return false,
			}
		}
		EditKind::Backspace if new.inserted.is_empty() && last.inserted.is_empty() && new.at + plen(&new.removed) == last.at => {
			let mut r = Vec::new();
			for p in new.removed.iter().chain(&last.removed) {
				push_merge(&mut r, *p);
			}
			last.removed = r;
			last.at = new.at;
		}
		EditKind::Delete if new.inserted.is_empty() && last.inserted.is_empty() && new.at == last.at => {
			for p in &new.removed {
				push_merge(&mut last.removed, *p);
			}
		}
		_ => return false,
	}
	last.caret_after = new.caret_after;
	true
}

fn same_file(a: &Path, b: &Path) -> bool {
	matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

// ---------------------------------------------------------------- the mapped file

impl Mapped {
	pub fn open(path: &Path) -> io::Result<Self> {
		let file = File::open(path)?;
		//  if another program truncates the file while it is mapped, reading it can crash
		// (SIGBUS). An editor of huge files accepts that; lock the file or copy it if it ever matters.
		let map = Arc::new(unsafe { Mmap::map(&file)? });
		let index = Arc::new(Mutex::new(IndexState { checkpoints: vec![0], newlines: 0, done: false }));
		let cancel = Arc::new(AtomicBool::new(false));
		let head = &map[..map.len().min(1 << 16)];
		let crlf = memchr(b'\n', head).is_some_and(|p| p > 0 && head[p - 1] == b'\r');
		{
			let (m, i, c) = (map.clone(), index.clone(), cancel.clone());
			std::thread::spawn(move || scan(m, i, c));
		}
		let pieces = if map.is_empty() { vec![] } else { vec![Piece { src: Src::Orig, start: 0, len: map.len(), nl: 0, l0: 0 }] };
		let mut m = Self {
			path: path.to_path_buf(), map, index, cancel, cache: Cell::new((0, 0)), crlf,
			add: Arc::new(Vec::new()), add_idx: AddIdx { cps: vec![0], newlines: 0 }, pieces, starts: Vec::new(), total: 0, total_nl: 0, edited: false,
			undo: Vec::new(), redo: Vec::new(), group_open: false,
		};
		m.reindex();
		Ok(m)
	}

	pub fn len(&self) -> usize {
		self.total
	}

	pub fn crlf(&self) -> bool {
		self.crlf
	}

	// the line index of the file is still being built (editing waits for it)
	pub fn scanning(&self) -> bool {
		!self.index.lock().unwrap().done
	}

	// lines found so far (exact once the scan is done)
	pub fn lines(&self) -> usize {
		if self.edited { self.total_nl + 1 } else { self.index.lock().unwrap().newlines + 1 }
	}

	pub fn ends_with_newline(&self) -> bool {
		self.total > 0 && self.byte_at(self.total - 1) == b'\n'
	}

	// ---------------------------------------------------------------- reading bytes

	fn pbytes(&self, i: usize) -> &[u8] {
		let p = &self.pieces[i];
		match p.src {
			Src::Orig => &self.map[p.start..p.start + p.len],
			Src::Add => &self.add[p.start..p.start + p.len],
		}
	}

	// the piece that holds document offset v (v < total)
	fn piece_at(&self, v: usize) -> usize {
		self.starts.partition_point(|s| s.0 <= v).saturating_sub(1)
	}

	fn byte_at(&self, v: usize) -> u8 {
		let i = self.piece_at(v);
		self.pbytes(i)[v - self.starts[i].0]
	}

	// bytes a..b of the document: borrowed when they sit in one piece, copied when they do not
	fn read(&self, a: usize, b: usize) -> Cow<'_, [u8]> {
		let b = b.min(self.total);
		if a >= b {
			return Cow::Borrowed(&[]);
		}
		let i = self.piece_at(a);
		let s = self.starts[i].0;
		if b <= s + self.pieces[i].len {
			return Cow::Borrowed(&self.pbytes(i)[a - s..b - s]);
		}
		let mut out = Vec::with_capacity(b - a);
		let (mut pos, mut k) = (a, i);
		while pos < b {
			let pb = self.pbytes(k);
			let s = self.starts[k].0;
			let to = (b - s).min(pb.len());
			out.extend_from_slice(&pb[pos - s..to]);
			pos = s + to;
			k += 1;
		}
		Cow::Owned(out)
	}

	fn text_range(&self, a: usize, b: usize) -> Cow<'_, str> {
		match self.read(a, b) {
			Cow::Borrowed(s) => text_of(s),
			Cow::Owned(v) => Cow::Owned(text_of(&v).into_owned()),
		}
	}

	// the first '\n' at or after `from`
	fn next_nl(&self, from: usize) -> Option<usize> {
		if from >= self.total {
			return None;
		}
		let mut i = self.piece_at(from);
		let mut off = from - self.starts[i].0;
		loop {
			if let Some(k) = memchr(b'\n', &self.pbytes(i)[off..]) {
				return Some(self.starts[i].0 + off + k);
			}
			i += 1;
			if i >= self.pieces.len() {
				return None;
			}
			off = 0;
		}
	}

	// the last '\n' before `before`
	fn prev_nl(&self, before: usize) -> Option<usize> {
		if before == 0 || self.total == 0 {
			return None;
		}
		let mut i = self.piece_at(before - 1);
		let mut end = before - self.starts[i].0;
		loop {
			if let Some(k) = memrchr(b'\n', &self.pbytes(i)[..end]) {
				return Some(self.starts[i].0 + k);
			}
			if i == 0 {
				return None;
			}
			i -= 1;
			end = self.pieces[i].len;
		}
	}

	// ---------------------------------------------------------------- lines

	// newlines before byte o of the ORIGINAL file (needs the finished index)
	fn orig_line_of(&self, o: usize) -> usize {
		let o = o.min(self.map.len());
		let (k, off) = {
			let st = self.index.lock().unwrap();
			let k = st.checkpoints.partition_point(|&c| c <= o) - 1;
			(k, st.checkpoints[k])
		};
		k * STRIDE + memchr_iter(b'\n', &self.map[off..o]).count()
	}

	// byte offset where line `line` of the ORIGINAL file starts (the end of the file past the last line)
	fn orig_line_start(&self, line: usize) -> usize {
		let b = &self.map[..];
		let (cp_line, cp_off) = {
			let st = self.index.lock().unwrap();
			let k = (line / STRIDE).min(st.checkpoints.len() - 1);
			(k * STRIDE, st.checkpoints[k])
		};
		let (cl, co) = self.cache.get();
		let (mut l, mut p) = if cl >= cp_line && cl <= line { (cl, co) } else { (cp_line, cp_off) };
		while l < line {
			match memchr(b'\n', &b[p..]) {
				Some(i) => {
					p += i + 1;
					l += 1;
				}
				None => return b.len(),
			}
		}
		self.cache.set((line, p));
		p
	}

	// newlines before byte o of a source
	fn src_line_of(&self, src: Src, o: usize) -> usize {
		match src {
			Src::Orig => self.orig_line_of(o),
			Src::Add => {
				let o = o.min(self.add.len());
				let k = self.add_idx.cps.partition_point(|&c| c <= o) - 1;
				k * STRIDE + memchr_iter(b'\n', &self.add[self.add_idx.cps[k]..o]).count()
			}
		}
	}

	// byte offset where line `line` of a source starts (the end of the source past the last line)
	fn src_line_start(&self, src: Src, line: usize) -> usize {
		if src == Src::Orig {
			return self.orig_line_start(line);
		}
		let cps = &self.add_idx.cps;
		let k = (line / STRIDE).min(cps.len() - 1);
		let (mut l, mut p) = (k * STRIDE, cps[k]);
		while l < line {
			match memchr(b'\n', &self.add[p..]) {
				Some(i) => {
					p += i + 1;
					l += 1;
				}
				None => return self.add.len(),
			}
		}
		p
	}

	// document offset where a line starts (the end of the document for a line past the end)
	pub fn line_start(&self, line: usize) -> usize {
		if line == 0 || self.pieces.is_empty() {
			return 0;
		}
		let i = if self.pieces.len() == 1 {
			0
		} else {
			if line > self.total_nl {
				return self.total;
			}
			self.starts.partition_point(|s| s.1 < line) - 1
		};
		let p = self.pieces[i];
		let k = line - self.starts[i].1;      // the line starts after the k-th newline of this piece
		self.starts[i].0 + self.src_line_start(p.src, p.l0 + k).saturating_sub(p.start).min(p.len)
	}

	// (end of the text, start of the next line) for the line that starts at `start`
	fn bounds(&self, start: usize) -> (usize, Option<usize>) {
		match self.next_nl(start) {
			Some(nl) => {
				let hi = if nl > start && self.byte_at(nl - 1) == b'\r' { nl - 1 } else { nl };
				(hi, Some(nl + 1))
			}
			None => (self.total, None),
		}
	}

	// (start, text bytes) of a line
	fn line_span(&self, line: usize) -> (usize, Cow<'_, [u8]>) {
		let start = self.line_start(line);
		let hi = self.bounds(start).0;
		(start, self.read(start, hi))
	}

	pub fn line_len(&self, line: usize) -> usize {
		count_chars(&self.line_span(line).1)
	}

	pub fn line_text(&self, line: usize) -> Cow<'_, str> {
		let start = self.line_start(line);
		self.text_range(start, self.bounds(start).0)
	}

	pub fn line_slice(&self, line: usize, from_col: usize, to_col: usize) -> String {
		let (_, sl) = self.line_span(line);
		let a = skip_chars(&sl, from_col);
		let b = a + skip_chars(&sl[a..], to_col.saturating_sub(from_col));
		text_of(&sl[a..b]).into_owned()
	}

	// the position of a column of a line (clamped to the end of the line)
	pub fn idx_at(&self, line: usize, col: usize) -> usize {
		let (start, sl) = self.line_span(line);
		start + skip_chars(&sl, col)
	}

	pub fn char_to_line(&self, idx: usize) -> usize {
		if self.pieces.is_empty() {
			return 0;
		}
		let v = idx.min(self.total);
		let (i, off) = if v == self.total {
			let i = self.pieces.len() - 1;
			(i, self.pieces[i].len)
		} else {
			let i = self.piece_at(v);
			(i, v - self.starts[i].0)
		};
		let p = self.pieces[i];
		self.starts[i].1 + self.src_line_of(p.src, p.start + off).saturating_sub(p.l0)
	}

	pub fn line_col(&self, idx: usize) -> (usize, usize) {
		let idx = idx.min(self.total);
		let line = self.char_to_line(idx);
		let start = self.line_start(line);
		(line, count_chars(&self.read(start, idx.max(start))))
	}

	pub fn slice_string(&self, a: usize, b: usize) -> String {
		self.text_range(a, b).into_owned()
	}

	pub fn ch_at(&self, idx: usize) -> Option<(char, usize)> {
		if idx < self.total { Some(decode_at(&self.read(idx, idx + 4), 0)) } else { None }
	}

	pub fn ch_before(&self, idx: usize) -> Option<(char, usize)> {
		if idx > 0 && idx <= self.total {
			let w = self.read(idx.saturating_sub(4), idx);
			Some(decode_before(&w, w.len()))
		} else {
			None
		}
	}

	// move an offset that points into the middle of a multi-byte char back to its start
	pub fn snap(&self, idx: usize) -> usize {
		if idx == 0 || idx >= self.total {
			return idx;
		}
		let lo = idx.saturating_sub(3);
		let w = self.read(lo, idx + 4);
		let i = idx - lo;
		for back in 1..=3 {
			if i < back {
				break;
			}
			let s = i - back;
			if w[s] >= 0xC0 {
				let (_, wd) = decode_at(&w, s);
				return if s + wd > i { lo + s } else { idx };
			}
			if w[s] < 0x80 {
				break;
			}
		}
		idx
	}

	// (start offset, text) of every line from `line` to the end
	pub fn lines_from(&self, line: usize) -> impl Iterator<Item = (usize, Cow<'_, str>)> + '_ {
		let mut pos = Some(self.line_start(line));
		std::iter::from_fn(move || {
			let p = pos?;
			let (hi, next) = self.bounds(p);
			pos = next;
			Some((p, self.text_range(p, hi)))
		})
	}

	// (start offset, text) of the lines before `before`, last one first (usize::MAX = from the end)
	pub fn rev_lines(&self, before: usize) -> impl Iterator<Item = (usize, Cow<'_, str>)> + '_ {
		// position of the '\n' that ends the line (the end of the document for an unterminated last line)
		let mut nl = if before >= self.lines() {
			Some(self.total)
		} else {
			match self.line_start(before) {
				0 => None,
				s => Some(s - 1),
			}
		};
		std::iter::from_fn(move || {
			let at = nl?;
			let lo = self.prev_nl(at).map_or(0, |i| i + 1);
			let hi = if at < self.total && at > lo && self.byte_at(at - 1) == b'\r' { at - 1 } else { at };
			nl = if lo == 0 { None } else { Some(lo - 1) };
			Some((lo, self.text_range(lo, hi)))
		})
	}

	// ---------------------------------------------------------------- editing

	// recompute where each piece starts; the totals follow from that
	fn reindex(&mut self) {
		let (mut b, mut n) = (0, 0);
		self.starts.clear();
		for p in &self.pieces {
			self.starts.push((b, n));
			b += p.len;
			n += p.nl;
		}
		self.total = b;
		self.total_nl = n;
	}

	// drop empty pieces, join neighbours that are neighbours in their source too
	fn tidy(&mut self) {
		let mut out = Vec::with_capacity(self.pieces.len());
		for p in self.pieces.drain(..) {
			push_merge(&mut out, p);
		}
		self.pieces = out;
		self.reindex();
	}

	// make sure a piece starts exactly at document offset v; returns that piece's index
	fn split_at(&mut self, v: usize) -> usize {
		if v >= self.total {
			return self.pieces.len();
		}
		let i = self.piece_at(v);
		let off = v - self.starts[i].0;
		if off == 0 {
			return i;
		}
		let p = self.pieces[i];
		let left_nl = self.src_line_of(p.src, p.start + off) - p.l0;
		let left = Piece { len: off, nl: left_nl, ..p };
		let right = Piece {
			start: p.start + off,
			len: p.len - off,
			nl: p.nl - left_nl,
			l0: p.l0 + left_nl,
			..p
		};
		self.pieces[i] = left;
		self.pieces.insert(i + 1, right);
		self.reindex();
		i + 1
	}

	// replace `cut_len` bytes at `at` with `put`; returns the pieces that were cut out
	fn apply(&mut self, at: usize, cut_len: usize, put: Vec<Piece>) -> Vec<Piece> {
		let i = self.split_at(at);
		let j = self.split_at(at + cut_len);
		let removed: Vec<Piece> = self.pieces.splice(i..j, put).collect();
		self.tidy();
		removed
	}

	// the line counts of the pieces come from the finished index, so editing starts here
	fn start_editing(&mut self) {
		if let Some(p) = self.pieces.first_mut() {
			p.nl = self.index.lock().unwrap().newlines;
		}
		self.reindex();
		self.edited = true;
	}

	// append text to the typed-text buffer (and its line index); returns the piece that covers it
	fn add_text(&mut self, text: &str) -> Piece {
		self.add_bytes(text.as_bytes())
	}

	fn add_bytes(&mut self, bytes: &[u8]) -> Piece {
		let start = self.add.len();
		let l0 = self.add_idx.newlines;
		for p in memchr_iter(b'\n', bytes) {
			self.add_idx.newlines += 1;
			if self.add_idx.newlines % STRIDE == 0 {
				self.add_idx.cps.push(start + p + 1);
			}
		}
		Arc::make_mut(&mut self.add).extend_from_slice(bytes);
		Piece { src: Src::Add, start, len: bytes.len(), nl: self.add_idx.newlines - l0, l0 }
	}

	// A frozen copy of the document for a background search: it shares the file and the typed text,
	// and has no undo history. Later edits to the original do not show up in it.
	pub fn snapshot(&self) -> Mapped {
		Mapped {
			path: self.path.clone(), map: self.map.clone(), index: self.index.clone(),
			cancel: Arc::new(AtomicBool::new(false)),   // its own flag: dropping the copy must not stop the line scan
			cache: Cell::new((0, 0)), crlf: self.crlf, add: self.add.clone(), add_idx: self.add_idx.clone(),
			pieces: self.pieces.clone(), starts: self.starts.clone(), total: self.total, total_nl: self.total_nl,
			edited: self.edited, undo: Vec::new(), redo: Vec::new(), group_open: false,
		}
	}

	// Replace `remove_len` bytes at `at` with `insert`. Does nothing while the index is still being built.
	pub fn edit(&mut self, at: usize, remove_len: usize, insert: &str, caret_before: usize, caret_after: usize, kind: EditKind) {
		if self.scanning() || (remove_len == 0 && insert.is_empty()) {
			return;
		}
		if !self.edited {
			self.start_editing();
		}
		let at = at.min(self.total);
		let end = at.saturating_add(remove_len).min(self.total);
		let mut put = Vec::new();
		if !insert.is_empty() {
			put.push(self.add_text(insert));
		}
		let removed = self.apply(at, end - at, put.clone());
		self.redo.clear();
		let rec = Rec { at, removed, inserted: put, caret_before, caret_after, kind };
		if !(self.group_open && self.undo.last_mut().is_some_and(|l| merge_rec(l, &rec))) {
			self.undo.push(rec);
			if self.undo.len() > MAX_UNDO {
				self.undo.drain(..MAX_UNDO / 10);
			}
		}
		self.group_open = true;
	}

	pub fn break_group(&mut self) {
		self.group_open = false;
	}

	// (undo and redo wait for the line index too: a saved file starts scanning again, with its history kept)
	pub fn undo(&mut self) -> Option<usize> {
		if self.undo.is_empty() || self.scanning() {
			return None;
		}
		if !self.edited {
			self.start_editing();
		}
		let r = self.undo.pop()?;
		self.apply(r.at, plen(&r.inserted), r.removed.clone());
		let caret = r.caret_before;
		self.redo.push(r);
		self.group_open = false;
		Some(caret)
	}

	pub fn redo(&mut self) -> Option<usize> {
		if self.redo.is_empty() || self.scanning() {
			return None;
		}
		if !self.edited {
			self.start_editing();
		}
		let r = self.redo.pop()?;
		self.apply(r.at, plen(&r.removed), r.inserted.clone());
		let caret = r.caret_after;
		self.undo.push(r);
		self.group_open = false;
		Some(caret)
	}

	// ---------------------------------------------------------------- saving

	// Undo records point into the file for text that was deleted from it. The file is about to be replaced, so
	// that text is copied into the typed-text buffer. Each stack keeps its newest steps that need at most
	// UNDO_KEEP bytes of it; older steps are dropped.
	fn detach_history(&mut self) {
		let map = self.map.clone();
		for undo in [true, false] {
			let mut recs = std::mem::take(if undo { &mut self.undo } else { &mut self.redo });
			let (mut used, mut cut) = (0, 0);
			for (i, r) in recs.iter().enumerate().rev() {
				used += r.removed.iter().chain(&r.inserted).filter(|p| p.src == Src::Orig).map(|p| p.len).sum::<usize>();
				if used > UNDO_KEEP {
					cut = i + 1;
					break;
				}
			}
			recs.drain(..cut);
			for r in &mut recs {
				for p in r.removed.iter_mut().chain(r.inserted.iter_mut()) {
					if p.src == Src::Orig {
						*p = self.add_bytes(&map[p.start..p.start + p.len]);
					}
				}
			}
			*(if undo { &mut self.undo } else { &mut self.redo }) = recs;
		}
	}

	fn write_to(&self, path: &Path) -> io::Result<()> {
		let mut w = BufWriter::with_capacity(1 << 20, File::create(path)?);
		for i in 0..self.pieces.len() {
			w.write_all(self.pbytes(i))?;
		}
		w.flush()
	}

	// Another path: write a copy. The file that is open: write a temp file next to it, then swap it in
	// and map the new file. (Windows cannot replace a mapped file, so the mapping is let go first.)
	// The undo history survives an in-place save: deleted file text that undo needs is copied out of the old
	// file first (detach_history), and the new Mapped starts with the old typed-text buffer and the records.
	// `rewrite`: the file on disk is not the one that was opened, so it is written even without edits.
	pub fn save(&mut self, target: &Path, rewrite: bool) -> io::Result<()> {
		if !same_file(&self.path, target) {
			return self.write_to(target);
		}
		if !self.edited && !rewrite {
			return Ok(());
		}
		let mut name = target.file_name().unwrap_or_default().to_os_string();
		name.push(".jot-tmp");
		let tmp = target.with_file_name(name);
		if let Err(e) = self.write_to(&tmp) {
			let _ = fs::remove_file(&tmp);
			return Err(e);
		}
		self.detach_history();
		let placeholder = MmapMut::map_anon(1)?.make_read_only()?;
		drop(std::mem::replace(&mut self.map, Arc::new(placeholder)));
		let mut res = fs::rename(&tmp, &self.path);
		for _ in 0..20 {
			if res.is_ok() {
				break;
			}
			std::thread::sleep(Duration::from_millis(50));   // the scan thread or a virus scanner may still hold the file
			res = fs::rename(&tmp, &self.path);
		}
		match res {
			Ok(()) => {
				let mut fresh = Mapped::open(&self.path.clone())?;
				fresh.add = std::mem::take(&mut self.add);
				fresh.add_idx = std::mem::replace(&mut self.add_idx, AddIdx { cps: vec![0], newlines: 0 });
				fresh.undo = std::mem::take(&mut self.undo);
				fresh.redo = std::mem::take(&mut self.redo);
				*self = fresh;
				Ok(())
			}
			Err(e) => {
				let _ = fs::remove_file(&tmp);
				self.map = Arc::new(unsafe { Mmap::map(&File::open(&self.path)?)? });   // the old file is still there
				Err(e)
			}
		}
	}
}