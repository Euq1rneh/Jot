use super::*;
use crate::lsp::RawEdit;

fn ed(text: &str) -> Editor {
	let mut e = Editor::new();
	e.load(Buffer::from_text(text));
	e
}

fn press(e: &mut Editor, key: &str, m: Modifiers) {
	e.handle_event(&Event::Key(key.to_owned(), m), &mut None);
}

fn text(e: &mut Editor, t: &str) {
	e.handle_event(&Event::Text(t.to_owned()), &mut None);
}

fn doc(e: &Editor) -> String {
	e.buf.slice_string(0, e.buf.len_chars())
}

const NONE: Modifiers = Modifiers { control: false, alt: false, shift: false, platform: false, function: false };
const SHIFT: Modifiers = Modifiers { shift: true, ..NONE };
// Ctrl, or Cmd on a Mac
pub const CMD: Modifiers = Modifiers { control: cfg!(not(target_os = "macos")), platform: cfg!(target_os = "macos"), ..NONE };

// A window without a screen: `draw` gives what one frame paints. Its clock only moves when a test moves it.
struct Screen<'a> {
	cx: &'a mut gpui::VisualTestContext,
	now: Instant,
}

impl<'a> Screen<'a> {
	fn new(cx: &'a mut gpui::TestAppContext) -> Self {
		Self { cx: cx.add_empty_window(), now: Instant::now() }
	}

	fn draw(&mut self, e: &mut Editor, st: &EditorStyle, width: f32, re: Option<&Regex>, focus: bool) -> Vec<Paint> {
		let area = Bounds::new(point(px(0.0), px(0.0)), size(px(width), px(600.0)));
		self.cx.update(|window, _| e.show(area, st, re, focus, self.now, &Wake::default(), window))
	}

	fn click(&mut self, e: &mut Editor, x: f32, y: f32) {
		self.cx.update(|window, _| e.mouse_down(point(px(x), px(y)), 1, NONE, window));
		e.mouse_up();
	}
}

// how many rectangles of a color a frame paints
fn quads(paint: &[Paint], color: Rgba) -> usize {
	paint.iter().filter(|p| matches!(p, Paint::Quad(q) if q.background == color.into())).count()
}

