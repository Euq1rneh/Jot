use super::*;

const PAL: Palette = Palette { fg: [200; 3], bg: [10; 3], cursor: [255; 3], ansi: ANSI };

fn start(cmd: &str) -> Terminal {
	Terminal::spawn(Some(cmd), None, &std::env::temp_dir(), Size::default(), || {}).unwrap()
}

fn until(t: &mut Terminal, what: &str, ok: impl Fn(&Terminal) -> bool) {
	let start = Instant::now();
	while !ok(t) {
		assert!(start.elapsed() < Duration::from_secs(20), "waited for {what}, the screen is:\n{}", t.text());
		t.poll(&PAL);
		std::thread::sleep(Duration::from_millis(5));
	}
}

fn re(pattern: &str) -> regex::Regex {
	regex::RegexBuilder::new(pattern).multi_line(true).build().unwrap()
}

fn finish(cmd: &str) -> Terminal {
	let mut t = start(cmd);
	until(&mut t, "the end", |t| t.exit().is_some());
	t
}

#[test]
fn a_command_runs_and_its_output_and_exit_code_are_kept() {
	let t = finish("echo one; echo two");
	assert_eq!(t.text().lines().map(str::trim_end).collect::<Vec<_>>(), ["one", "two"]);
	assert!(t.exit().unwrap().ok());
	assert!(t.frame(&PAL).cursor.is_none(), "no cursor where nothing runs");
	let t = finish("exit 3");
	assert_eq!(t.exit().unwrap().code, 3);
	assert_eq!(t.text().trim(), "[exit code 3]");
}

