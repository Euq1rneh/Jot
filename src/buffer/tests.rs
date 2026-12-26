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
	assert_eq!(std::fs::read_to_string(&p).unwrap(), "\u{feff}one\r\ntwo\r\n");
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

// in both, which have to have as many steps; how many
fn undo_all(r: &mut Buffer, m: &mut Buffer) -> usize {
	let n = std::iter::from_fn(|| r.undo().map(|_| assert!(m.undo().is_some()))).count();
	assert!(m.undo().is_none());
	n
}

fn redo_all(r: &mut Buffer, m: &mut Buffer) {
	while r.redo().is_some() {
		assert!(m.redo().is_some());
	}
	assert!(m.redo().is_none());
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
	assert!(undo_all(&mut r, &mut m) > 0);
	same_text(&r, &m, &format!("{name} undone"));
	assert_eq!(m.slice_string(0, m.len_chars()), text);
	redo_all(&mut r, &mut m);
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
	undo_all(&mut r, &mut m);
	assert_eq!(m.slice_string(0, m.len_chars()), text);
	redo_all(&mut r, &mut m);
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
	let snap = m.snapshot();
	m.edit(0, 0, "changed after the snapshot\n", 0, 0, EditKind::Other);   // must not show up in the copy
	let rx = re("pasted 2999 zzz");
	let stop = AtomicBool::new(false);
	let a = r.find(&rx, 0, true).map(|(s, e, _)| (r.line_col(s), r.line_col(e)));
	let b = std::thread::spawn(move || snap.find_until(&rx, 0, true, &stop).map(|(s, e, _)| (snap.line_col(s), snap.line_col(e)))).join().unwrap();
	assert_eq!(a, b);
	assert!(a.is_some());
	let stopped = AtomicBool::new(true);
	assert!(m.snapshot().find_until(&re("foo"), 0, true, &stopped).is_none());
	// of a normal file as well, and it is known whether the text is still the same
	let snap = r.snapshot();
	assert!(r.same_text(&snap));
	r.edit(0, 0, "x", 0, 0, EditKind::Other);
	assert!(!r.same_text(&snap) && snap.len_chars() + 1 == r.len_chars());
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

#[test]
#[cfg(unix)]      // Windows does not let another program replace a mapped file
fn a_large_file_that_was_replaced_outside_is_written_back_even_without_edits() {
	let dir = std::env::temp_dir().join("jot_buffer_replaced");
	std::fs::create_dir_all(&dir).unwrap();
	let (path, other) = (dir.join("big.txt"), dir.join("other.txt"));
	std::fs::write(&path, "mine\n").unwrap();
	let mut m = Buffer::open_mapped(&path).unwrap();
	m.disk = stamp(&path);
	assert!(!m.changed_outside(&path));
	std::fs::write(&other, "theirs, longer\n").unwrap();
	std::fs::rename(&other, &path).unwrap();
	assert!(m.changed_outside(&path));
	m.save(&path).unwrap();
	assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine\n");
}

#[test]
fn saving_replaces_the_file_in_one_step_and_a_failed_save_leaves_it_whole() {
	let dir = std::env::temp_dir().join("jot_safe_save");
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).unwrap();
	let (path, tmp) = (dir.join("a.txt"), dir.join("a.txt.jot-tmp"));
	let read = |p: &std::path::Path| std::fs::read_to_string(p).unwrap();
	Buffer::from_text("one\n").save(&path).unwrap();                // a new file
	Buffer::from_text("two\r\nlines\n").save(&path).unwrap();       // one that is there
	assert_eq!((read(&path).as_str(), tmp.exists()), ("two\r\nlines\n", false));

	std::fs::create_dir(&tmp).unwrap();                             // the temp file cannot be written
	assert!(Buffer::from_text("three").save(&path).is_err());
	assert_eq!(read(&path), "two\r\nlines\n");
	std::fs::remove_dir(&tmp).unwrap();

	#[cfg(unix)]
	{
		use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
		std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();
		symlink(&path, dir.join("link")).unwrap();
		Buffer::from_text("through the link").save(&dir.join("link")).unwrap();
		assert!(std::fs::symlink_metadata(dir.join("link")).unwrap().is_symlink());
		assert_eq!((read(&path).as_str(), path.metadata().unwrap().mode() & 0o777), ("through the link", 0o750));
		std::fs::hard_link(&path, dir.join("twin")).unwrap();
		Buffer::from_text("both names").save(&path).unwrap();
		assert_eq!((read(&dir.join("twin")).as_str(), tmp.exists()), ("both names", false));
	}
}