const BLACK: Rgba = Rgba { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };
const WHITE: Rgba = Rgba { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

#[test]
fn typing_enter_backspace() {
	let mut e = ed("");
	text(&mut e, "a");
	text(&mut e, "b");
	press(&mut e, "enter", NONE);
	text(&mut e, "c");
	assert_eq!(doc(&e), "ab\nc");
	press(&mut e, "backspace", NONE);
	press(&mut e, "backspace", NONE);
	assert_eq!(doc(&e), "ab");
	assert_eq!(e.line_col_1based(), (1, 3));
}

#[test]
fn up_down_remember_the_column() {
	let mut e = ed("abcdef\nab\nabcdef");
	e.move_to(5, false);
	press(&mut e, "down", NONE);
	assert_eq!(e.line_col_1based(), (2, 3));
	press(&mut e, "down", NONE);
	assert_eq!(e.line_col_1based(), (3, 6));
	press(&mut e, "up", NONE);
	press(&mut e, "left", NONE);
	press(&mut e, "down", NONE);
	assert_eq!(e.line_col_1based(), (3, 2));       // a horizontal move forgets the wanted column
}

#[test]
fn selection_replace_and_collapse() {
	let mut e = ed("hello world");
	press(&mut e, "right", SHIFT);
	press(&mut e, "right", SHIFT);
	assert_eq!(e.selected_text().as_deref(), Some("he"));
	press(&mut e, "right", NONE);    // collapses to the right end
	assert_eq!(e.caret, 2);
	assert!(e.selection().is_none());
	press(&mut e, "a", CMD);
	text(&mut e, "x");
	assert_eq!(doc(&e), "x");
}

#[test]
fn cut_copy_paste_undo() {
	let mut e = ed("one two");
	e.anchor = 0;
	e.caret = 3;
	let mut copied = None;
	e.handle_event(&Event::Cut, &mut copied);
	assert_eq!(copied.as_deref(), Some("one"));
	assert_eq!(doc(&e), " two");
	e.move_to(4, false);
	e.handle_event(&Event::Paste("1\r\n2".to_owned()), &mut None);
	assert_eq!(doc(&e), " two1\n2");              // line endings follow the file
	press(&mut e, "z", CMD);
	assert_eq!(doc(&e), " two");
	press(&mut e, "z", CMD);
	assert_eq!(doc(&e), "one two");
	press(&mut e, "y", CMD);
	assert_eq!(doc(&e), " two");
}

#[test]
fn crlf_file_keeps_crlf() {
	let mut e = ed("a\r\nb");
	press(&mut e, "right", NONE);
	press(&mut e, "right", NONE);     // over the whole CRLF
	assert_eq!(e.line_col_1based(), (2, 1));
	press(&mut e, "backspace", NONE);      // removes the whole CRLF
	assert_eq!(doc(&e), "ab");
	press(&mut e, "enter", NONE);
	assert_eq!(doc(&e), "a\r\nb");
}

#[test]
fn word_delete_and_home_end() {
	let mut e = ed("foo bar");
	press(&mut e, "end", NONE);
	press(&mut e, "backspace", CMD);
	assert_eq!(doc(&e), "foo ");
	press(&mut e, "home", NONE);
	press(&mut e, "delete", CMD);
	assert_eq!(doc(&e), "");
}

#[test]
fn ctrl_backspace_and_delete_stay_on_their_line() {
	let mut e = ed("abc  \ndef ghi");
	e.jump_to(6);                                              // start of line 2
	press(&mut e, "backspace", CMD);
	assert_eq!(doc(&e), "abc  def ghi");                       // only the line break went
	assert_eq!(e.caret, 5);
	let mut e = ed("abc\n   x");
	e.jump_to(7);                                              // after the blanks, before x
	press(&mut e, "backspace", CMD);
	assert_eq!(doc(&e), "abc\nx");                             // the blanks, not the line above
	let mut e = ed("a\r\nb");
	e.jump_to(3);
	press(&mut e, "backspace", CMD);
	assert_eq!(doc(&e), "ab");                                 // a CRLF is one break
	let mut e = ed("foo bar");
	e.jump_to(7);
	press(&mut e, "backspace", CMD);
	assert_eq!(doc(&e), "foo ");                               // inside a line: as before
	let mut e = ed("abc  \ndef");
	e.jump_to(3);
	press(&mut e, "delete", CMD);
	assert_eq!(doc(&e), "abc\ndef");                           // the blanks up to the end of the line
	press(&mut e, "delete", CMD);
	assert_eq!(doc(&e), "abcdef");                             // at the end: only the line break
}

// x of every column of a line, in letters (every char is as wide as the next in a test window)
fn columns(s: &mut Screen, e: &mut Editor, line: usize) -> Vec<f32> {
	let v = e.view.clone().unwrap();
	let ts = s.cx.update(|window, _| window.text_system().clone());
	let row = e.layout_vrow(&ts, line, 0, &e.line_breaks(line), &v);
	(0..=row.last_col).map(|c| ((row.x_of(c, &v) - v.text_x) / v.char_w * 100.0).round() / 100.0).collect()
}

#[gpui::test]
fn tabs_go_to_the_next_tab_stop(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let mut e = ed("\tab\tc\nabcd\te\n\t\té\tx");
	for wrap in [false, true] {
		frame(&mut s, &mut e, &style(wrap), 800.0, true);
		assert_eq!(columns(&mut s, &mut e, 0), [0.0, 4.0, 5.0, 6.0, 8.0, 9.0]);
		assert_eq!(columns(&mut s, &mut e, 1), [0.0, 1.0, 2.0, 3.0, 4.0, 8.0, 9.0]);      // on a tab stop: a whole tab
		assert_eq!(columns(&mut s, &mut e, 2), [0.0, 4.0, 8.0, 9.0, 12.0, 13.0]);
	}
	// a click inside a tab goes to its nearer side
	let v = e.view.clone().unwrap();
	for (x, col) in [(1.0, 0), (3.0, 1), (6.4, 3), (7.6, 4)] {
		s.click(&mut e, v.text_x + x * v.char_w, 10.0);
		assert_eq!(e.caret, col, "{x}");
	}
	// Down stays in the same place on the screen: from behind the "c" (9) to behind the "e" (9), then to behind the "é"
	e.move_to(5, false);
	press(&mut e, "down", NONE);
	assert_eq!(e.line_col_1based(), (2, 7));
	press(&mut e, "down", NONE);
	assert_eq!(e.line_col_1based(), (3, 4));
}

// Where the visible part of a long line goes comes from the widths, tabs included, and stays right through edits.
#[gpui::test]
fn a_long_line_is_where_its_widths_say(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let long = "ab\t".repeat(100_000);        // 4 letters wide for every 3 chars
	let mut e = ed(&format!("x\n{long}\n{long}"));
	let st = style(false);
	frame(&mut s, &mut e, &st, 800.0, true);
	let letters = |e: &Editor, line: usize, col: usize| e.x_in_line(line, col) / e.view.as_ref().unwrap().char_w;
	let near = |x: f32, want: f32| (x - want).abs() <= want * 0.0001;       // widths are rounded to 1/1024 pixel
	for col in [0, 3, 1023, 1024, 3000, 299_999, 300_000] {
		assert!(near(letters(&e, 1, col), (col / 3 * 4 + col % 3) as f32), "{col}");
		assert_eq!(e.col_in_line(1, e.x_in_line(1, col) + 0.5), col);
	}
	// far to the right the caret is in the window, and the text under it is what the buffer has there
	e.move_to(2 + 150_000, false);
	let out = s.draw(&mut e, &st, 800.0, None, true);
	assert!(e.scroll.x > 0.0 && f32::from(e.caret_bounds.origin.x) > 0.0 && f32::from(e.caret_bounds.right()) < 800.0);
	assert!(out.iter().filter(|p| matches!(p, Paint::Text(_, l, _) if l.text.len() > 400)).count() == 2);
	press(&mut e, "down", NONE);
	assert_eq!(e.buf.line_col(e.caret), (2, 150_000));
	// an edit moves what is behind it, a new line moves the line itself
	e.move_to(2 + 2000 * 3, false);
	text(&mut e, "abcd");
	assert!(near(letters(&e, 1, 9004), 12004.0));
	assert!(near(letters(&e, 1, 3000), 4000.0));
	e.move_to(0, false);
	press(&mut e, "enter", NONE);
	assert!(near(letters(&e, 2, 9004), 12004.0));
	press(&mut e, "z", CMD);
	press(&mut e, "z", CMD);
	assert!(near(letters(&e, 1, 9004), 12005.0));
	// more chars than are measured: from there on it is an estimate, which must not run backwards
	let mut e = ed(&"ab\t".repeat(1_500_000));
	frame(&mut s, &mut e, &st, 800.0, true);
	e.move_to(e.buf.len_chars(), false);
	frame(&mut s, &mut e, &st, 800.0, true);
	assert!(e.widths.marks.borrow()[&0].len() <= MAX_MARKS + 64);
	assert!((letters(&e, 0, 4_400_000) / (4_400_000.0 / 3.0 * 4.0) - 1.0).abs() < 0.001);
	assert!((e.col_in_line(0, e.x_in_line(0, 4_400_000)) as f32 / 4_400_000.0 - 1.0).abs() < 0.001);
}

fn big_frame(s: &mut Screen, e: &mut Editor, re: Option<&Regex>) -> std::time::Duration {
	let t = Instant::now();
	s.draw(e, &style(false), 1000.0, re, false);
	t.elapsed()
}

// Manual: JOT_BIG=/path/to/huge.txt cargo test --release big_file -- --ignored --nocapture
#[gpui::test]
#[ignore]
fn big_file(cx: &mut gpui::TestAppContext) {
	let path = std::env::var("JOT_BIG").expect("set JOT_BIG to a big text file");
	let t = Instant::now();
	let b = Buffer::open(std::path::Path::new(&path)).unwrap();
	println!("open: {:?}, read_only = {}", t.elapsed(), b.read_only());
	let mut e = Editor::new();
	e.load(b);

	let mut s = Screen::new(cx);
	println!("first frame while scanning: {:?}, lines so far {}", big_frame(&mut s, &mut e, None), e.buf.len_lines());
	let t = Instant::now();
	while e.buf.scanning() {
		std::thread::sleep(std::time::Duration::from_millis(20));
	}
	let n = e.buf.len_lines();
	println!("index done after {:?}: {n} lines, {} bytes", t.elapsed(), e.buf.len_bytes());

	let target = n / 2;
	let t = Instant::now();
	e.jump_to(e.buf.line_to_char(target));
	let re = Regex::new("some").unwrap();
	for _ in 0..40 {
		big_frame(&mut s, &mut e, Some(&re));
	}
	println!("jump to line {target} + 40 frames: {:?}, one more frame: {:?}", t.elapsed(), big_frame(&mut s, &mut e, Some(&re)));
	println!("caret is on line {}", e.buf.line_col(e.caret).0);

	// a click near the top of the window must land close to the line we scrolled to
	s.click(&mut e, 300.0, 20.0);
	let hit = e.buf.line_col(e.caret).0;
	println!("click at the top of the window landed on line {hit} (target {target})");
	assert!(hit.abs_diff(target) < 60, "click landed far from the scroll target");

	let pat = Regex::new(&format!("^{} ", n - 5)).unwrap();
	let t = Instant::now();
	let found = e.buf.find(&pat, 0, true);
	println!("search for a line near the end: {:?} -> {:?}", t.elapsed(), found.map(|(s, _, w)| (e.buf.line_col(s), w)));
	let t = Instant::now();
	let back = e.buf.find(&Regex::new("^3 ").unwrap(), e.buf.len_chars(), false);
	println!("backward search for line 3 from the end: {:?} -> {:?}", t.elapsed(), back.map(|(s, _, w)| (e.buf.line_col(s), w)));
	press(&mut e, "end", CMD);
	press(&mut e, "pageup", NONE);
	println!("Ctrl+End, PageUp -> line {} of {n}", e.buf.line_col(e.caret).0 + 1);

	big_edits(&mut s, &mut e, std::path::Path::new(&path), &re);
	big_search(&mut s, &mut e);
	big_paste(&mut s, &mut e, &re);
}

// type in the middle, delete millions of lines, undo, save in place
fn big_edits(s: &mut Screen, e: &mut Editor, path: &std::path::Path, re: &Regex) {
	let n = e.buf.len_lines();
	let target = n / 2;
	let at = e.buf.line_to_char(target);
	e.jump_to(at);
	let t = Instant::now();
	text(e, "HELLO");
	press(e, "enter", NONE);
	println!("typed 5 chars + Enter: {:?}, lines now {}", t.elapsed(), e.buf.len_lines());
	assert_eq!(e.buf.len_lines(), n + 1);
	assert!(e.buf.line_text(target).starts_with("HELLO"));
	for _ in 0..3 {
		big_frame(s, e, Some(re));
	}
	let t = Instant::now();
	e.anchor = e.buf.line_to_char(1000);
	e.caret = e.buf.line_to_char(n - 1000);
	press(e, "delete", NONE);
	println!("deleted {} lines: {:?}, lines now {}", n - 2000, t.elapsed(), e.buf.len_lines());
	assert_eq!(e.buf.len_lines(), n + 1 - (n - 2000));
	big_frame(s, e, Some(re));
	press(e, "z", CMD);
	assert_eq!(e.buf.len_lines(), n + 1);
	press(e, "z", CMD);
	press(e, "z", CMD);
	assert_eq!(e.buf.len_lines(), n);
	println!("undo x3 -> back to {} lines, line {} = {:?}", e.buf.len_lines(), target, e.buf.line_text(target));
	e.jump_to(0);
	text(e, "SAVED");
	let t = Instant::now();
	e.buf.save(path).unwrap();
	println!("saved in place: {:?}", t.elapsed());
	while e.buf.scanning() {
		std::thread::sleep(std::time::Duration::from_millis(20));
	}
	println!("re-indexed: {} lines, line 0 = {:?}", e.buf.len_lines(), e.buf.line_text(0));
	assert!(e.buf.line_text(0).starts_with("SAVED"));
}

// on another thread: the window keeps drawing, and Esc stops it quickly
fn big_search(s: &mut Screen, e: &mut Editor) {
	use std::sync::atomic::{AtomicBool, Ordering};
	let snap = e.buf.snapshot();
	let never = Regex::new("^this appears nowhere$").unwrap();
	let t = Instant::now();
	let job = std::thread::spawn(move || {
		let stop = AtomicBool::new(false);
		snap.find_until(&never, 0, true, &stop)
	});
	let mut worst = std::time::Duration::ZERO;
	while !job.is_finished() {
		worst = worst.max(big_frame(s, e, None));
		std::thread::sleep(std::time::Duration::from_millis(16));
	}
	println!("full search on a thread: {:?} -> {:?}; slowest frame meanwhile {:?}", t.elapsed(), job.join().unwrap(), worst);
	let snap = e.buf.snapshot();
	let stop = std::sync::Arc::new(AtomicBool::new(false));
	let s2 = stop.clone();
	let never = Regex::new("^this appears nowhere$").unwrap();
	let job = std::thread::spawn(move || snap.find_until(&never, 0, true, &s2));
	std::thread::sleep(std::time::Duration::from_millis(200));
	let t = Instant::now();
	stop.store(true, Ordering::Relaxed);
	job.join().unwrap();
	println!("stopped 200 ms into a search after {:?}", t.elapsed());
}

// many lines at once: lookups inside of them must stay fast (they have their own line index)
fn big_paste(s: &mut Screen, e: &mut Editor, re: &Regex) {
	let n = e.buf.len_lines();
	let big = "pasted line zzz é\n".repeat(3_000_000);
	e.jump_to(0);
	let t = Instant::now();
	e.replace_range(0, 0, &big, EditKind::Other);
	println!("pasted {} MB, 3M lines: {:?}", big.len() >> 20, t.elapsed());
	e.jump_to(e.buf.line_to_char(1_500_000));
	for _ in 0..40 {
		big_frame(s, e, Some(re));
	}
	let t = Instant::now();
	let f = big_frame(s, e, Some(re));
	println!("frame inside the paste: {:?} (lookup {:?}), caret line {}", f, t.elapsed(), e.buf.line_col(e.caret).0);
	assert_eq!(e.buf.line_col(e.caret).0, 1_500_000);
	assert!(e.buf.line_text(1_500_000).starts_with("pasted"));
	assert_eq!(e.buf.len_lines(), n + 3_000_000);
}

// A buffer that was parked comes back scrolled to where it was, whatever was drawn in between.
#[gpui::test]
fn a_parked_buffer_keeps_its_scroll_position(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let st = style(false);
	let mut e = ed(&"line\n".repeat(5000));
	frame(&mut s, &mut e, &st, 800.0, false);
	e.jump_to(3000 * 5);
	frame(&mut s, &mut e, &st, 800.0, false);
	let was = e.scroll.y;
	assert!(was > 1000.0, "the window did not scroll");
	let mut tiny = ed("x");
	for _ in 0..3 { frame(&mut s, &mut tiny, &st, 800.0, false); }
	assert_eq!(tiny.scroll.y, 0.0);
	for _ in 0..3 {
		frame(&mut s, &mut e, &st, 800.0, false);
		assert_eq!(e.scroll.y, was);
	}
	e.scroll_by(0.0, 100.0);                             // the wheel: moves, and stays although the caret is out of sight
	e.scroll_by(0.0, 4000.0);
	frame(&mut s, &mut e, &st, 800.0, false);
	assert_eq!(e.scroll.y, was - 4100.0);
	e.scroll_by(0.0, 1e9);
	assert_eq!(e.scroll.y, 0.0);
}

// The held button selects and scrolls, and the scroll bar is dragged.
#[gpui::test]
fn the_mouse_selects_drags_and_scrolls(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let st = style(false);
	let mut e = ed(&"one two three\n".repeat(500));
	let at = |x: f32, y: f32| point(px(x), px(y));
	frame(&mut s, &mut e, &st, 800.0, true);
	let v = e.view.clone().unwrap();
	let (col, row) = (|c: f32| v.text_x + (c + 0.1) * v.char_w, |r: f32| v.pad + (r + 0.5) * v.row_h);
	s.cx.update(|w, _| {
		e.mouse_down(at(col(5.0), row(1.0)), 2, NONE, w);
		assert_eq!(e.selected_text().as_deref(), Some("two"));
		e.mouse_down(at(col(5.0), row(1.0)), 3, NONE, w);
		assert_eq!(e.selected_text().as_deref(), Some("one two three\n"));
		e.mouse_down(at(col(4.0), row(0.0)), 1, NONE, w);
		assert!(!e.mouse_move(at(col(4.0) + 2.0, row(0.0)), true, w), "a small move is still a click");
		assert!(e.mouse_move(at(col(3.0), row(1.0)), true, w));
		assert_eq!(e.selected_text().as_deref(), Some("two three\none"));
		e.mouse_move(at(col(3.0), 900.0), true, w);         // below the window: every frame scrolls on
	});
	let caret = e.caret;
	for _ in 0..5 { frame(&mut s, &mut e, &st, 800.0, true); }
	assert!(e.scroll.y > 0.0 && e.caret > caret);
	e.mouse_up();
	let (scroll, caret) = (e.scroll.y, e.caret);
	for _ in 0..5 { frame(&mut s, &mut e, &st, 800.0, true); }
	assert_eq!((e.scroll.y, e.caret), (scroll, caret));
	s.cx.update(|w, _| {
		e.mouse_down(at(796.0, 300.0), 1, NONE, w);           // beside the thumb: it jumps there
		e.mouse_move(at(796.0, 5000.0), true, w);
	});
	assert_eq!((e.scroll.y, e.caret), (e.scroll_max(&v).y, caret));
	e.mouse_up();
}

// Runs real frames without a window: layout, painting, mouse and scrolling must not panic.
#[gpui::test]
fn headless_frames(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let mut e = ed(&"line of text\twith a tab\n".repeat(5000));
	let st = style(false);
	let re = regex::Regex::new("text").unwrap();
	let mut run = |e: &mut Editor, focus: bool| { s.draw(e, &st, 800.0, Some(&re), focus); };
	run(&mut e, true);
	run(&mut e, false);
	assert!(e.page_rows > 10 && e.page_rows < 60, "page_rows = {}", e.page_rows);

	text(&mut e, "x");
	run(&mut e, false);
	assert_eq!(e.buf.slice_string(0, 1), "x");

	press(&mut e, "pagedown", NONE);
	run(&mut e, false);
	s.click(&mut e, 100.0, 100.0);
	s.draw(&mut e, &st, 800.0, Some(&re), false);
	assert!(e.selection().is_none());
	let (line, _) = e.buf.line_col(e.caret);
	assert!(line < 20, "the click should land near the top, was line {line}");
}

// ---- wrapping

fn style(wrap: bool) -> EditorStyle {
	EditorStyle {
		ligatures: true,
		family: "Hack".into(), background: BLACK, font: WHITE, caret: WHITE, selection: rgb(128, 128, 128),
		search: rgb(255, 255, 0), block_caret: true, line_numbers: true, font_px: 16.0, wrap, pairs: Vec::new(), one_line: false,
		scrolloff: 0, search_count: None, search_forward: true, found: None,
	}
}

fn frame(s: &mut Screen, e: &mut Editor, st: &EditorStyle, width: f32, focus: bool) {
	s.draw(e, st, width, None, focus);
}

fn breaks(t: &str, cols: usize) -> Vec<usize> {
	let mut v = vec![];
	wrap_rows(t, cols, &Widths::default(), |c| v.push(c));
	v
}

#[test]
fn wrap_breaks_after_blanks_or_inside_a_long_word() {
	assert_eq!(breaks("", 10), vec![0]);
	assert_eq!(breaks("0123456789", 10), vec![0]);               // fits exactly
	assert_eq!(breaks("0123456789a", 10), vec![0, 10]);          // one word too wide: split inside it
	assert_eq!(breaks("abcdefghij", 4), vec![0, 4, 8]);
	assert_eq!(breaks("aaa bbb ccc", 6), vec![0, 4, 8]);         // "aaa " "bbb " "ccc"
	assert_eq!(breaks("aaa bbb ccc", 8), vec![0, 8]);
	assert_eq!(breaks("a\tb\tc", 5), vec![0, 2]);                // tab stops count from the start of the row: "b" and "c" fit together
	assert_eq!(breaks("\t\t", 3), vec![0, 1]);                    // a tab wider than the row still gets a row
}

// "=>" is one glyph for two chars, "é" (e and an accent) as well: the caret goes into the first, not into the second
#[test]
fn positions_inside_a_ligature() {
	let text = "a => e\u{301}b";
	let glyphs = [(0, 0.0), (1, 10.0), (2, 20.0), (4, 40.0), (5, 50.0), (8, 60.0)];
	let glyphs = glyphs.map(|(index, x)| gpui::ShapedGlyph { id: gpui::GlyphId(1), position: point(px(x), px(0.0)), index, is_emoji: false });
	let line = LineLayout { width: px(70.0), len: text.len(), runs: vec![gpui::ShapedRun { font_id: FontId(0), glyphs: glyphs.into_iter().collect() }], ..Default::default() };
	assert_eq!([0, 2, 3, 4, 5, 6, 8, 9].map(|b| x_of_byte(&line, text, b)), [0.0, 20.0, 30.0, 40.0, 50.0, 60.0, 60.0, 70.0]);
	assert_eq!([0.0, 14.0, 24.0, 26.0, 34.0, 36.0, 54.0, 56.0, 99.0].map(|x| byte_at_x(&line, text, x)), [0, 1, 2, 3, 3, 4, 5, 8, 9]);
}

// a proportional font: rows are filled by width, not by the number of chars
#[test]
fn wrap_follows_the_width_of_each_char() {
	let w = Widths { col: 10, ..Widths::default() };
	{
		let mut chars = w.chars.borrow_mut();
		w.of(&mut chars, '界');                          // makes room in the table
		for (c, width) in [('i', 2), ('M', 10), (' ', 3), ('界', 20)] {
			chars[c as usize] = width;
		}
	}
	let breaks = |t: &str, cols: usize| { let mut v = vec![]; wrap_rows(t, cols, &w, |c| v.push(c)); v };
	assert_eq!(breaks(&"i".repeat(20), 4), vec![0]);               // 20 narrow letters fill 4 columns exactly
	assert_eq!(breaks(&"i".repeat(21), 4), vec![0, 20]);
	assert_eq!(breaks("MMMMM", 4), vec![0, 4]);
	assert_eq!(breaks("iiii iiii MMM", 4), vec![0, 10]);          // the wide word does not fit behind the narrow ones
	assert_eq!(breaks("界界界", 4), vec![0, 2]);
	assert_eq!(breaks("界", 1), vec![0]);                          // wider than the row: still gets a row
	assert_eq!(breaks("i\ti\tiiiiiiii", 4), vec![0]);            // the tabs end at 12 and 24, which leaves 16 for the word
	assert_eq!(breaks("i\ti\tiiiiiiiii", 4), vec![0, 4]);
}

// the row counts, kept in step by splicing, must equal counting everything again
#[test]
fn wrap_rows_follow_edits() {
	let fresh = |e: &Editor| -> Vec<u32> { (0..e.buf.len_lines()).map(|l| Editor::count_rows(&e.buf, l, e.wrap.cols, &e.widths)).collect() };
	let mut e = ed(&"some words that go on for a while and wrap around\n".repeat(30));
	e.wrap_on = true;
	e.wrap_cols = 20;
	e.rebuild_rows(20);
	assert!(e.wrap.rows[0] > 1);
	let mut seed = 1u64;
	let mut next = |n: usize| { seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); ((seed >> 33) as usize) % n };
	for step in 0..300 {
		let len = e.buf.len_chars();
		let a = next(len + 1);
		let b = (a + next(40)).min(len);
		let t = ["x", "\n", "a b c d e f g h i j k l m n o p q r s t u v w", "", "\t\t\t"][next(5)];
		e.replace_range(a, b, t, EditKind::Other);
		assert!(e.wrap.valid, "step {step}");
		assert_eq!(e.wrap.rows, fresh(&e), "step {step}");
		assert_eq!(e.wrap.prefix.len(), e.wrap.rows.len() + 1);
		assert_eq!(e.wrap.prefix.last().copied(), Some(e.wrap.rows.iter().map(|&r| r as usize).sum()));
		if step % 50 == 25 {
			press(&mut e, "z", CMD);                  // undo is not tracked line by line: counted again
			assert!(!e.wrap.valid);
			e.rebuild_rows(20);
			assert_eq!(e.wrap.rows, fresh(&e));
		}
	}
}