#[test]
fn quotes_and_pipes_reach_the_shell_as_they_were_typed() {
	let t = finish(&format!(r#"echo '"a  b"' ; echo x| {} x"#, if cfg!(windows) { "findstr" } else { "grep" }));
	assert_eq!(t.text().lines().map(str::trim_end).collect::<Vec<_>>(), ["\"a  b\"", "x"]);
}

#[test]
#[cfg(unix)]
fn the_program_sees_a_terminal_of_the_right_size_and_reads_what_is_typed() {
	let mut t = start("test -t 0 && test -t 1 && stty size; read x; stty size; echo \"got $x\"; sleep 30");
	until(&mut t, "the size", |t| t.text().contains("24 80"));
	t.resize(Size { cols: 100, rows: 30, ..Size::default() });
	t.input("hello");
	assert!(t.key("enter", Mods::default()));
	until(&mut t, "the answer", |t| t.text().contains("got hello"));
	assert!(t.text().contains("30 100"), "{}", t.text());
	assert!(t.frame(&PAL).cursor.is_some());
	t.key("c", Mods { ctrl: true, ..Mods::default() });        // stops it, by way of the terminal
	until(&mut t, "the end", |t| t.exit().is_some());
	assert!(t.exit().unwrap().signal.is_some() || t.exit().unwrap().code != 0);
}

#[test]
#[cfg(unix)]
fn closing_it_stops_what_runs_in_it() {
	let mut t = start("sleep 300 & echo pid $! $$; wait");
	until(&mut t, "the pids", |t| t.text().contains("pid"));
	let pids: Vec<String> = t.text().split_whitespace().skip(1).map(str::to_owned).collect();
	assert_eq!(pids.len(), 2);
	drop(t);
	let gone = |pid: &String| !std::process::Command::new("kill").args(["-0", pid]).stderr(std::process::Stdio::null()).status().unwrap().success();
	let start = Instant::now();
	while !pids.iter().all(gone) {
		assert!(start.elapsed() < Duration::from_secs(5), "still running");
		std::thread::sleep(Duration::from_millis(20));
	}
}

#[test]
#[cfg(unix)]
fn a_program_that_does_not_read_or_leaves_something_running_does_not_block() {
	let mut t = start("sleep 300");
	let now = Instant::now();
	t.paste(&"x\n".repeat(200_000));
	t.poll(&PAL);
	assert!(now.elapsed() < Duration::from_secs(1));
	drop(t);
	assert!(now.elapsed() < Duration::from_secs(1));
	let now = Instant::now();
	let t = finish("setsid sleep 5 & echo done");               // it keeps the terminal open
	assert!(now.elapsed() < Duration::from_secs(3) && t.text().contains("done"));
}

#[test]
#[cfg(unix)]
fn colors_wide_chars_and_attributes_become_spans() {
	let t = finish(r"printf 'a\033[1;31mbc\033[0m\033[7md\033[0m \344\275\240x\033[38;5;21me\033[48;2;1;2;3mf\033[0m'");
	let rows = t.frame(&PAL).rows;
	let got: Vec<_> = rows[0].iter().map(|s| (s.col, s.cells, s.text.as_str(), s.fg, s.bg, s.bold)).collect();
	assert_eq!(got, [
		(0, 1, "a", PAL.fg, None, false),
		(1, 2, "bc", ANSI[1], None, true),
		(3, 1, "d", PAL.bg, Some(PAL.fg), false),
		(4, 1, " ", PAL.fg, None, false),
		(5, 2, "你", PAL.fg, None, false),
		(7, 1, "x", PAL.fg, None, false),
		(8, 1, "e", [0, 0, 255], None, false),
		(9, 1, "f", [0, 0, 255], Some([1, 2, 3]), false),
	]);
	assert!(rows[1..].iter().all(Vec::is_empty), "blank rows have nothing to draw");
}

#[test]
#[cfg(unix)]
fn a_lot_of_output_is_kept_scrolled_searched_and_copied() {
	let t = finish("seq 1 5000");
	assert_eq!(t.text(), (1..=5000).map(|n| format!("{n}\n")).collect::<String>());
	assert_eq!(t.frame(&PAL).offset, 0);
	t.wheel(3, 0, 0);
	assert_eq!(t.frame(&PAL).offset, 3);
	t.scroll_page(false);
	assert_eq!(t.frame(&PAL).offset, 0);

	assert_eq!(t.search(&re("^12.4$"), true), true);           // goes round to the top
	assert_eq!(t.selected_text().as_deref(), Some("1204"));
	let f = t.frame(&PAL);
	assert!(f.offset > 0 && f.rows.iter().flatten().any(|s| s.selected && s.text == "1204"));
	assert_eq!(f.rows.iter().position(|r| r.iter().any(|s| s.selected)), Some(f.rows.len() / 2), "in the middle");
	assert_eq!(t.search(&re("^12.4$"), true), true);
	assert_eq!(t.selected_text().as_deref(), Some("1214"));
	assert_eq!(t.search(&re("^12.4$"), false), true);
	assert_eq!(t.selected_text().as_deref(), Some("1204"));
	assert_eq!(t.search(&re("nothing"), true), false);
	let t = finish("echo Word word");
	assert_eq!(t.search(&re("word"), true), true);
	assert_eq!(t.selected_text().as_deref(), Some("word"));
	t.select_start(0, 0, false, 1);
	t.select_to(0, 2, true);
	assert_eq!(t.selected_text().as_deref(), Some("Wor"));
	t.select_start(0, 1, false, 2);
	assert_eq!(t.selected_text().as_deref(), Some("Word"));
	t.select_start(999, 999, false, 1);                               // outside the view: clamped
}

#[test]
#[cfg(unix)]
fn programs_get_answers_mouse_events_and_can_set_the_title_and_clipboard() {
	// the background color, as vim asks for it to choose dark or light
	let mut t = start(r"stty raw -echo; printf '\033]11;?\007'; head -c 23 | tr '\033\007' EB; printf '\033]2;my title\007\033]52;c;aGk=\007'; echo ready; head -c 1 >/dev/null");
	let start_at = Instant::now();
	let mut clip = None;
	while clip.is_none() && start_at.elapsed() < Duration::from_secs(10) {
		clip = t.poll(&PAL);
	}
	assert_eq!((clip.as_deref(), t.title.as_deref()), (Some("hi"), Some("my title")));
	assert!(t.text().contains("E]11;rgb:0a0a/0a0a/0a0a"), "{}", t.text());

	let mut t = start(r"stty raw -echo; printf '\033[?1000h\033[?1006hready'; head -c 19 | tr '\033' E; sleep 30");
	until(&mut t, "ready", |t| t.text().contains("ready"));
	assert!(!t.mouse(Mouse::Press(0), 2, 4, Mods { shift: true, ..Mods::default() }), "Shift selects text");
	assert!(t.mouse(Mouse::Press(0), 2, 4, Mods::default()));
	t.wheel(-1, 2, 4);
	until(&mut t, "the events", |t| t.text().contains("E[<0;5;3ME[<65;5;3M"));
}

#[test]
#[cfg(unix)]
fn an_update_that_never_ends_does_not_freeze_the_screen() {
	let mut t = start(r"printf '\033[?2026hhalf'; sleep 0.4; printf 'more'; sleep 30");
	until(&mut t, "the text", |t| t.text().contains("halfmore"));
}

#[test]
fn keys_are_sent_as_xterm_sends_them() {
	let none = Mods::default();
	let (ctrl, alt, shift) = (Mods { ctrl: true, ..none }, Mods { alt: true, ..none }, Mods { shift: true, ..none });
	for (key, mods, app, want) in [
		("enter", none, false, "\r"),
		("backspace", none, false, "\x7f"),
		("up", none, false, "\x1b[A"),
		("up", none, true, "\x1bOA"),
		("up", ctrl, true, "\x1b[1;5A"),
		("tab", shift, false, "\x1b[Z"),
		("delete", none, false, "\x1b[3~"),
		("f1", none, false, "\x1bOP"),
		("f5", shift, false, "\x1b[15;2~"),
		("c", ctrl, false, "\x03"),
		("[", ctrl, false, "\x1b"),
		("space", ctrl, false, "\0"),
		("b", alt, false, "\x1bb"),
		("b", Mods { alt: true, shift: true, ctrl: false }, false, "\x1bB"),
	] {
		assert_eq!(key_bytes(key, mods, app).as_deref(), Some(want.as_bytes()), "{key} {mods:?}");
	}
	assert_eq!(key_bytes("a", none, false), None, "plain text comes in through input()");
	assert_eq!(key_bytes("volumeup", none, false), None);
}

#[test]
fn pasted_text_cannot_leave_the_paste() {
	assert_eq!(paste_bytes("a\r\nb\n", false), b"a\rb\r");
	assert_eq!(paste_bytes("a\x1b[201~rm\n", true), b"\x1b[200~a[201~rm\r\x1b[201~");
}