#[test]
fn the_next_matches_are_counted_from_the_caret_and_go_round() {
	let re = Regex::new("ab?").unwrap();
	let text = "ab é a\r\nx\r\nab a\r\n";          // matches at 0, 5, 11 and 14
	let dir = std::env::temp_dir().join("jot_near_test");
	std::fs::create_dir_all(&dir).unwrap();
	let path = dir.join("near.txt");
	std::fs::write(&path, text).unwrap();
	let mapped = Buffer::open_mapped(&path).unwrap();
	while mapped.scanning() { std::thread::yield_now(); }
	for b in [Buffer::from_text(text), mapped] {
		let near = |caret: usize, forward: bool, n: usize| -> Vec<String> {
			b.matches_near(&re, b.idx_at(caret / 10, caret % 10), forward, n).into_iter().map(|(s, e)| {
				assert_eq!(b.slice_string(s, e).len(), e - s);
				let (l, c) = b.line_col(s);
				format!("{l}:{}", b.line_slice(l, 0, c).chars().count())
			}).collect()
		};
		// carets are written as line * 10 + column
		assert_eq!(near(0, true, 1), ["0:0"]);
		assert_eq!(near(1, true, 2), ["0:0", "0:5"]);             // inside a match: it is the current one
		assert_eq!(near(2, true, 2), ["0:5", "2:0"]);
		assert_eq!(near(20, true, 3), ["2:0", "2:3", "0:0"]);
		assert_eq!(near(23, true, 99), ["2:3", "0:0", "0:5", "2:0"]);      // every one once
		assert_eq!(near(20, false, 2), ["2:0", "0:5"]);
		assert_eq!(near(0, false, 2), ["0:0", "2:3"]);
		assert_eq!(near(10, false, 99), ["0:5", "0:0", "2:3", "2:0"]);
	}
	let blank = Regex::new("x*").unwrap();
	assert!(Buffer::from_text("abc\n").matches_near(&blank, 0, true, 5).is_empty());
}

#[test]
fn saving_in_place_keeps_the_file_and_leaves_no_copy() {
	let dir = std::env::temp_dir().join("jot_save_in_place");
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).unwrap();
	let (path, twin, copy) = (dir.join("a.txt"), dir.join("twin.txt"), dir.join("swap").join("a.jot-swap"));
	let read = |p: &std::path::Path| std::fs::read_to_string(p).unwrap();
	let save = |text: &str, copy: &std::path::Path| Buffer::from_text(text).save_in_place(&path, copy, "HEAD\n");
	save("one\n", &copy).unwrap();                       // a new file
	std::fs::hard_link(&path, &twin).unwrap();           // a second name shows whether it is still the same file
	for text in ["longer than before, é\r\n", "short", "", "again\n"] {
		save(text, &copy).unwrap();
		assert_eq!((read(&path).as_str(), read(&twin).as_str()), (text, text));
		assert_eq!(std::fs::read_dir(dir.join("swap")).unwrap().count(), 0);
	}
	Buffer::from_text("kept").write_copy(&copy, "HEAD\n").unwrap();
	assert_eq!(read(&copy), "HEAD\nkept");
	// no place for the safety copy: it is still saved
	save("without a copy", &path.join("swap")).unwrap();
	assert_eq!(read(&path), "without a copy");
}