#[gpui::test]
fn wrap_on_screen(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let line = "word ".repeat(200);       // 1000 chars: many rows
	let mut e = ed(&format!("{line}\nsecond line\n{line}"));
	let st = style(true);
	frame(&mut s, &mut e, &st, 800.0, true);
	frame(&mut s, &mut e, &st, 800.0, false);
	assert!(e.wrap_on && e.wrap_cols > 20 && e.wrap_cols < 200, "cols = {}", e.wrap_cols);
	let rows0 = e.wrap.rows[0] as usize;
	assert!(rows0 >= 5 && e.wrap.rows[1] == 1, "rows = {:?}", e.wrap.rows);
	assert_eq!(e.total_rows(), rows0 * 2 + 1);
	assert_eq!(e.row_to_line(rows0), (1, 0));
	assert_eq!(e.row_to_line(rows0 + 1), (2, 0));
	assert_eq!(e.line_to_row(2), rows0 + 1);

	// a click on the third drawn row lands on line 0, a few rows of columns in
	s.click(&mut e, 300.0, 50.0);
	let (l, c) = e.buf.line_col(e.caret);
	assert_eq!(l, 0);
	assert!(c >= e.wrap_cols && c < 3 * e.wrap_cols, "col {c}, cols {}", e.wrap_cols);

	// Down moves one drawn row, not one line
	press(&mut e, "down", NONE);
	let (l2, c2) = e.buf.line_col(e.caret);
	assert_eq!(l2, 0);
	assert!(c2 > c && c2 - c <= e.wrap_cols + 1, "{c} -> {c2}");
	press(&mut e, "up", NONE);
	press(&mut e, "up", NONE);
	press(&mut e, "up", NONE);
	assert_eq!(e.buf.line_col(e.caret).0, 0);        // already on the first row: stays in line 0 at the top
	for _ in 0..rows0 {
		press(&mut e, "down", NONE);
	}
	assert_eq!(e.buf.line_col(e.caret).0, 1);        // from the first row: through the rest of line 0, onto line 1
	press(&mut e, "down", NONE);
	assert_eq!(e.buf.line_col(e.caret).0, 2);

	// typing, a selection over several rows, a narrower window and wrapping switched off: no panics, rows stay right
	text(&mut e, "x");
	frame(&mut s, &mut e, &st, 800.0, false);
	e.anchor = 10;
	e.caret = e.buf.line_to_char(2) + 50;
	frame(&mut s, &mut e, &st, 800.0, false);
	let wide = e.wrap_cols;
	frame(&mut s, &mut e, &st, 400.0, false);
	assert!(e.wrap_cols < wide);
	assert!(e.total_rows() > rows0 * 2 + 1);
	// another size measures the letters again, even if a row happens to have as many columns as before
	let zoomed = EditorStyle { font_px: 8.0, ..style(true) };
	let before = e.widths.col;
	frame(&mut s, &mut e, &zoomed, 400.0, false);
	assert_eq!(e.widths.col * 2, before);
	frame(&mut s, &mut e, &style(false), 800.0, false);
	assert!(!e.wrap_on);
	assert_eq!(e.total_rows(), e.buf.len_lines());
	frame(&mut s, &mut e, &st, 800.0, false);
	assert!(e.wrap_on);
}

#[gpui::test]
fn large_files_never_wrap(cx: &mut gpui::TestAppContext) {
	let p = std::env::temp_dir().join("jot_wrap_large.txt");
	std::fs::write(&p, "some words here and there\n".repeat(200)).unwrap();
	let mut s = Screen::new(cx);
	let mut e = Editor::new();
	e.load(Buffer::open_mapped(&p).unwrap());
	frame(&mut s, &mut e, &style(true), 300.0, true);
	frame(&mut s, &mut e, &style(true), 300.0, false);
	assert!(!e.wrap_on, "a large file must not wrap");
	assert_eq!(e.total_rows(), e.buf.len_lines());
	e.load(Buffer::from_text(&"some words here and there\n".repeat(200)));
	frame(&mut s, &mut e, &style(true), 300.0, false);
	assert!(e.wrap_on && e.total_rows() > 200);
}

// Manual: JOT_MID=/path/to/a/50MB/file cargo test --release wrap_mid_file -- --ignored --nocapture
#[gpui::test]
#[ignore]
fn wrap_mid_file(cx: &mut gpui::TestAppContext) {
	use std::time::Instant;
	let path = std::env::var("JOT_MID").expect("set JOT_MID to a text file under 64 MB");
	let mut e = Editor::new();
	e.load(Buffer::open(std::path::Path::new(&path)).unwrap());
	assert!(!e.buf.large());
	let mut s = Screen::new(cx);
	let st = style(true);
	let t = Instant::now();
	frame(&mut s, &mut e, &st, 800.0, true);
	println!("first frame with wrap (counts the rows of {} lines): {:?}, {} rows", e.buf.len_lines(), t.elapsed(), e.total_rows());
	let t = Instant::now();
	frame(&mut s, &mut e, &st, 800.0, false);
	println!("next frame: {:?}", t.elapsed());
	e.jump_to(e.buf.line_to_char(e.buf.len_lines() / 2));
	for _ in 0..20 {
		frame(&mut s, &mut e, &st, 800.0, false);
	}
	let t = Instant::now();
	text(&mut e, &"hello ".repeat(60));
	frame(&mut s, &mut e, &st, 800.0, false);
	println!("type 360 chars (a line that now wraps more): {:?}", t.elapsed());
	let t = Instant::now();
	text(&mut e, "x");
	frame(&mut s, &mut e, &st, 800.0, false);
	println!("type one char: {:?}", t.elapsed());
	let t = Instant::now();
	press(&mut e, "z", CMD);
	frame(&mut s, &mut e, &st, 800.0, false);
	println!("undo (counts everything again): {:?}", t.elapsed());
	let t = Instant::now();
	frame(&mut s, &mut e, &st, 700.0, false);
	println!("window width changed: {:?}", t.elapsed());
	for _ in 0..30 { press(&mut e, "down", NONE); }
	press(&mut e, "pagedown", NONE);
	println!("caret line after 30 Down + PageDown: {}", e.buf.line_col(e.caret).0);
}

// how many search highlight rectangles one frame paints
fn highlight_rects(s: &mut Screen, e: &mut Editor, st: &EditorStyle, re: &Regex) -> usize {
	loop {
		let paint = s.draw(e, st, 800.0, Some(re), false);
		if e.near.job.is_none() { return quads(&paint, st.search.opacity(0.45)); }      // else they are still being looked up
		std::thread::sleep(Duration::from_millis(1));
	}
}

#[gpui::test]
fn match_across_a_wrap_break_is_painted_on_both_rows(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let mut e = ed(&"word ".repeat(200));
	let re = Regex::new("(word ){30}").unwrap();          // 150 columns: wider than a row, so every match crosses a break
	frame(&mut s, &mut e, &style(false), 800.0, true);
	frame(&mut s, &mut e, &style(false), 800.0, false);
	assert_eq!(highlight_rects(&mut s, &mut e, &style(false), &re), 6);       // not wrapped: one rectangle per match
	let st = style(true);
	frame(&mut s, &mut e, &st, 800.0, false);
	frame(&mut s, &mut e, &st, 800.0, false);
	assert!(e.wrap_cols < 150);
	let n = highlight_rects(&mut s, &mut e, &st, &re);
	assert!(n >= 12, "{n} rectangles for 6 matches that each take at least 2 rows");
	// a match inside one row is still one rectangle each
	assert_eq!(highlight_rects(&mut s, &mut e, &st, &Regex::new("word").unwrap()), 200);
}

#[gpui::test]
fn home_and_end_follow_the_drawn_row(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let st = style(true);
	let mut e = ed(&"word ".repeat(200));
	frame(&mut s, &mut e, &st, 800.0, true);
	frame(&mut s, &mut e, &st, 800.0, false);
	let breaks = e.line_breaks(0);
	assert!(breaks.len() >= 3);
	let col = |e: &Editor| e.buf.line_col(e.caret).1;
	e.jump_to(breaks[1] + 7);                       // inside the second row
	press(&mut e, "home", NONE);
	assert_eq!(col(&e), breaks[1]);
	press(&mut e, "end", NONE);
	assert_eq!(col(&e), breaks[2] - 1);
	press(&mut e, "end", NONE);        // again: the end of the whole line
	assert_eq!(e.caret, e.buf.line_end(0));
	e.jump_to(breaks[1] + 7);
	press(&mut e, "home", NONE);
	press(&mut e, "home", NONE);       // again: the start of the whole line
	assert_eq!(e.caret, 0);
	e.jump_to(breaks[2] + 1);
	press(&mut e, "end", NONE);
	assert!(col(&e) >= breaks[2]);                  // still in the third row, not thrown to the line's end
	e.jump_to(e.buf.len_chars());
	press(&mut e, "home", NONE);
	assert_eq!(col(&e), *breaks.last().unwrap());   // the last row starts where it starts, not at column 0
	press(&mut e, "home", NONE);
	assert_eq!(col(&e), 0);
	// no wrap: the whole line, as before
	let mut e = ed("abc def\nxyz");
	e.jump_to(5);
	press(&mut e, "home", NONE);
	assert_eq!(e.caret, 0);
	press(&mut e, "end", NONE);
	assert_eq!(e.caret, 7);
}

fn bracketed(text: &str) -> Editor {
	let mut e = ed(text);
	e.match_pairs = vec![('(', ')'), ('[', ']'), ('{', '}')];
	e
}

#[test]
fn brackets_find_their_partner() {
	let mut e = bracketed("if (a > (b + c)) { x[1] }");
	let at = |e: &mut Editor, i: usize| { e.jump_to(i); e.bracket_match() };
	assert_eq!(at(&mut e, 3), Some((3, 15)));       // the outer ( finds the outer )
	assert_eq!(at(&mut e, 8), Some((8, 14)));       // the inner pair
	assert_eq!(at(&mut e, 15), Some((15, 3)));      // from the closer back to the opener
	assert_eq!(at(&mut e, 16), Some((15, 3)));      // just after a bracket counts as on it
	assert_eq!(at(&mut e, 17), Some((17, 24)));     // other pair types inside do not disturb the count
	assert_eq!(at(&mut e, 22), Some((22, 20)));
	assert_eq!(at(&mut e, 0), None);                // not a bracket
	assert_eq!(bracketed("(()").bracket_match(), None);   // caret at 0: the outer ( has no partner
	e.jump_to(3);
	assert!(e.jump_to_partner());
	assert_eq!(e.caret, 15);
	press(&mut e, "m", CMD);                     // Ctrl+M goes back
	assert_eq!(e.caret, 3);
	e.match_pairs.clear();
	assert!(!e.jump_to_partner());
	// a partner further than the scan limit is not found
	let far = format!("({})", "x".repeat(MATCH_LIMIT + 10));
	assert_eq!(bracketed(&far).bracket_match(), None);
	let near = format!("({})", "x".repeat(MATCH_LIMIT - 10));
	assert!(bracketed(&near).bracket_match().is_some());
}

#[gpui::test]
fn matching_brackets_are_painted(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let color = rgb(4, 5, 6);
	let mut e = bracketed("a (b) c");
	e.jump_to(2);
	let mut count = |e: &mut Editor| quads(&s.draw(e, &style(false), 800.0, None, false), color);
	assert_eq!(count(&mut e), 0);                   // off
	e.match_color = Some(color);
	assert_eq!(count(&mut e), 2);                   // the bracket and its partner
	e.jump_to(0);
	assert_eq!(count(&mut e), 0);                   // not on a bracket
}

#[gpui::test]
fn cursorline_paints_the_caret_line_on_all_its_rows(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let color = rgb(1, 2, 3);
	let mut count = |e: &mut Editor, st: &EditorStyle| quads(&s.draw(e, st, 800.0, None, false), color);
	let mut e = ed("a\nb\nc");
	e.jump_to(2);                                   // line 2
	assert_eq!(count(&mut e, &style(false)), 0);    // off: nothing painted
	e.cursorline = Some(color);
	assert_eq!(count(&mut e, &style(false)), 1);
	let mut e = ed(&"word ".repeat(200));
	e.cursorline = Some(color);
	let st = style(true);
	count(&mut e, &st);
	assert!(count(&mut e, &st) >= 2);               // one rectangle per row of the wrapped line
}

// a match at the wrap point is painted wherever the break falls (78 columns, the phrase around the end of row 1)
#[gpui::test]
fn quick_brown_is_highlighted_wherever_it_wraps(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let st = style(true);
	let re = regex::RegexBuilder::new("quick brown").case_insensitive(true).multi_line(true).build().unwrap();
	for n_a in 55..76 {
		let mut e = ed(&format!("{} quick brown fox", "a".repeat(n_a)));
		frame(&mut s, &mut e, &st, 800.0, true);
		frame(&mut s, &mut e, &st, 800.0, false);
		assert!(highlight_rects(&mut s, &mut e, &st, &re) >= 1, "nothing painted with {n_a} a's");
	}
}

// ---- auto-pairing

fn paired(t: &str) -> Editor {
	let mut e = ed(t);
	e.pairs = vec![('(', ')'), ('[', ']'), ('{', '}'), ('"', '"'), ('\'', '\''), ('`', '`')];
	e
}

#[test]
fn autopair_brackets_and_stepping_over() {
	let mut e = paired("");
	text(&mut e, "(");
	assert_eq!((doc(&e).as_str(), e.caret), ("()", 1));
	text(&mut e, "a");
	text(&mut e, ")");                                // the closer is already there: step over
	assert_eq!((doc(&e).as_str(), e.caret), ("(a)", 3));
	text(&mut e, "[");
	text(&mut e, "{");                                // before a closer: pairs
	assert_eq!((doc(&e).as_str(), e.caret), ("(a)[{}]", 5));
	text(&mut e, "}");
	text(&mut e, "]");
	assert_eq!((doc(&e).as_str(), e.caret), ("(a)[{}]", 7));
}

#[test]
fn autopair_undo_and_backspace() {
	let mut e = paired("");
	text(&mut e, "(");
	press(&mut e, "z", CMD);
	assert_eq!(doc(&e), "");                         // the pair is one undo step
	text(&mut e, "(");
	text(&mut e, "a");
	text(&mut e, "b");
	press(&mut e, "backspace", NONE);   // not empty: only "b" goes
	assert_eq!(doc(&e), "(a)");
	press(&mut e, "backspace", NONE);
	assert_eq!(doc(&e), "()");
	press(&mut e, "backspace", NONE);   // empty pair: both go
	assert_eq!((doc(&e).as_str(), e.caret), ("", 0));
}

#[test]
fn autopair_quotes_and_text_after_the_caret() {
	let mut e = paired("don");
	e.move_to(3, false);
	text(&mut e, "'");                                // don't: no pair after a letter
	assert_eq!(doc(&e), "don'");
	let mut e = paired("");
	text(&mut e, "'");
	text(&mut e, "x");
	text(&mut e, "'");
	assert_eq!((doc(&e).as_str(), e.caret), ("'x'", 3));
	let mut e = paired("abc");
	text(&mut e, "(");                                // in front of a word: no pair
	assert_eq!(doc(&e), "(abc");
	let mut e = paired("a b");
	e.move_to(1, false);
	text(&mut e, "(");                                // in front of a blank: pairs
	assert_eq!((doc(&e).as_str(), e.caret), ("a() b", 2));
	let mut e = paired("x)");
	e.move_to(1, false);
	text(&mut e, "(");                                // in front of a closer: pairs
	assert_eq!(doc(&e), "x())");
	let mut e = paired("a\nb");
	e.move_to(1, false);
	text(&mut e, "`");                                // backticks, at the end of a line: after a letter, so no pair
	assert_eq!(doc(&e), "a`\nb");
	e.move_to(0, false);
	text(&mut e, "[");                                // before a letter: no pair
	assert_eq!(doc(&e), "[a`\nb");
}

#[test]
fn autopair_wraps_a_selection() {
	let mut e = paired("foo bar");
	e.anchor = 0;
	e.caret = 3;
	text(&mut e, "[");
	assert_eq!(doc(&e), "[foo] bar");
	assert_eq!(e.selected_text().as_deref(), Some("foo"));    // still selected, so it can be wrapped again
	text(&mut e, "(");
	assert_eq!(doc(&e), "[(foo)] bar");
	press(&mut e, "z", CMD);
	assert_eq!(doc(&e), "[foo] bar");
	e.anchor = 1;
	e.caret = 4;
	text(&mut e, "x");                                // not an opener: replaces, as always
	assert_eq!(doc(&e), "[x] bar");
}

#[test]
fn autopair_off_and_custom_pairs() {
	let mut e = ed("");
	text(&mut e, "(");
	assert_eq!(doc(&e), "(");                         // no pairs: nothing special
	let mut e = paired("");
	e.pairs = vec![('<', '>')];
	text(&mut e, "(");
	text(&mut e, "<");
	assert_eq!((doc(&e).as_str(), e.caret), ("(<>", 2));
}

#[test]
fn autoindent_copies_the_blanks_before_the_caret() {
	let mut e = ed("\t  foo");
	e.caret = e.buf.len_chars();
	e.anchor = e.caret;
	press(&mut e, "enter", NONE);
	assert_eq!(doc(&e), "\t  foo\n");               // off: nothing copied
	let mut e = ed("\t  foo");
	e.autoindent = true;
	e.caret = e.buf.len_chars();
	e.anchor = e.caret;
	press(&mut e, "enter", NONE);
	assert_eq!((doc(&e).as_str(), e.caret), ("\t  foo\n\t  ", 10));
	let mut e = ed("    foo");
	e.autoindent = true;
	e.caret = 2;
	e.anchor = 2;                                   // inside the indent: only what is left of the caret
	press(&mut e, "enter", NONE);
	assert_eq!(doc(&e), "  \n    foo");
	press(&mut e, "z", CMD);
	assert_eq!(doc(&e), "    foo");                // one undo step
}

#[test]
fn tab_and_shift_tab_move_whole_lines() {
	let mut e = ed("a\nb\n\nc");
	e.anchor = 0;
	e.caret = e.buf.len_chars();
	press(&mut e, "tab", NONE);
	assert_eq!(doc(&e), "\ta\n\tb\n\n\tc");         // the blank line stays blank
	assert_eq!((e.anchor, e.caret), (0, e.buf.len_chars()));   // still selected
	press(&mut e, "tab", SHIFT);
	assert_eq!(doc(&e), "a\nb\n\nc");
	press(&mut e, "z", CMD);
	assert_eq!(doc(&e), "\ta\n\tb\n\n\tc");         // one step each
	let mut e = ed("a\nb\n");
	e.anchor = 0;
	e.caret = 2;                                   // ends at the start of "b": b is not touched
	press(&mut e, "tab", NONE);
	assert_eq!(doc(&e), "\ta\nb\n");
	let mut e = ed("      x\ny");
	e.caret = 7;
	e.anchor = 7;
	press(&mut e, "tab", SHIFT);     // no selection: just the caret's line, 4 spaces
	assert_eq!((doc(&e).as_str(), e.caret), ("  x\ny", 3));
	let mut e = ed("ab\ncd");
	e.anchor = 0;
	e.caret = 1;                                   // a selection inside one line is replaced, as before
	press(&mut e, "tab", NONE);
	assert_eq!(doc(&e), "\tb\ncd");
}

// "|" is the caret; every key in `keys` is pressed, and the text comes back with the caret in it
fn indented(o: &str, text: &str, keys: &[&str]) -> String {
	let n: Vec<isize> = o.split(' ').map(|n| n.parse().unwrap()).collect();
	let mut e = ed(&text.replacen('|', "", 1));
	e.indent = Indent { tabstop: n[0] as usize, shiftwidth: n[1] as usize, softtabstop: n[2], expandtab: n[3] == 1 };
	e.autoindent = true;
	e.caret = text.find('|').unwrap();
	e.anchor = e.caret;
	for key in keys {
		press(&mut e, key.trim_start_matches('^'), if key.starts_with('^') { SHIFT } else { NONE });
	}
	let mut s = doc(&e);
	s.insert(e.caret, '|');
	s
}

#[test]
fn the_indent_options_work_as_in_neovim() {
	// tabstop, shiftwidth, softtabstop, expandtab
	for (o, text, keys, want) in [
		("4 0 0 1", "|x", &["tab"][..], "    |x"),
		("4 2 0 1", "|x", &["tab", "tab"], "    |x"),
		("4 2 0 1", " |x", &["tab"], "  |x"),                       // to the next stop
		("4 2 0 1", "ab|", &["tab"], "ab  |"),                      // behind text: tabstop
		("8 2 3 1", "ab|", &["tab", "tab"], "ab    |"),             // ... or softtabstop
		("8 2 -1 1", "abc|", &["tab"], "abc |"),                    // ... or shiftwidth
		("4 0 0 0", "|x", &["tab"], "\t|x"),
		("8 4 0 0", "|x", &["tab"], "    |x"),                      // two half tabs become a tab
		("8 4 0 0", "|x", &["tab", "tab"], "\t|x"),
		("8 4 0 0", "|x", &["tab", "tab", "tab"], "\t    |x"),
		("4 0 0 1", "        |x", &["backspace"], "    |x"),
		("4 0 0 1", "      |x", &["backspace"], "    |x"),
		("8 4 0 0", "\t|x", &["backspace"], "    |x"),              // half of the tab is left
		("4 0 0 0", "\t\t|x", &["backspace"], "\t|x"),
		("4 0 0 1", "ab    |", &["backspace"], "ab   |"),           // behind text without softtabstop: one char
		("4 0 4 1", "ab      |", &["backspace"], "ab  |"),
		("4 0 4 1", "abcdef |", &["backspace"], "abcdef|"),         // never more than blanks
		("4 0 0 1", "a\n|x", &["backspace"], "a|x"),
		("4 2 0 1", "    x|", &["^tab"], "  x|"),
		("4 2 0 1", "\tx|", &["^tab"], "  x|"),                     // the line gets longer
		("4 2 0 1", " x|", &["^tab"], "x|"),
		("4 0 0 1", "\tx|", &["enter"], "\tx\n    |"),
		("4 0 0 0", "      x|", &["enter"], "      x\n\t  |"),
	] {
		assert_eq!(indented(o, text, keys), want, "{o}: {text:?} {keys:?}");
	}
	let on = Indent { tabstop: 4, shiftwidth: 2, softtabstop: 0, expandtab: true };
	assert_eq!(shift_text("a\n\tb\r\n\r\n\n c", false, on), "  a\n      b\r\n\r\n\n   c");
	// two cursors in the same blanks at the end of the text
	let mut e = ed("        ");
	(e.indent, e.caret, e.anchor, e.extra) = (Indent { shiftwidth: 8, ..on }, 8, 8, vec![(5, 5)]);
	press(&mut e, "backspace", NONE);
	assert_eq!(doc(&e), "");
}

#[test]
fn tabs_are_as_wide_as_tabstop() {
	let rows = |tabstop, text| {
		let mut n = 0;
		wrap_rows(text, 10, &Widths { tabstop, ..Widths::default() }, |_| n += 1);
		n
	};
	assert_eq!((rows(2, "\t\t\tabcd"), rows(4, "\t\t\tabcd"), rows(8, "\t\tab")), (1, 2, 2));
}

#[test]
fn relative_numbers_and_jumps() {
	let g = |l, r, rng| gutter_label(l, 4, r, rng);
	assert_eq!((g(4, None, None), g(2, None, None)), (Some(5), Some(3)));
	assert_eq!((g(4, Some(true), None), g(2, Some(true), None), g(9, Some(true), None)), (Some(5), Some(2), Some(5)));
	assert_eq!((g(4, Some(false), None), g(2, Some(false), None)), (Some(0), Some(2)));
	let r = Some(2);                              // :set rnu 2: two lines each way, the caret line always
	assert_eq!((g(2, Some(false), r), g(1, Some(false), r), g(6, Some(false), r), g(7, Some(false), r)), (Some(2), None, Some(2), None));
	let h = Some(true);                           // with `number` on, the far lines show their real numbers
	assert_eq!((g(2, h, r), g(1, h, r), g(6, h, r), g(7, h, r), g(4, h, r)), (Some(2), Some(2), Some(2), Some(8), Some(5)));
	assert_eq!(g(4, h, Some(0)), Some(5));
	let mut e = ed("a\nb\nc\nd\ne");
	e.goto_line(2);
	e.goto_relative(2);
	assert_eq!(e.line_col_1based().0, 4);
	e.goto_relative(-3);
	assert_eq!(e.line_col_1based().0, 1);
	e.goto_relative(-9);                          // clamps at the first line
	assert_eq!(e.line_col_1based().0, 1);
	e.goto_relative(99);                          // and at the last
	assert_eq!(e.line_col_1based().0, 5);
}

#[test]
fn edit_lines_and_goto_line() {
	let mut e = ed("a a\nb a\nc");
	e.goto_line(2);
	assert_eq!(e.line_col_1based(), (2, 1));
	e.goto_line(99);
	assert_eq!(e.line_col_1based(), (3, 1));
	e.goto_line(0);
	assert_eq!(e.line_col_1based(), (1, 1));
	assert_eq!(e.edit_lines(false, |t| (t.replace('a', "x"), 2)), Some(2));
	assert_eq!(doc(&e), "x x\nb a\nc");
	assert_eq!(e.edit_lines(true, |t| (t.to_owned(), 0)), Some(0));   // nothing changed, nothing recorded
	press(&mut e, "z", CMD);
	assert_eq!(doc(&e), "a a\nb a\nc");
}

#[test]
fn autopair_in_a_large_file_counts_bytes() {
	let p = std::env::temp_dir().join("jot_pair_large.txt");
	std::fs::write(&p, "héllo wörld\n").unwrap();
	let mut e = paired("");
	e.load(Buffer::open_mapped(&p).unwrap());
	while e.buf.scanning() {}
	let at = e.buf.idx_at(0, 5);                      // after "héllo": 6 bytes in
	e.move_to(at, false);
	text(&mut e, "(");
	assert_eq!(e.buf.slice_string(0, 99), "héllo() wörld\n");
	assert_eq!(e.caret, at + 1);
	text(&mut e, "ö");
	assert_eq!(e.caret, at + 3);
	text(&mut e, ")");
	assert_eq!(e.caret, at + 4);
	assert_eq!(e.buf.slice_string(0, 99), "héllo(ö) wörld\n");
}

const CTRL_ALT: Modifiers = Modifiers { alt: true, ..CMD };

#[test]
fn ctrl_d_adds_the_next_occurrence_and_edits_all_of_them() {
	let mut e = ed("foo bar foo baz foo");
	press(&mut e, "d", CMD);                      // selects the word
	assert_eq!(e.selection(), Some((0, 3)));
	press(&mut e, "d", CMD);
	press(&mut e, "d", CMD);
	assert_eq!(e.extra.len(), 2);
	press(&mut e, "d", CMD);                      // nothing left: no new cursor
	assert_eq!(e.extra.len(), 2);
	text(&mut e, "X");
	assert_eq!(doc(&e), "X bar X baz X");
	text(&mut e, "Y");
	assert_eq!(doc(&e), "XY bar XY baz XY");
	press(&mut e, "backspace", NONE);
	assert_eq!(doc(&e), "X bar X baz X");
	press(&mut e, "z", CMD);                      // one step per keystroke, and Ctrl+Z goes back to one cursor
	assert_eq!(doc(&e), "XY bar XY baz XY");
	assert!(e.extra.is_empty());
	press(&mut e, "z", CMD);
	press(&mut e, "z", CMD);
	assert_eq!(doc(&e), "foo bar foo baz foo");
	press(&mut e, "y", CMD);
	assert_eq!(doc(&e), "X bar X baz X");
}

#[test]
fn ctrl_alt_arrows_add_cursors_in_the_same_column() {
	let mut e = ed("abc\nde\nfghi\n");
	e.move_to(2, false);
	press(&mut e, "down", CTRL_ALT);          // "de" is shorter: the cursor is at its end
	press(&mut e, "down", CTRL_ALT);
	assert_eq!(e.extra.len(), 2);
	text(&mut e, "-");
	assert_eq!(doc(&e), "ab-c\nde-\nfg-hi\n");
	press(&mut e, "left", NONE);   // every cursor moves
	text(&mut e, "+");
	assert_eq!(doc(&e), "ab+-c\nde+-\nfg+-hi\n");
	press(&mut e, "enter", NONE);
	assert_eq!(doc(&e), "ab+\n-c\nde+\n-\nfg+\n-hi\n");
	press(&mut e, "z", CMD);
	assert_eq!(doc(&e), "ab+-c\nde+-\nfg+-hi\n");
}

#[test]
fn cursors_that_meet_become_one_and_copy_paste_goes_line_by_line() {
	let mut e = ed("ab\ncd\nef");
	e.move_to(0, false);
	press(&mut e, "down", CTRL_ALT);
	press(&mut e, "down", CTRL_ALT);
	press(&mut e, "delete", NONE);      // each cursor removes the char after it
	assert_eq!(doc(&e), "b\nd\nf");
	press(&mut e, "right", NONE);
	press(&mut e, "right", NONE);  // the cursors cannot pass the end of their lines... they run into the next one
	assert!(e.extra.len() <= 2);
	// copy: one line per selection, in text order
	let mut e = ed("one two three");
	press(&mut e, "d", CMD);
	e.move_to(4, false);
	e.anchor = 4;
	e.caret = 7;
	e.extra = vec![(3, 0), (13, 8)];
	let mut copied = None;
	e.handle_event(&Event::Copy, &mut copied);
	assert_eq!(copied.as_deref(), Some("one\ntwo\nthree"));
	e.handle_event(&Event::Paste("A\nB\nC".into()), &mut None);
	assert_eq!(doc(&e), "A B C");
	e.handle_event(&Event::Paste("only".into()), &mut None);
	assert_eq!(doc(&e), "Aonly Bonly Conly");      // not as many lines as cursors: the whole text at each
}

#[gpui::test]
fn alt_click_adds_and_removes_cursors_and_they_are_drawn(cx: &mut gpui::TestAppContext) {
	let mut e = ed("abc\ndef");
	e.add_cursor(5);
	assert_eq!((e.caret, e.extra.clone()), (5, vec![(0, 0)]));
	e.add_cursor(0);                                  // on a cursor: it goes away
	assert!(e.extra.is_empty());
	e.add_cursor(2);
	e.extra.push((1, 0));
	let mut s = Screen::new(cx);
	let st = style(false);
	frame(&mut s, &mut e, &st, 400.0, true);    // draws without panicking, and keeps the cursors
	assert_eq!(e.extra.len(), 2);
}

#[test]
fn a_large_file_has_one_cursor() {
	let p = std::env::temp_dir().join("jot_cursors_large.txt");
	std::fs::write(&p, "abc abc\nabc\n").unwrap();
	let mut e = ed("");
	e.load(Buffer::open_mapped(&p).unwrap());
	while e.buf.scanning() {}
	press(&mut e, "d", CMD);
	press(&mut e, "d", CMD);
	press(&mut e, "down", CTRL_ALT);
	e.add_cursor(4);
	assert!(e.extra.is_empty());
}

// whether a frame paints some text in this color (gpui shows the colors of a shaped line only in its Debug text)
fn paints_text_in(s: &mut Screen, e: &mut Editor, st: &EditorStyle, color: Rgba) -> bool {
	let color = format!("{:?}", gpui::Hsla::from(color));
	s.draw(e, st, 800.0, None, false).iter().any(|p| matches!(p, Paint::Text(_, line, _) if format!("{line:?}").contains(&color)))
}

#[gpui::test]
fn syntax_colors_are_painted_followed_through_edits_and_switched_off(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let st = style(false);
	let pal = syntax::default_palette();
	let kw = pal[0];                                                     // "keyword"
	let lang: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
	let g = Arc::new(Grammar::new("rust", lang, tree_sitter_rust::HIGHLIGHTS_QUERY, None).unwrap());
	let mut e = ed("fn main() {}\n\tlet x = 1;\n");
	for _ in 0..2 { frame(&mut s, &mut e, &st, 800.0, false); }
	assert!(!paints_text_in(&mut s, &mut e, &st, kw));            // off: the plain colour only
	e.set_grammar(Some(g.clone()));
	assert!(!paints_text_in(&mut s, &mut e, &st, kw));            // a grammar but no palette: still off
	e.syntax_palette = Some(pal);
	assert!(!paints_text_in(&mut s, &mut e, &st, kw));            // on, but the frame does not wait for the colors
	while e.syntax.as_ref().unwrap().busy() { frame(&mut s, &mut e, &st, 800.0, false); }
	assert!(paints_text_in(&mut s, &mut e, &st, kw));
	e.jump_to(0);
	text(&mut e, "pub ");                                                 // typed: followed in the tree
	assert_eq!(doc(&e), "pub fn main() {}\n\tlet x = 1;\n");
	frame(&mut s, &mut e, &st, 800.0, false);
	assert!(paints_text_in(&mut s, &mut e, &st, kw));
	press(&mut e, "z", CMD);                                           // undone
	assert_eq!(doc(&e), "fn main() {}\n\tlet x = 1;\n");
	frame(&mut s, &mut e, &st, 800.0, false);
	assert!(paints_text_in(&mut s, &mut e, &st, kw));
	e.set_grammar(Some(g));                                               // the same grammar again: nothing is rebuilt
	e.set_grammar(None);                                                  // off: the tree is gone
	assert!(!paints_text_in(&mut s, &mut e, &st, kw));
	assert!(e.syntax.is_none());
	// a large file is never colored
	let p = std::env::temp_dir().join("jot_syntax_large.rs");
	std::fs::write(&p, "fn main() {}\n".repeat(50)).unwrap();
	let lang: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
	let mut big = Editor::new();
	big.load(Buffer::open_mapped(&p).unwrap());
	big.set_grammar(Some(Arc::new(Grammar::new("rust", lang, tree_sitter_rust::HIGHLIGHTS_QUERY, None).unwrap())));
	big.syntax_palette = Some(pal);
	for _ in 0..3 { assert!(!paints_text_in(&mut s, &mut big, &st, kw)); }
}

// a bigger text: colors arrive from the worker, and typing meanwhile is not held up
#[gpui::test]
fn a_big_text_is_colored_from_a_thread(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let st = style(false);
	let pal = syntax::default_palette();
	let kw = pal[0];
	let lang: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
	let g = Arc::new(Grammar::new("rust", lang, tree_sitter_rust::HIGHLIGHTS_QUERY, None).unwrap());
	let mut e = ed(&"fn main() { let x = 1; }\n".repeat(8000));        // 200 KB
	e.set_grammar(Some(g));
	e.syntax_palette = Some(pal);
	let mut frames = 0;
	while !paints_text_in(&mut s, &mut e, &st, kw) {
		frames += 1;
		assert!(frames < 5000, "never colored");
		std::thread::sleep(std::time::Duration::from_millis(1));
	}
	e.jump_to(0);
	text(&mut e, "pub ");                                                // typed while colored: the frame still paints
	frame(&mut s, &mut e, &st, 800.0, false);
	assert!(paints_text_in(&mut s, &mut e, &st, kw));
	while e.syntax.as_ref().unwrap().busy() { frame(&mut s, &mut e, &st, 800.0, false); std::thread::sleep(std::time::Duration::from_millis(1)); }
	assert!(paints_text_in(&mut s, &mut e, &st, kw));
}

#[test]
fn edits_from_a_server_are_one_undo_step_and_keep_the_caret() {
	let mut e = ed("let  a = 1;\nlet b  = 2;\n");
	e.caret = e.buf.idx_at(1, 9);        // after "let b  = 2"
	e.anchor = e.caret;
	let at = |l, c| e.buf.idx_at(l, c);
	let edits = vec![(at(1, 5), at(1, 7), " ".to_owned()), (at(0, 3), at(0, 5), " ".to_owned()), (at(0, 4), at(0, 5), "x".to_owned()), (at(0, 0), at(0, 0), String::new())];
	assert!(e.apply_edits(edits));          // the overlapping and the empty ones are skipped
	assert_eq!(doc(&e), "let a = 1;\nlet b = 2;\n");
	assert_eq!(e.buf.line_col(e.caret), (1, 8));   // still before the "2"
	e.buf.undo();
	assert_eq!(doc(&e), "let  a = 1;\nlet b  = 2;\n");
	assert!(!e.apply_edits(vec![(0, 0, String::new())]));
	e.readonly = true;
	assert!(!e.apply_edits(vec![(0, 1, "x".to_owned())]));
}

#[test]
fn diagnostics_are_found_by_caret_and_walked_in_order() {
	let mut e = ed("a\nbb\nccc\n");
	let d = |line, from, to, severity| Diag { line, from, to, severity, message: format!("m{line}") };
	e.diagnostics = vec![d(0, 0, 1, 2), d(1, 0, 1, 3), d(1, 1, 2, 1), d(2, 0, 0, 4)];
	assert_eq!(e.diag_counts(), (1, 1));
	e.jump_to(e.buf.idx_at(1, 1));
	assert_eq!(e.diag_here().unwrap().severity, 1);
	e.jump_to(e.buf.idx_at(1, 0));
	assert_eq!(e.diag_here().unwrap().severity, 3);
	assert_eq!(e.goto_diagnostic(true).unwrap(), "2:2 m1");
	assert_eq!(e.goto_diagnostic(true).unwrap(), "3:1 m2");
	assert_eq!(e.goto_diagnostic(true).unwrap(), "1:1 m0");     // wraps
	assert_eq!(e.goto_diagnostic(false).unwrap(), "3:1 m2");
	e.diagnostics.clear();
	assert!(e.goto_diagnostic(true).is_none() && e.diag_here().is_none());
}

#[test]
fn a_long_answer_is_narrowed_by_the_typed_word_before_it_is_cut() {
	// a server like Godot's sends everything in reach and leaves the filtering to the client
	let item = |l: String| CompItem { label: l.clone(), insert: l.clone(), lower: l.to_lowercase(), filter: l, kind: 'f', ..CompItem::default() };
	let mut items: Vec<CompItem> = (0..3000).map(|i| item(format!("alpha{i:04}"))).collect();
	items.push(item("math_things".to_owned()));            // far past any cut of the first 500
	let mut e = ed("let x = math_");
	e.jump_to(e.buf.len_chars());
	assert!(e.open_completion(items, e.word_start()));
	let shown = e.comp.as_ref().map(|c| c.shown.iter().map(|&i| c.items[i].insert.clone()).collect::<Vec<_>>());
	assert_eq!(shown, Some(vec!["math_things".to_owned()]));
	let items: Vec<CompItem> = (0..3000).map(|i| item(format!("alpha{i:04}"))).collect();
	let mut e = ed("let x = al");
	e.jump_to(e.buf.len_chars());
	assert!(e.open_completion(items, e.word_start()));
	assert_eq!(e.comp.as_ref().map(|c| c.shown.len()), Some(500));   // what is drawn stays small
}

#[test]
fn the_completion_list_filters_walks_and_inserts() {
	let item = |l: &str| CompItem { label: format!("{l}()"), insert: l.to_owned(), filter: l.to_owned(), lower: l.to_lowercase(), kind: 'f', ..CompItem::default() };
	let mut e = ed("let x = fo");
	e.jump_to(e.buf.len_chars());
	assert_eq!(e.word_start(), 8);
	assert!(e.open_completion(vec![item("foo"), item("food"), item("bar"), item("Fox")], 8));
	let shown = |e: &Editor| e.comp.as_ref().map(|c| c.shown.iter().map(|&i| c.items[i].insert.clone()).collect::<Vec<_>>());
	assert_eq!(shown(&e), Some(vec!["foo".to_owned(), "food".to_owned(), "Fox".to_owned()]));   // case does not matter
	press(&mut e, "down", NONE);
	press(&mut e, "down", NONE);
	press(&mut e, "down", NONE);         // wraps
	assert_eq!(e.comp.as_ref().unwrap().sel, 0);
	press(&mut e, "up", NONE);
	assert_eq!(e.comp.as_ref().unwrap().sel, 2);
	text(&mut e, "o");                                       // typing narrows it: "foo" is exact, so only "food" is left
	assert_eq!(shown(&e), Some(vec!["food".to_owned()]));
	press(&mut e, "backspace", NONE);
	assert_eq!(shown(&e).unwrap().len(), 3);
	press(&mut e, "tab", NONE);                // accepts the first: replaces "fo", not the rest of the line
	assert_eq!(doc(&e), "let x = foo");
	assert!(e.comp.is_none());
	e.buf.undo();                                            // one undo step for the insertion
	assert_eq!(doc(&e), "let x = fo");

	// anything that is not part of a word closes it; Enter inserts when it is open and breaks the line when not
	e.jump_to(e.buf.len_chars());
	assert!(e.open_completion(vec![item("foo")], 8));
	text(&mut e, ".");
	assert!(e.comp.is_none());
	assert_eq!(doc(&e), "let x = fo.");
	assert!(!e.open_completion(vec![item("foo")], 8), "the caret is not in that word any more");
	press(&mut e, "enter", NONE);
	assert_eq!(doc(&e), "let x = fo.\n");
	assert!(e.open_completion(vec![item("bar")], e.word_start()), "an empty word matches everything");
	assert!(e.close_completion() && e.comp.is_none());
}

#[test]
fn the_editor_asks_for_a_list_after_two_letters_a_dot_or_two_colons() {
	let mut e = ed("");
	text(&mut e, "a");
	assert_eq!(e.comp_request.take(), None);
	text(&mut e, "b");
	assert_eq!(e.comp_request.take(), Some(false));
	text(&mut e, "c");
	assert_eq!(e.comp_request.take(), None);                 // only on the second letter of a word
	text(&mut e, ".");
	assert_eq!(e.comp_request.take(), Some(false));
	text(&mut e, ":");
	assert_eq!(e.comp_request.take(), None);
	text(&mut e, ":");
	assert_eq!(e.comp_request.take(), Some(false));
	press(&mut e, "space", CMD);
	assert_eq!(e.comp_request.take(), Some(true));
	e.readonly = true;
	text(&mut e, "q");
	text(&mut e, "r");
	assert_eq!(e.comp_request.take(), None);
}

#[gpui::test]
fn the_completion_list_is_painted_and_goes_when_the_editor_loses_the_keyboard(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let (bg, sel) = (rgb(9, 8, 7), rgb(7, 8, 9));
	let mut e = ed("let x = fo");
	e.popup_colors = [bg, sel, WHITE];
	e.jump_to(10);
	let mut frame = |e: &mut Editor, focus: bool| {
		let out = s.draw(e, &style(false), 800.0, None, focus);
		(quads(&out, bg), quads(&out, sel))
	};
	frame(&mut e, true);
	let items = (0..30).map(|i| CompItem { label: format!("fo{i}"), insert: format!("fo{i}"), filter: format!("fo{i}"), lower: format!("fo{i}"), kind: 'f', ..CompItem::default() }).collect();
	assert!(e.open_completion(items, 8));
	assert_eq!(frame(&mut e, true), (1, 1));       // the list and its selected row
	for _ in 0..12 {
		press(&mut e, "down", NONE);
	}
	assert_eq!(frame(&mut e, true), (1, 1));       // the window of ten rows follows the selection
	e.extra.push((0, 0));                            // a second cursor: no list
	assert_eq!(frame(&mut e, true), (0, 0));
	assert!(e.comp.is_none());
	e.extra.clear();
	let items = vec![CompItem { label: "foo".into(), insert: "foo".into(), filter: "foo".into(), lower: "foo".into(), kind: 'f', ..CompItem::default() }];
	assert!(e.open_completion(items, 8));
	frame(&mut e, false);                            // the keyboard went to the command bar
	assert!(e.comp.is_none());
}

// a window of a plugin is lower than its list, which is painted over what is around it
#[gpui::test]
fn the_list_of_a_low_box_uses_the_whole_window(cx: &mut gpui::TestAppContext) {
	let s = Screen::new(cx);
	let bg = rgb(9, 8, 7);
	let bottom = s.cx.update(|w, _| f32::from(w.viewport_size().height));
	let mut st = style(false);
	st.one_line = true;
	for (top, below) in [(40.0, true), (bottom - 30.0, false)] {
		let mut e = ed("");
		(e.boxed, e.popup_colors) = (true, [bg, WHITE, WHITE]);
		e.open_texts((0..30).map(|i| i.to_string()).collect(), 0);
		let area = Bounds::new(point(px(50.0), px(top)), size(px(100.0), px(20.0)));
		let out = s.cx.update(|w, _| e.show(area, &st, None, true, s.now, &Wake::default(), w));
		assert_eq!((quads(&out, bg), quads(&e.popup, bg)), (0, 1));
		let list = e.popup.iter().find_map(|p| match p {
			Paint::Quad(q) if q.background == bg.into() => Some(q.bounds),
			_ => None,
		}).unwrap();
		let (a, b) = (f32::from(list.top()), f32::from(list.bottom()));
		assert!(a >= 0.0 && b <= bottom && b - a > 60.0, "{a} {b}");
		assert!(if below { a > top } else { b <= top + 2.0 }, "{a} {b} {top}");
	}
}

#[test]
fn enter_on_the_completion_list_inserts_and_adds_no_line() {
	let mut e = ed("let x = fo");
	e.jump_to(10);
	let item = |l: &str| CompItem { label: l.to_owned(), insert: l.to_owned(), filter: l.to_owned(), lower: l.to_lowercase(), kind: 'f', ..CompItem::default() };
	assert!(e.open_completion(vec![item("foo"), item("food")], 8));
	press(&mut e, "down", NONE);
	press(&mut e, "enter", NONE);
	text(&mut e, "\r");                                // some systems send the line break as text too
	text(&mut e, "\n");
	assert_eq!(doc(&e), "let x = food");
	assert!(e.comp.is_none());
}

#[test]
fn snippets_are_read_the_way_servers_write_them() {
	assert_eq!(parse_snippet("foo(${1:a}, ${2:b})$0"), ("foo(a, b)".to_owned(), vec![(4, 5), (7, 8)], Some(9)));
	assert_eq!(parse_snippet("${2:b} ${1:a}"), ("b a".to_owned(), vec![(2, 3), (0, 1)], None));   // visited in number order
	assert_eq!(parse_snippet("f($1)"), ("f()".to_owned(), vec![(2, 2)], None));
	assert_eq!(parse_snippet("x${1|up,down|}y"), ("xupy".to_owned(), vec![(1, 3)], None));
	assert_eq!(parse_snippet("\\$1 $TM_FILENAME ${NAME:dflt} {a}"), ("$1   {a}".to_owned(), vec![], None));
	assert_eq!(parse_snippet("v${1:a{b}c}$0"), ("va{b}c".to_owned(), vec![(1, 6)], Some(6)));
	assert_eq!(parse_snippet("é${1:日本}$0"), ("é日本".to_owned(), vec![(1, 3)], Some(3)));         // chars, not bytes
	assert_eq!(parse_snippet("plain"), ("plain".to_owned(), vec![], None));
}

#[test]
fn tab_walks_through_the_parameters_of_an_inserted_function() {
	let item = |insert: &str| CompItem { label: "func(…)".to_owned(), insert: insert.to_owned(), filter: "func".to_owned(), lower: "func".to_owned(), kind: 'f', snippet: true, ..CompItem::default() };
	let mut e = ed("let x = fu");
	e.jump_to(10);
	assert!(e.open_completion(vec![item("func(${1:alpha}, ${2:b})$0")], 8));
	press(&mut e, "enter", NONE);              // inserts: no line break
	assert_eq!(doc(&e), "let x = func(alpha, b)");
	assert_eq!(e.selected_text().as_deref(), Some("alpha")); // the first parameter is selected
	text(&mut e, "hi");                                      // typing replaces it
	assert_eq!(doc(&e), "let x = func(hi, b)");
	press(&mut e, "tab", NONE);                // the second, which moved
	assert_eq!(e.selected_text().as_deref(), Some("b"));
	press(&mut e, "tab", SHIFT);               // and back
	assert_eq!(e.selected_text().as_deref(), Some("hi"));
	text(&mut e, "hello");                                   // grows: the next one moves again
	press(&mut e, "tab", NONE);
	text(&mut e, "zed");
	assert_eq!(doc(&e), "let x = func(hello, zed)");
	press(&mut e, "tab", NONE);                // after the last: out of the parentheses, session over
	assert_eq!(e.caret, doc(&e).chars().count());
	assert!(e.snippet.is_none());
	press(&mut e, "tab", NONE);                // an ordinary Tab again
	assert_eq!(doc(&e), "let x = func(hello, zed)\t");

	// no $0: the end of the text; Esc gives the placeholders up; an edit elsewhere does too; so does undo
	let mut e = ed("fu");
	e.jump_to(2);
	assert!(e.open_completion(vec![item("func(${1:a})")], 0));
	press(&mut e, "tab", NONE);                // Tab accepts while the list is open
	assert!(e.end_snippet() && !e.end_snippet());
	let mut e = ed("fu");
	e.jump_to(2);
	assert!(e.open_completion(vec![item("func(${1:a}, ${2:b})")], 0));
	press(&mut e, "enter", NONE);
	e.jump_to(0);
	text(&mut e, "x");                                      // outside the placeholder
	assert!(e.snippet.is_none());
	let mut e = ed("fu");
	e.jump_to(2);
	assert!(e.open_completion(vec![item("func(${1:a}, ${2:b})")], 0));
	press(&mut e, "enter", NONE);
	press(&mut e, "z", CMD);
	assert!(e.snippet.is_none());
}

#[gpui::test]
fn the_message_of_a_problem_is_wrapped_and_shown_when_the_caret_rests(cx: &mut gpui::TestAppContext) {
	let mut out = Vec::new();
	wrap_words("one two  three", 7, &mut out);
	wrap_words("abcdefghij", 4, &mut out);
	assert_eq!(out, ["one two", "three", "abcd", "efgh", "ij"]);
	let mut s = Screen::new(cx);
	let (bg, bar) = (rgb(9, 8, 7), rgb(200, 1, 2));
	let mut e = ed("let x = 1;\nlet y = 2;\n");
	e.popup_colors = [bg, rgb(128, 128, 128), WHITE];
	e.diag_colors = Some([bar, rgb(255, 0, 0), rgb(0, 0, 255), rgb(0, 255, 0)]);
	e.diag_float = true;
	e.diagnostics = vec![Diag { line: 0, from: 4, to: 5, severity: 1, message: "unused variable: `x`\nhelp: prefix it with an underscore".to_owned() }];
	let start = s.now;
	let mut frame = |e: &mut Editor, t: f64| {
		s.now = start + Duration::from_secs_f64(t);
		quads(&s.draw(e, &style(false), 800.0, None, true), bg)
	};
	e.jump_to(5);                                    // at the end of the range: still on it
	assert_eq!(frame(&mut e, 1.0), 0);
	assert_eq!(frame(&mut e, 1.1), 0);        // it has not rested yet
	assert_eq!(frame(&mut e, 2.0), 1);        // now it has: the box (the underline of the range does not use its color)
	e.jump_to(15);                                   // another line: no problem here
	frame(&mut e, 2.1);
	assert_eq!(frame(&mut e, 3.0), 0);
	e.jump_to(5);
	frame(&mut e, 3.1);
	e.diag_float = false;
	assert_eq!(frame(&mut e, 5.0), 0);        // switched off
}

#[gpui::test]
fn the_message_of_a_problem_is_also_shown_when_the_mouse_rests_on_it(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let (bg, bar) = (rgb(9, 8, 7), rgb(200, 1, 2));
	let mut e = ed("let x = 1;\nlet y = 2;\n");
	e.popup_colors = [bg, rgb(128, 128, 128), WHITE];
	e.diag_colors = Some([bar, rgb(255, 0, 0), rgb(0, 0, 255), rgb(0, 255, 0)]);
	e.diag_float = true;
	e.diagnostics = vec![Diag { line: 0, from: 4, to: 5, severity: 1, message: "unused".to_owned() }];
	e.jump_to(15);                                   // the caret is elsewhere
	let st = style(false);
	let mut frame = |x: f32, t: f64| {
		s.now += Duration::from_secs_f64(t);
		s.cx.update(|w, _| e.mouse_move(point(px(x), px(12.0)), false, w));
		quads(&s.draw(&mut e, &st, 800.0, None, true), bg)
	};
	// the pointer walks along the first row; the box must show for some place on "x" once it has rested, and nowhere else
	let shown: Vec<f32> = (0..40).map(|k| 5.0 + k as f32 * 4.0).filter(|&x| { frame(x, 1.0); frame(x, 2.0) == 1 }).collect();
	assert!(!shown.is_empty() && shown.len() <= 3, "{shown:?}");
	assert_eq!(frame(300.0, 3.0) + frame(300.0, 4.0), 0);
}

// the rows between the caret and the top and the bottom of the window (600 pixels high)
fn rows_around(e: &Editor) -> (f32, f32) {
	let (top, h) = (f32::from(e.caret_bounds.top()), f32::from(e.caret_bounds.size.height));
	(top / h, (600.0 - top - h) / h)
}

#[gpui::test]
fn scrolloff_keeps_lines_around_the_caret(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	for wrap in [false, true] {
		let mut e = ed(&"line\n".repeat(300));
		let mut st = style(wrap);
		frame(&mut s, &mut e, &st, 800.0, true);
		for _ in 0..100 { press(&mut e, "down", NONE); frame(&mut s, &mut e, &st, 800.0, true); }
		assert!(rows_around(&e).1.abs() < 0.1, "0: the caret goes to the edge");
		st.scrolloff = 5;                                        // counts at once
		frame(&mut s, &mut e, &st, 800.0, true);
		assert!((rows_around(&e).1 - 5.0).abs() < 0.1, "{:?}", rows_around(&e));
		for _ in 0..60 {
			press(&mut e, "up", NONE);
			frame(&mut s, &mut e, &st, 800.0, true);
			assert!(rows_around(&e).0 > 4.9);
		}
		assert!((rows_around(&e).0 - 5.0).abs() < 0.1);
		press(&mut e, "home", CMD);
		frame(&mut s, &mut e, &st, 800.0, true);
		assert_eq!((e.caret, e.scroll.y), (0, 0.0));                 // no empty rows at the ends of the text
		press(&mut e, "end", CMD);
		frame(&mut s, &mut e, &st, 800.0, true);
		let v = e.view.clone().unwrap();
		assert_eq!(e.scroll.y, e.scroll_max(&v).y);
		st.scrolloff = 999;
		e.jump_to(500);
		frame(&mut s, &mut e, &st, 800.0, true);
		for key in ["down", "down", "up", "pagedown"] {
			press(&mut e, key, NONE);
			frame(&mut s, &mut e, &st, 800.0, true);
			let (a, b) = rows_around(&e);
			assert!((a - b).abs() < 0.1, "in the middle: {a} {b}");
		}
	}
}

// The window scrolls when the button is released, and the second click of a double click still gets the word of the first.
#[gpui::test]
fn a_click_near_the_edge_scrolls_after_the_button_is_up(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let st = EditorStyle { scrolloff: 5, ..style(false) };
	let mut e = ed(&(0..300).map(|i| format!("word{i}\n")).collect::<String>());
	frame(&mut s, &mut e, &st, 800.0, true);
	let at = point(px(70.0), px(590.0));
	s.cx.update(|window, _| e.mouse_down(at, 1, NONE, window));
	frame(&mut s, &mut e, &st, 800.0, true);
	let line = e.buf.line_col(e.caret).0;
	assert_eq!(e.scroll.y.min(20.0), e.scroll.y, "only a row that was cut off is brought in");
	e.mouse_up();
	frame(&mut s, &mut e, &st, 800.0, true);
	assert!((rows_around(&e).1 - 5.0).abs() < 0.1);
	s.cx.update(|window, _| e.mouse_down(at, 2, NONE, window));
	assert_eq!(e.selected_text(), Some(format!("word{line}")));
	e.mouse_up();
	s.click(&mut e, 70.0, 300.0);                             // the next click is a new one
	assert_ne!(e.buf.line_col(e.caret).0, line);
}

#[gpui::test]
fn only_some_matches_are_highlighted(cx: &mut gpui::TestAppContext) {
	let mut s = Screen::new(cx);
	let re = Regex::new("word").unwrap();
	for wrap in [false, true] {
		let mut e = ed(&"a word\n".repeat(10));
		let mut st = style(wrap);
		frame(&mut s, &mut e, &st, 800.0, false);
		let mut count = |e: &mut Editor, n, st: &mut EditorStyle| { st.search_count = n; highlight_rects(&mut s, e, st, &re) };
		assert_eq!(count(&mut e, None, &mut st), 10);
		assert_eq!([1, 3, 10, 50].map(|n| count(&mut e, Some(n), &mut st)), [1, 3, 10, 10]);
		text(&mut e, "word ");                                 // the matches are looked up again when the text changes
		e.move_to(0, false);
		assert_eq!(count(&mut e, Some(50), &mut st), 11);
		press(&mut e, "z", CMD);
		assert_eq!(count(&mut e, Some(50), &mut st), 10);
	}
	// those that are far away from the window are not painted
	let mut e = ed(&"a word\n".repeat(1000));
	let st = EditorStyle { search_count: Some(3), ..style(false) };
	frame(&mut s, &mut e, &st, 800.0, false);
	e.scroll_by(0.0, -5000.0);
	assert_eq!(highlight_rects(&mut s, &mut e, &st, &re), 0);
}

// Undo and redo (also of several cursors at once) are followed edit by edit: the colors are not thrown away, and once
// the parse is done they are what a new parse of the text gives.
#[test]
fn undo_and_redo_keep_the_colors() {
	let g = Arc::new(Grammar::new("rust", tree_sitter_rust::LANGUAGE.into(), tree_sitter_rust::HIGHLIGHTS_QUERY, None).unwrap());
	let colors = |s: &mut Syntax, r: &ropey::Rope| {
		let n = r.len_bytes();
		for _ in 0..5000 {
			s.update(r, 0..n, &Wake::default());
			if !s.busy() { break; }
			std::thread::sleep(Duration::from_millis(1));
		}
		(0..n).map(|b| s.hl().group_at(b)).collect::<Vec<_>>()
	};
	let mut e = Editor::new();
	e.load(Buffer::from_text("fn é() {}\nfn b() {}\nfn c() {}\n"));
	e.set_grammar(Some(g.clone()));
	let first = colors(e.syntax.as_mut().unwrap(), e.buf.rope().unwrap());
	assert!(first[0] != 0);
	for l in 0..3 {
		let at = e.buf.line_to_char(l);
		if l == 0 { e.jump_to(at) } else { e.extra.push((at, at)); }
	}
	e.each(|e| e.type_text("pub /*é*/ "));
	e.undo();
	assert_eq!(e.buf.slice_string(0, 99), "fn é() {}\nfn b() {}\nfn c() {}\n");
	assert_eq!(e.syntax.as_ref().unwrap().hl().groups, first, "before any new parse");
	for back in [false, true, false, true] {
		if back { e.undo() } else { e.redo() }
		let got = colors(e.syntax.as_mut().unwrap(), e.buf.rope().unwrap());
		assert_eq!(got, colors(&mut Syntax::new(g.clone()), e.buf.rope().unwrap()));
		assert_eq!(got == first, back);
	}
}

// The entry `insert`, which replaces the columns `range` of line `at.0`, asked for at `at`
fn edit_item(filter: &str, insert: &str, at: (usize, usize), range: (usize, usize), extra: Vec<RawEdit>) -> CompItem {
	let edit = Some(Box::new(CompEdit { at, range: Some(range), extra }));
	CompItem { label: filter.to_owned(), insert: insert.to_owned(), filter: filter.to_owned(), lower: filter.to_lowercase(), kind: 'f', edit, ..CompItem::default() }
}

#[test]
fn a_completion_replaces_what_the_server_says() {
	// (the text, the caret, what is typed while the server thinks, filter, insert, range, the result)
	for (src, at, typed, filter, insert, range, want) in [
		("#include <vect>", 14, "", "vector>", "vector>", (10, 15), "#include <vector>"),     // the > of the pair goes
		("#include <ve>", 12, "ct", "vector>", "vector>", (10, 13), "#include <vector>"),
		("  \"\"", 3, "", "\"name\"", "\"name\": ", (2, 4), "  \"name\": "),                    // and both quotes
		("  \"na\"", 5, "", "\"name\"", "\"name\": ", (2, 6), "  \"name\": "),
		("@med", 4, "i", "@media", "@media", (0, 4), "@media"),
		("é𝄞 foo-ba!", 10, "", "foo-bar", "foo-bar", (4, 10), "é𝄞 foo-bar!"),                   // columns are UTF-16
	] {
		let mut e = ed(src);
		e.jump_to(e.buf.idx_from_lsp(0, at));
		let start = e.word_start();
		text(&mut e, typed);
		assert!(e.open_completion(vec![edit_item(filter, insert, (0, at), range, Vec::new())], start), "{src}");
		press(&mut e, "enter", NONE);
		assert_eq!(doc(&e), want);
		press(&mut e, "z", CMD);
		assert_ne!(doc(&e), want);
	}
	// what does not go on from all that is replaced is not offered
	let mut e = ed("\"xy\"");
	e.jump_to(3);
	assert!(!e.open_completion(vec![edit_item("\"name\"", "", (0, 3), (0, 4), Vec::new())], 1));
}

#[test]
fn a_completion_makes_its_changes_elsewhere_in_the_same_step() {
	let edit = |start, end, text: &str| RawEdit { start, end, text: text.to_owned() };
	let mut e = ed("x\n\tfoo.db;\n");
	e.jump_to(9);
	let extra = vec![edit((1, 1), (1, 5), ""), edit((0, 0), (0, 0), "use a;\n"), edit((1, 7), (1, 8), "!")];
	let mut item = edit_item("dbg", "dbg(${1:foo})", (1, 7), (5, 7), extra);
	item.snippet = true;
	assert!(e.open_completion(vec![item], 7));
	press(&mut e, "tab", NONE);
	assert_eq!(doc(&e), "use a;\nx\n\tdbg(foo)!\n");
	assert_eq!(e.selected_text().as_deref(), Some("foo"));
	press(&mut e, "z", CMD);
	assert_eq!(doc(&e), "x\n\tfoo.db;\n");
}

#[test]
fn a_completion_of_several_lines_lines_up() {
	for (src, spaces, want) in [
		("\tfo", false, "\tfor {\n\t\tx\n\n\t}"),
		("    fo", true, "    for {\n        x\n\n    }"),
		("a\r\n\tfo", false, "a\r\n\tfor {\r\n\t\tx\r\n\r\n\t}"),
	] {
		for body in ["for {\n\t$1x\n\n}", "for {\n    $1x\n\n}"] {
			let mut e = ed(src);
			e.indent.expandtab = spaces;
			e.jump_to(e.buf.len_chars());
			let item = CompItem { insert: body.to_owned(), filter: "for".to_owned(), lower: "for".to_owned(), snippet: true, ..CompItem::default() };
			assert!(e.open_completion(vec![item], e.word_start()));
			press(&mut e, "enter", NONE);
			assert_eq!(doc(&e), want);
			assert_eq!(e.buf.char_at(e.caret), Some('x'));
		}
	}
}

// Rust code with a small indents.scm; the caret is at the |
fn rust_at(src: &str, pairs: bool) -> Editor {
	let query = r#"[(block) (arguments) (match_block)] @indent.begin ["}" ")"] @indent.branch [(string_literal) (block_comment)] @indent.auto"#;
	let g = Grammar::new("rust", tree_sitter_rust::LANGUAGE.into(), tree_sitter_rust::HIGHLIGHTS_QUERY, None).unwrap();
	let mut e = if pairs { paired(&src.replace('|', "")) } else { ed(&src.replace('|', "")) };
	e.set_grammar(Some(Arc::new(g.with_indents("rust", query))));
	while e.syntax.as_ref().unwrap().busy() {
		let r = e.buf.rope().unwrap().clone();
		e.syntax.as_mut().unwrap().update(&r, 0..r.len_bytes(), &Wake::default());
		std::thread::sleep(Duration::from_millis(1));
	}
	e.jump_to(src.chars().position(|c| c == '|').unwrap());
	e
}

fn with_caret(e: &Editor) -> String {
	e.buf.slice_string(0, e.caret) + "|" + &e.buf.slice_string(e.caret, e.buf.len_chars())
}

#[test]
fn enter_indents_as_the_query_says() {
	for (src, pairs, want) in [
		("fn a() {|}", true, "fn a() {\n\t|\n}"),                               // the closer goes to its own line
		("fn a() {\n\tb();|\n}", true, "fn a() {\n\tb();\n\t|\n}"),
		("fn a() {\n\tif b {|\n\t}\n}", false, "fn a() {\n\tif b {\n\t\t|\n\t}\n}"),
		("fn a() {\n\tb();|   c();\n}", false, "fn a() {\n\tb();\n\t|c();\n}"),     // the blanks behind the caret go
		("fn a() {\n  \"x|y\";\n}", false, "fn a() {\n  \"x\n  |y\";\n}"),          // @indent.auto: as the line above
		("fn a() {}|", false, "fn a() {}\n|"),
	] {
		let mut e = rust_at(src, pairs);
		press(&mut e, "enter", NONE);
		assert_eq!(with_caret(&e), want);
		press(&mut e, "z", CMD);
		assert_eq!(doc(&e), src.replace('|', ""), "one undo step");
	}
	// spaces and the width of a level come from the options
	let mut e = rust_at("fn a() {|}", true);
	(e.indent.expandtab, e.indent.shiftwidth) = (true, 2);
	press(&mut e, "enter", NONE);
	assert_eq!(with_caret(&e), "fn a() {\n  |\n}");
	// without a query it is autoindent or nothing, as ever
	let mut e = rust_at("\tfn a() {|}", true);
	e.set_grammar(None);
	press(&mut e, "enter", NONE);
	assert_eq!(with_caret(&e), "\tfn a() {\n|}");
}

#[test]
fn a_closing_bracket_goes_back_a_level() {
	let mut e = rust_at("fn a() {\n\tif b {\n\t\tc();\n\t\t|\n}", false);
	text(&mut e, "}");
	assert_eq!(with_caret(&e), "fn a() {\n\tif b {\n\t\tc();\n\t}|\n}");
	let mut e = rust_at("fn a() {\n\t\tb(|;\n}", false);
	text(&mut e, ")");                                // not the first thing on its line: nothing moves
	assert_eq!(with_caret(&e), "fn a() {\n\t\tb()|;\n}");
}

// what is there after `word` is typed at the end of `src`, in a file of that name
fn closed(file: &str, src: &str, word: &str) -> String {
	let mut e = ed(src);
	e.blocks = crate::blocks::of(file);
	e.match_pairs = vec![('(', ')'), ('{', '}')];
	e.jump_to(e.buf.len_chars());
	word.chars().for_each(|c| text(&mut e, &c.to_string()));
	assert_eq!(e.caret, e.buf.len_chars());
	doc(&e)[src.trim_end_matches(is_blank).len()..].to_owned()
}

#[test]
fn closing_words_go_back_to_the_start_of_their_block() {
	for (file, src, word, want) in [
		("a.lua", "function f()\n\tif a then\n\t\tx()\n\t\t", "end", "\tend"),
		("a.lua", "function f()\n\tif a then\n\t\tx()\n\tend\n\t", "end", "end"),          // the block before it is closed
		("a.lua", "function f()\n\tif a then\n\t", "end", "\tend"),                        // an empty block
		("a.lua", "function f()\n\tif a then return end\n\t", "end", "end"),
		("a.lua", "function f()\n\tif a then\n\t\tx()\n\t", "end", "\tend"),               // taken back by hand already
		("a.lua", "\tif a then\n\t\tx()\n\t\t", "elseif", "\telseif"),
		("a.lua", "\tx()\n\t\ty()\n\t\t", "endpoint", "\t\tendpoint"),                     // another word: back again
		("a.lua", "\tx()\n\t\ty()\n\t\tz.", "end", "end"),                                     // not the first thing
		("a.py", "def f():\n    if a:\n        x()\n        ", "else", "\telse"),
		("a.rb", "class A\n  def b\n    x if y\n    ", "end", "  end"),
		("a.sh", "if a; then\n\tx\n\t", "fi", "fi"),
		("a.c", "\tint a;\n\t\tx();\n\t\t", "end", "\t\tend"),                              // no such word in C
		("a.c", "int f() {\n\tx();\n\t", "}", "}"),
		("a.c", "\tf(a,\n\t\tb\n\t\t", ")", "\t)"),
	] {
		assert_eq!(closed(file, src, word), want, "{file} {src:?} {word}");
	}
	assert!(crate::blocks::of("/x/Gemfile").is_some() && crate::blocks::of("C:\\x\\a.LUA").is_some() && crate::blocks::of("lua.txt").is_none());
}

#[test]
fn a_completed_closing_word_goes_back_too() {
	let mut e = ed("if a then\n\ten");
	e.blocks = crate::blocks::of("a.lua");
	e.jump_to(13);
	let item = CompItem { insert: "end".to_owned(), filter: "end".to_owned(), lower: "end".to_owned(), ..CompItem::default() };
	assert!(e.open_completion(vec![item], 11));
	press(&mut e, "enter", NONE);
	assert_eq!(with_caret(&e), "if a then\nend|");
	press(&mut e, "z", CMD);
	assert_eq!(doc(&e), "if a then\n\ten");
}

#[test]
fn an_indents_file_can_name_closing_words() {
	let query = r#"[(block) (if_expression)] @indent.begin "else" @indent.branch"#;
	let mut e = rust_at("fn a() {\n\tif b {\n\t\tc();\n\t}\n\t\t| {}\n}", false);
	let g = Grammar::new("rust", tree_sitter_rust::LANGUAGE.into(), "", None).unwrap();
	e.set_grammar(Some(Arc::new(g.with_indents("rust", query))));
	while e.syntax.as_ref().unwrap().busy() {
		let r = e.buf.rope().unwrap().clone();
		e.syntax.as_mut().unwrap().update(&r, 0..r.len_bytes(), &Wake::default());
		std::thread::sleep(Duration::from_millis(1));
	}
	"else".chars().for_each(|c| text(&mut e, &c.to_string()));
	assert_eq!(with_caret(&e), "fn a() {\n\tif b {\n\t\tc();\n\t}\n\telse| {}\n}");
}
