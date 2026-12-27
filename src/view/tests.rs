use super::*;
use crate::{DEFAULT_SPLASH, SPLASH_FILE, new_jot, rgb};
use gpui::{TestAppContext, VisualTestContext, point};

// Jot in a window without a screen
fn open_test(cx: &mut TestAppContext, jot: Jot) -> (Entity<JotView>, &mut VisualTestContext) {
	cx.executor().allow_parking();            // threads wake the window
	let (view, cx) = cx.add_window_view(|window, cx| {
		let (wake, asked) = Wake::new();
		JotView::new(jot, wake, asked, window, cx)
	});
	cx.simulate_resize(size(px(800.0), px(600.0)));
	cx.run_until_parked();
	(view, cx)
}

fn text(view: &Entity<JotView>, cx: &mut VisualTestContext) -> String {
	view.read_with(cx, |v, _| v.jot.ed.buf.slice_string(0, 9999))
}

fn cmd(view: &Entity<JotView>, cx: &mut VisualTestContext) -> String {
	view.read_with(cx, |v, _| v.jot.cmd.clone())
}

fn run(view: &Entity<JotView>, cx: &mut VisualTestContext, line: &str) {
	view.update(cx, |v, cx| { v.jot.run(line); cx.notify(); });
	cx.run_until_parked();
}

fn dir_with(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
	let dir = std::env::temp_dir().join(name);
	let _ = fs::remove_dir_all(&dir);
	fs::create_dir_all(&dir).unwrap();
	for (n, t) in files { fs::write(dir.join(n), t).unwrap(); }
	dir
}

#[gpui::test]
fn keys_and_text_go_where_the_mode_says(cx: &mut TestAppContext) {
	let mut j = new_jot();
	j.autopair = true;
	let (view, cx) = open_test(cx, j);
	cx.simulate_input("ab(c");
	cx.simulate_keystrokes("enter tab");
	cx.simulate_input("é");
	assert_eq!(text(&view, cx), "ab(c\n\té)");      // the closing bracket was typed too
	cx.simulate_keystrokes("backspace backspace backspace left");
	assert_eq!(text(&view, cx), "ab(c)");
	cx.simulate_keystrokes("alt-c");                                       // to the command bar
	cx.simulate_input("set number");
	assert_eq!((cmd(&view, cx).as_str(), text(&view, cx).as_str()), ("set number", "ab(c)"));
	cx.simulate_keystrokes("home delete");
	cx.simulate_input("S");
	cx.simulate_keystrokes("escape shift-escape alt-c");                   // Esc switches nothing, and what is typed stays
	assert_eq!(cmd(&view, cx), "Set number");
	assert!(view.read_with(cx, |v, _| v.jot.mode == Mode::Command));
	cx.simulate_keystrokes("alt-e alt-e escape");
	assert!(view.read_with(cx, |v, _| v.jot.mode == Mode::Edit));
	// a :map text without <CR> waits in the command bar with the caret after it
	view.update(cx, |v, cx| { v.jot.apply_key(":e "); cx.notify(); });
	cx.run_until_parked();
	cx.simulate_input("x");
	assert_eq!(cmd(&view, cx), ":e x");
	cx.simulate_keystrokes("alt-e");
	run(&view, cx, ":set line_nr_typo");
	assert!(cmd(&view, cx).starts_with("E:"));
	let px0 = view.read_with(cx, |v, _| v.jot.font_px);
	cx.simulate_keystrokes("ctrl-+");
	assert_eq!(view.read_with(cx, |v, _| v.jot.font_px), px0 + 1.0);
}

#[gpui::test]
fn a_chord_waits_for_its_next_step(cx: &mut TestAppContext) {
	let mut j = new_jot();
	for (key, text) in [("ctrl+shift+g a", ":set wrap<CR>"), ("ctrl+shift+g c", ":e "), ("ctrl+shift+g ctrl+k 1", ":set nowrap<CR>")] {
		assert_eq!(j.host("map", key, text), None);
	}
	let (view, cx) = open_test(cx, j);
	let bar = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.bar.buf.slice_string(0, 999));
	let wrap = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.wrap);
	cx.simulate_keystrokes("ctrl-shift-g");
	assert_eq!(bar(cx), "ctrl+shift+g was pressed. Waiting for next chord...");
	cx.simulate_keystrokes("a");
	assert_eq!((bar(cx).as_str(), wrap(cx), text(&view, cx).as_str()), ("", true, ""));
	cx.simulate_keystrokes("ctrl-shift-g ctrl-k");
	assert_eq!(bar(cx), "ctrl+shift+g ctrl+k was pressed. Waiting for next chord...");
	cx.simulate_keystrokes("1");
	assert!(!wrap(cx));
	// a key that is no step, also one that is a shortcut elsewhere, ends it and does nothing; the next one is typed
	for key in ["x", "escape", "enter", "ctrl-g", "alt-e", "ctrl-shift-g"] {
		cx.simulate_keystrokes("ctrl-shift-g");
		cx.simulate_keystrokes(key);
		assert_eq!((bar(cx).as_str(), text(&view, cx).as_str()), ("", ""), "{key}");
		assert!(view.read_with(cx, |v, _| v.jot.mode == Mode::Edit));
	}
	cx.simulate_keystrokes("ctrl-shift-g");
	cx.simulate_click(point(px(300.0), px(200.0)), Modifiers::none());
	assert_eq!(bar(cx), "");
	cx.simulate_input("a");
	assert_eq!(text(&view, cx), "a");
	// keys that are held down repeat: that is no next step, and no text
	let press = |cx: &mut VisualTestContext, key: &'static str, is_held: bool| {
		cx.simulate_event(KeyDownEvent { keystroke: Keystroke::parse(key).unwrap(), is_held, prefer_character_input: false });
	};
	for (key, held) in [("ctrl-shift-g", false), ("ctrl-shift-g", true), ("a", false), ("a", true)] {
		press(cx, key, held);
	}
	assert_eq!((wrap(cx), text(&view, cx).as_str()), (true, "a"));
	// ctrl+g still opens the command bar, and what is typed there survives a chord that is given up
	cx.simulate_keystrokes("ctrl-g");
	cx.simulate_input("wor");
	cx.simulate_keystrokes("ctrl-shift-g");
	assert!(bar(cx).starts_with("ctrl+shift+g was pressed"));
	cx.simulate_keystrokes("escape");
	cx.simulate_input("d");
	assert_eq!(cmd(&view, cx), ":word");
	cx.simulate_keystrokes("ctrl-shift-g");
	cx.update(|window, cx| view.update(cx, |v, cx| v.replace_text_in_range(None, "é", window, cx)));
	assert_eq!(cmd(&view, cx), ":wordé");
	cx.simulate_keystrokes("ctrl-shift-g c");                              // without <CR> the text waits in the bar
	cx.simulate_input("n");
	assert_eq!(cmd(&view, cx), ":e n");
}

#[gpui::test]
fn the_clipboard_is_shared_by_the_text_and_the_command_bar(cx: &mut TestAppContext) {
	let (view, cx) = open_test(cx, new_jot());
	cx.simulate_input("one");
	cx.simulate_keystrokes("enter");
	cx.simulate_input("two");
	cx.simulate_keystrokes("secondary-a secondary-c");
	assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("one\ntwo"));
	cx.simulate_keystrokes("secondary-x");
	assert_eq!(text(&view, cx), "");
	cx.simulate_keystrokes("alt-c secondary-v");
	assert_eq!(cmd(&view, cx), "one two");                                // one line there
	cx.simulate_keystrokes("alt-e secondary-v");
	assert_eq!(text(&view, cx), "one\ntwo");
}

// An input method: what is composed is not in the text until it is done.
#[gpui::test]
fn composed_text_arrives_when_it_is_done(cx: &mut TestAppContext) {
	let (view, cx) = open_test(cx, new_jot());
	cx.update(|window, cx| view.update(cx, |v, cx| {
		v.replace_and_mark_text_in_range(None, "に", None, window, cx);
		assert_eq!((v.jot.ed.composing.as_str(), v.jot.ed.buf.len_chars()), ("に", 0));
		assert_eq!(v.marked_text_range(window, cx), Some(0..1));
		v.replace_text_in_range(None, "日本", window, cx);
		assert!(v.jot.ed.composing.is_empty() && v.marked_text_range(window, cx).is_none());
	}));
	assert_eq!(text(&view, cx), "日本");
}

#[gpui::test]
fn the_mouse_reaches_the_text_and_the_wheel_scrolls_it(cx: &mut TestAppContext) {
	let mut jot = new_jot();
	jot.ed.load(Buffer::from_text(&"line of text\n".repeat(400)));
	let (view, cx) = open_test(cx, jot);
	cx.simulate_keystrokes("alt-c");                                       // a click takes the keyboard back
	cx.simulate_click(point(px(300.0), px(200.0)), Modifiers::none());
	let (mode, line) = view.read_with(cx, |v, _| (v.jot.mode == Mode::Edit, v.jot.ed.line_col_1based().0));
	assert!(mode && line > 5 && line < 20, "line {line}");
	let wheel = |y: f32, modifiers: Modifiers| ScrollEvent { position: point(px(300.0), px(200.0)), delta: gpui::ScrollDelta::Lines(point(0.0, y)), modifiers, ..Default::default() };
	cx.simulate_event(wheel(-3.0, Modifiers::none()));
	let (scroll, font) = view.read_with(cx, |v, _| (v.jot.ed.scroll.y, v.jot.font_px));
	assert!(scroll > 0.0);
	cx.simulate_event(wheel(1.0, crate::editor::tests::CMD));
	assert!(view.read_with(cx, |v, _| v.jot.font_px) > font);
}

#[gpui::test]
fn a_window_with_unsaved_text_stays_open(cx: &mut TestAppContext) {
	let (view, cx) = open_test(cx, new_jot());
	cx.simulate_input("x");
	assert!(!cx.simulate_close());
	assert!(!cmd(&view, cx).is_empty(), "it says why");
	cx.simulate_keystrokes("backspace");
	view.update(cx, |v, _| v.jot.dirty = false);
	assert!(cx.simulate_close());
}

#[gpui::test]
fn the_current_tab_flows_into_the_text_box(cx: &mut TestAppContext) {
	let dir = dir_with("jot_tabs_test", &[("a.txt", "a\n"), ("b.txt", "b\n")]);
	let mut j = new_jot();
	j.showtabs = true;
	j.work_dir = dir.to_string_lossy().replace('\\', "/");
	j.run(":e a.txt");
	j.run(":e b.txt");
	let (view, cx) = open_test(cx, j);
	let (closed, open) = (cx.debug_bounds("tab0").unwrap(), cx.debug_bounds("tab1").unwrap());
	assert!(open.size.height > closed.size.height);            // the current tab reaches further down
	assert_eq!(open.top(), closed.top());
	assert!(open.left() > closed.left());                      // b.txt is the second tab, and the current one
	cx.simulate_click(closed.center(), Modifiers::none());
	assert_eq!(view.read_with(cx, |v, _| v.jot.cur), 0);
	assert!(cx.debug_bounds("tab0").unwrap().size.height > cx.debug_bounds("tab1").unwrap().size.height);
	// own colors for the tabs, and "default" gives the old ones back
	view.update(cx, |v, _| {
		let j = &mut v.jot;
		j.run(":color tab 111111");
		j.run(":color tabselected 222222");
		assert_eq!((j.theme.tab, j.theme.tabselected), (Some(rgb(0x11, 0x11, 0x11)), Some(rgb(0x22, 0x22, 0x22))));
		j.run(":color tab default");
		j.run(":color modeedit 112233");
		assert_eq!(j.theme.modeedit, rgb(0x11, 0x22, 0x33));
		j.run(":color tabselected default");
		assert!(j.theme.tab.is_none() && j.theme.tabselected.is_none());
		j.run(":color font default");
		assert!(j.cmd.starts_with("E:"));
	});
}

#[gpui::test]
fn the_start_screen_shows_until_something_is_typed_or_opened(cx: &mut TestAppContext) {
	let dir = dir_with("jot_splash_test", &[]);
	let mut j = new_jot();
	j.config_dir = dir.clone();
	j.start_screen(false);
	assert!(!j.splash, "a file was given: no start screen");
	j.start_screen(true);
	assert!(j.splash && j.splash_text == DEFAULT_SPLASH);
	fs::write(dir.join(SPLASH_FILE), "my own\nscreen {version}").unwrap();   // customized
	j.start_screen(true);
	assert_eq!(j.splash_text, "my own\nscreen {version}");
	let (view, cx) = open_test(cx, j);
	assert!(cx.debug_bounds("splash").is_some());
	cx.simulate_input("x");                                             // typing ends it
	assert!(cx.debug_bounds("splash").is_none() && !view.read_with(cx, |v, _| v.jot.splash));
	view.update(cx, |v, _| {
		let j = &mut v.jot;
		j.run(":set nosplash");
		j.start_screen(true);
		assert!(!j.splash);
		j.run(":set splash");
		j.ed.load(Buffer::new());
		j.start_screen(true);
		assert!(j.splash);
	});
	run(&view, cx, ":e some_new_file.txt");                             // opening ends it, even for a file that does not exist yet
	assert!(cx.debug_bounds("splash").is_none() && !view.read_with(cx, |v, _| v.jot.splash));
}

#[gpui::test]
fn ligatures_are_on_until_they_are_turned_off(cx: &mut TestAppContext) {
	let (view, cx) = open_test(cx, new_jot());
	for (line, says, on) in [("", "ligatures", true), (":set noligatures", "noligatures", false), (":set ligatures", "ligatures", true)] {
		run(&view, cx, line);
		run(&view, cx, ":set ligatures?");
		assert_eq!(cmd(&view, cx), says);
		assert_eq!([false, true].map(|bar| view.read_with(cx, |v, _| v.jot.style(bar).ligatures)), [on, on]);
	}
	let off = editor::font_of(&DEFAULT_FONT.into(), false).features;
	assert_eq!(off.tag_value_list(), ["calt", "liga", "clig"].map(|t| (t.to_owned(), 0)));
}

#[gpui::test]
fn the_family_of_a_font_is_read_from_the_file(cx: &mut TestAppContext) {
	assert_eq!(family_of(HACK).as_deref(), Some(DEFAULT_FONT));
	assert_eq!(family_of(b"not a font"), None);
	let dir = dir_with("jot_font_test", &[("bad.ttf", "not a font")]);
	let mut j = new_jot();
	j.font_file = Some(dir.join("bad.ttf"));
	let (view, cx) = open_test(cx, j);
	assert!(cmd(&view, cx).starts_with("E:"));
	assert_eq!(view.read_with(cx, |v, _| v.jot.font_family.to_string()), DEFAULT_FONT);
}

#[gpui::test]
#[cfg(unix)]
fn a_terminal_gets_the_keys_and_jot_keeps_the_way_out(cx: &mut TestAppContext) {
	cx.executor().allow_parking();
	let (view, cx) = open_test(cx, new_jot());
	run(&view, cx, ":!stty raw -echo; echo ready; head -c 8 | tr '\\033\\027' EW; sleep 30");
	let shows = |cx: &mut VisualTestContext, what: &str| {
		let start = std::time::Instant::now();
		loop {
			let text = view.read_with(cx, |v, _| v.jot.term().unwrap().text());
			if text.contains(what) { return; }
			assert!(start.elapsed() < Duration::from_secs(10), "waited for {what:?} in {text:?}");
			std::thread::sleep(Duration::from_millis(5));
		}
	};
	shows(cx, "ready");
	cx.simulate_input("a:");
	// the keys of the modes leave a running program, whatever they are mapped to, and it does not see them
	cx.simulate_keystrokes("alt-c");
	assert!(view.read_with(cx, |v, _| v.jot.mode == Mode::Command));
	cx.simulate_keystrokes("alt-t alt-t alt-e");
	assert!(view.read_with(cx, |v, _| v.jot.mode == Mode::Edit && v.jot.term().is_none()));
	cx.simulate_keystrokes("alt-t");
	cx.simulate_keystrokes("escape ctrl-w up");                            // ctrl+w closes the buffer elsewhere
	cx.write_to_clipboard(ClipboardItem::new_string("p".to_owned()));
	cx.simulate_keystrokes("ctrl-shift-v");
	shows(cx, "a:EWE[Ap");
	assert_eq!(text(&view, cx), "");
	assert!(view.read_with(cx, |v, _| v.jot.mode == Mode::Edit && v.jot.panel.size.cols > 60 && v.jot.panel.size.rows == 12));
	view.update(cx, |v, _| {
		for (key, mode) in [("f1", "edit"), ("f3", "command"), ("ctrl+shift+down", "terminal")] {
			v.jot.host("map", key, &format!(":mode {mode}<CR>"));
		}
		v.jot.host("unmap", "alt+e", "");
	});
	cx.simulate_keystrokes("f1");
	assert!(view.read_with(cx, |v, _| v.jot.mode == Mode::Edit && v.jot.term().is_none()));
	cx.simulate_keystrokes("ctrl-shift-down f3");
	assert!(view.read_with(cx, |v, _| v.jot.mode == Mode::Command));
	cx.simulate_keystrokes("ctrl-shift-down");
	assert!(view.read_with(cx, |v, _| v.jot.mode == Mode::Edit && v.jot.term().is_some()));
	// the first step of a chord is not for the program either
	view.update(cx, |v, _| assert_eq!(v.jot.host("map", "ctrl+k x", ":set wrap<CR>"), None));
	cx.simulate_keystrokes("ctrl-k x");
	assert!(view.read_with(cx, |v, _| v.jot.wrap && v.jot.term().is_none_or(|t| !t.text().contains('x'))));
	run(&view, cx, ":mode terminal");
	view.update(cx, |v, _| v.jot.keymap.clear());
	cx.simulate_keystrokes("ctrl-g");
	cx.simulate_input("bd");
	assert_eq!(cmd(&view, cx), ":bd");
	cx.simulate_keystrokes("enter");
	assert!(view.read_with(cx, |v, _| v.jot.panel.panes.is_empty()));
}

#[gpui::test]
#[cfg(unix)]
fn the_keyboard_moves_between_the_text_and_the_panel(cx: &mut TestAppContext) {
	cx.executor().allow_parking();
	let (view, cx) = open_test(cx, new_jot());
	let focused = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.panel.focused().map(|p| p.n));
	let open = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.panel.visible().count());
	run(&view, cx, ":!sleep 30");
	run(&view, cx, ":!sleep 31");
	assert_eq!((focused(cx), open(cx)), (Some(2), 2));
	cx.simulate_keystrokes("ctrl-shift-left");
	assert_eq!(focused(cx), Some(1));
	cx.simulate_keystrokes("ctrl-shift-up");
	cx.simulate_input("text");
	assert_eq!((focused(cx), text(&view, cx).as_str()), (None, "text"));
	cx.simulate_keystrokes("ctrl-shift-down");
	assert_eq!(focused(cx), Some(1), "the one it came from");
	cx.simulate_keystrokes("ctrl-\\");                                     // also from inside a terminal
	assert_eq!((focused(cx), open(cx)), (None, 0));
	cx.simulate_keystrokes("ctrl-\\");
	assert_eq!((focused(cx), open(cx)), (Some(1), 2));
	cx.simulate_keystrokes("alt-t shift-escape");
	assert_eq!((focused(cx), open(cx)), (Some(1), 2));
	cx.simulate_keystrokes("alt-e alt-e");
	assert_eq!((focused(cx), open(cx)), (None, 2));
	cx.simulate_keystrokes("ctrl-\\ alt-t");                               // the panel is closed: it opens
	assert_eq!((focused(cx), open(cx)), (Some(1), 2));
	cx.simulate_keystrokes("alt-c");
	assert!(view.read_with(cx, |v, _| v.jot.mode == Mode::Command));
	cx.simulate_keystrokes("alt-e ctrl-g");
	assert_eq!(focused(cx), None);
	cx.simulate_input("half a comm");
	cx.simulate_keystrokes("alt-t");                                       // from the command bar
	assert!(focused(cx) == Some(1) && view.read_with(cx, |v, _| v.jot.mode == Mode::Edit && !v.jot.cmd.contains("half")));
	cx.simulate_keystrokes("ctrl-g alt-t");                                 // also when it was opened from there
	assert!(focused(cx) == Some(1) && view.read_with(cx, |v, _| v.jot.mode == Mode::Edit));
	cx.simulate_keystrokes("ctrl-tab ctrl-tab ctrl-shift-tab");
	assert_eq!(focused(cx), Some(2));
	cx.simulate_keystrokes("ctrl-tab");
	assert_eq!(focused(cx), Some(1));
}

#[gpui::test]
#[cfg(unix)]
fn the_mouse_works_in_the_panel_and_at_its_edge(cx: &mut TestAppContext) {
	cx.executor().allow_parking();
	let (view, cx) = open_test(cx, new_jot());
	let focused = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.panel.focused().map(|p| p.n));
	run(&view, cx, ":!sleep 30");
	run(&view, cx, ":!sleep 31");
	cx.simulate_keystrokes("ctrl-tab");
	assert_eq!(focused(cx), Some(1));
	// a title, the text, a terminal
	let at = cx.debug_bounds("terminal2").unwrap().center();
	cx.simulate_click(at, Modifiers::none());
	assert_eq!(focused(cx), Some(2));
	cx.simulate_click(point(px(300.0), px(60.0)), Modifiers::none());
	assert_eq!(focused(cx), None);
	cx.simulate_click(at + point(px(0.0), px(60.0)), Modifiers::none());
	assert_eq!(focused(cx), Some(2));
	// dragging the edge
	let (edge, row_h) = (cx.debug_bounds("edge").unwrap().center(), view.read_with(cx, |v, _| v.jot.panel.size.cell_h as f32));
	cx.simulate_mouse_down(edge, MouseButton::Left, Modifiers::none());
	let to = edge - point(px(0.0), px(4.0 * row_h));
	cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
	cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
	cx.run_until_parked();
	assert_eq!(view.read_with(cx, |v, _| (v.jot.panel.rows, v.jot.panel.size.rows)), (16, 16));
	assert!((cx.debug_bounds("edge").unwrap().center().y - to.y).abs() < px(1.0));
	// a terminal starts as wide as it is going to be, so nothing has to move
	run(&view, cx, ":q");
	run(&view, cx, ":!tput cols; sleep 30");
	let cols = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.term().unwrap().text().trim().parse::<i32>().ok());
	let start = std::time::Instant::now();
	while cols(cx).is_none() && start.elapsed() < Duration::from_secs(10) {
		std::thread::sleep(Duration::from_millis(5));
	}
	let whole = view.read_with(cx, |v, _| v.jot.panel.size.cols as i32);
	assert!((cols(cx).unwrap() - whole / 2).abs() <= 1, "{:?} of {whole}", cols(cx));
}

// it has the place of the text, and the keyboard when the panel does not
#[gpui::test]
#[cfg(unix)]
fn the_keyboard_moves_to_a_terminal_in_a_buffer(cx: &mut TestAppContext) {
	cx.executor().allow_parking();
	let (view, cx) = open_test(cx, new_jot());
	let focused = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.panel.focused().map(|p| p.n));
	cx.simulate_input("text");
	run(&view, cx, ":!sleep 30");
	run(&view, cx, ":term full echo $(tput cols) $(tput lines)");
	let pane = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.pane().map(|p| (p.n, p.full)));
	let n = pane(cx).unwrap().0;
	cx.simulate_keystrokes("ctrl-shift-down");
	assert!(!pane(cx).unwrap().1);
	cx.simulate_click(point(px(300.0), px(60.0)), Modifiers::none());
	assert_eq!((pane(cx), focused(cx)), (Some((n, true)), None));
	let start = std::time::Instant::now();
	while view.update(cx, |v, _| { v.jot.poll_terminals(); v.jot.term().unwrap().exit().is_none() }) && start.elapsed() < Duration::from_secs(10) {
		std::thread::sleep(Duration::from_millis(5));
	}
	let (size, said) = view.read_with(cx, |v, _| (v.jot.panel.full_size, v.jot.term().unwrap().text()));
	assert_eq!(said.trim(), format!("{} {}", size.cols, size.rows));
	cx.simulate_keystrokes("escape");
	assert_eq!(pane(cx), Some((n, true)), "Esc does not leave it");
	cx.simulate_keystrokes("alt-c alt-t");
	assert_eq!(pane(cx), Some((n, true)), "back to where the command bar was opened");
	cx.simulate_keystrokes("alt-e");
	assert_eq!((pane(cx), text(&view, cx).as_str()), (None, "text"));
	// with no terminal in the panel, alt+t goes to the one in a buffer; with no text anywhere, alt+e makes a buffer for it
	view.update(cx, |v, _| {
		let j = &mut v.jot;
		let others: Vec<usize> = j.panel.panes.iter().filter(|p| !p.full).map(|p| p.n).collect();
		others.into_iter().for_each(|n| j.panel.close(n));
	});
	cx.simulate_keystrokes("alt-t");
	assert_eq!(pane(cx), Some((n, true)));
	run(&view, cx, ":b 1");
	run(&view, cx, ":bd!");
	assert_eq!(pane(cx), Some((n, true)));
	cx.simulate_keystrokes("alt-e");
	assert_eq!((pane(cx), text(&view, cx).as_str()), (None, ""));
	cx.simulate_input("new");
	assert_eq!(text(&view, cx), "new");
}

#[gpui::test]
#[cfg(unix)]
fn a_command_that_has_ended_can_be_gone_back_to(cx: &mut TestAppContext) {
	cx.executor().allow_parking();
	let (view, cx) = open_test(cx, new_jot());
	let here = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.panel.focused().map(|p| p.term.cmd.is_some()));
	run(&view, cx, ":!echo out");
	let start = std::time::Instant::now();
	while view.update(cx, |v, _| { v.jot.poll_terminals(); v.jot.term().unwrap().exit().is_none() }) && start.elapsed() < Duration::from_secs(10) {
		std::thread::sleep(Duration::from_millis(5));
	}
	let at = cx.debug_bounds("terminal1").unwrap().center() + point(px(0.0), px(60.0));
	cx.simulate_keystrokes("escape");
	assert_eq!(here(cx), Some(true), "Esc does not leave it");
	cx.simulate_keystrokes("alt-e");
	assert_eq!(here(cx), None);
	cx.simulate_keystrokes("ctrl-shift-down");
	assert_eq!(here(cx), Some(true));
	cx.simulate_keystrokes("alt-e");
	assert_eq!(here(cx), None);
	cx.simulate_click(at, Modifiers::none());
	assert_eq!(here(cx), Some(true));
	cx.simulate_keystrokes("enter");
	assert_eq!(here(cx), Some(false), "a shell took over");
	assert!(view.read_with(cx, |v, _| v.jot.term().unwrap().text().starts_with("out\n")));
	assert_eq!(text(&view, cx), "");
}

#[gpui::test]
#[cfg(unix)]
fn a_terminal_scrolls_with_the_wheel_the_keys_and_the_bar(cx: &mut TestAppContext) {
	cx.executor().allow_parking();
	let (view, cx) = open_test(cx, new_jot());
	// a program that ends without giving the mouse back
	run(&view, cx, ":!seq 200; printf '\\033[?1003;1006h'");
	let start = std::time::Instant::now();
	while view.update(cx, |v, _| { v.jot.poll_terminals(); v.jot.term().unwrap().exit().is_none() }) && start.elapsed() < Duration::from_secs(10) {
		std::thread::sleep(Duration::from_millis(5));
	}
	let state = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.term().unwrap().history());
	let title = cx.debug_bounds("terminal1").unwrap();
	let (all, offset) = state(cx);
	assert!(all > 180 && offset == 0);
	let wheel = |y: f32| ScrollEvent { position: title.center() + point(px(0.0), px(60.0)), delta: gpui::ScrollDelta::Lines(point(0.0, y)), ..Default::default() };
	cx.simulate_event(wheel(3.0));
	assert_eq!(state(cx).1, 3);
	cx.simulate_event(wheel(-3.0));
	cx.simulate_keystrokes("shift-pageup");
	assert_eq!(state(cx).1, 12);
	// the bar: to the top, and back to the end
	let bar = |y: f32| point(title.right() - px(4.0), title.bottom() + px(y));
	let height = view.read_with(cx, |v, _| (v.jot.panel.size.rows * v.jot.panel.size.cell_h) as f32);
	cx.simulate_mouse_down(bar(height - 30.0), MouseButton::Left, Modifiers::none());
	cx.simulate_mouse_move(bar(-50.0), MouseButton::Left, Modifiers::none());
	assert_eq!(state(cx).1, all);
	cx.simulate_mouse_move(bar(height + 50.0), MouseButton::Left, Modifiers::none());
	cx.simulate_mouse_up(bar(height + 50.0), MouseButton::Left, Modifiers::none());
	assert_eq!(state(cx).1, 0);
	assert_eq!(view.read_with(cx, |v, _| v.jot.term().unwrap().selected_text()), None);
}

#[gpui::test]
fn the_boxes_of_the_status_bar_touch_the_edges_of_the_window(cx: &mut TestAppContext) {
	let (_, cx) = open_test(cx, new_jot());
	let (mode, position) = (cx.debug_bounds("mode").unwrap(), cx.debug_bounds("position").unwrap());
	assert_eq!((mode.left(), position.right()), (px(0.0), px(800.0)));
}

// a window with 400 lines: "word" is on lines 50, 200, 201 and 390, "work" on line 100
fn open_words(cx: &mut TestAppContext) -> (Entity<JotView>, &mut VisualTestContext) {
	let mut j = new_jot();
	let text: String = (1..=400).map(|i| match i { 50 | 200 | 201 | 390 => "a word\n", 100 => "work\n", _ => "line\n" }).collect();
	j.ed.load(Buffer::from_text(&text));
	open_test(cx, j)
}

// (once a search that is running has ended)
fn line(view: &Entity<JotView>, cx: &mut VisualTestContext) -> i32 {
	for _ in 0..500 {
		if view.read_with(cx, |v, _| v.jot.search_job.is_none()) { break; }
		std::thread::sleep(Duration::from_millis(1));
		view.update(cx, |_, cx| cx.notify());
		cx.run_until_parked();
	}
	view.read_with(cx, |v, _| v.jot.ed.line_col_1based().0)
}

// how far the caret's line is from the middle of the text box, in rows
fn off_center(view: &Entity<JotView>, cx: &mut VisualTestContext) -> f32 {
	view.read_with(cx, |v, _| {
		let (caret, area) = (v.jot.ed.caret_bounds, v.jot.ed.area().unwrap());
		f32::from(caret.center().y - area.center().y).abs() / f32::from(caret.size.height)
	})
}

#[gpui::test]
fn the_match_is_in_the_middle_of_the_window(cx: &mut TestAppContext) {
	let (view, cx) = open_words(cx);
	run(&view, cx, "/word");
	assert_eq!(line(&view, cx), 50);
	assert!(off_center(&view, cx) < 0.1);
	for want in [200, 201] {                                     // 201 is on the screen already
		cx.simulate_keystrokes("f3");
		assert_eq!(line(&view, cx), want);
		assert!(off_center(&view, cx) < 0.1);
	}
	run(&view, cx, ":set scrolloff 5");
	cx.simulate_keystrokes("shift-f3");
	assert!(line(&view, cx) == 200 && off_center(&view, cx) < 0.1);
	cx.simulate_keystrokes("f3 f3");
	assert!(line(&view, cx) == 390 && off_center(&view, cx) > 1.0, "no empty rows after the last line");
}

#[gpui::test]
fn incremental_search_follows_the_typing(cx: &mut TestAppContext) {
	let (view, cx) = open_words(cx);
	view.update(cx, |v, _| v.jot.ed.jump_to(20));
	cx.run_until_parked();
	let start = line(&view, cx);
	let scroll = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.ed.scroll.y);
	cx.simulate_keystrokes("alt-c");
	cx.simulate_input("/word");
	assert_eq!(line(&view, cx), start, "it is off by default");
	cx.simulate_keystrokes("escape");
	assert_eq!(cmd(&view, cx), "/word");
	cx.simulate_keystrokes("alt-e");
	run(&view, cx, ":set incsearch");
	view.update(cx, |v, cx| { v.jot.ed.scroll_by(0.0, -37.0); cx.notify(); });
	cx.run_until_parked();
	let top = scroll(cx);

	cx.simulate_keystrokes("alt-c");
	cx.simulate_input("/wor");
	assert!(line(&view, cx) == 50 && off_center(&view, cx) < 0.1);
	cx.simulate_input("k");
	assert_eq!(line(&view, cx), 100);
	cx.simulate_input("x");                                      // no match: back
	assert_eq!((line(&view, cx), scroll(cx)), (start, top));
	cx.simulate_keystrokes("backspace backspace");
	assert_eq!(line(&view, cx), 50);
	cx.simulate_input("[");                                      // not a pattern yet
	assert_eq!(line(&view, cx), start);
	cx.simulate_keystrokes("backspace escape");                  // Esc: all gone, and still in the command bar
	assert_eq!((line(&view, cx), scroll(cx), cmd(&view, cx).as_str()), (start, top, ""));
	assert!(view.read_with(cx, |v, _| v.jot.mode == Mode::Command && v.jot.inc.is_none()));
	cx.simulate_input("/word");
	cx.simulate_keystrokes("alt-e");                             // Alt+E goes back too
	assert_eq!((line(&view, cx), scroll(cx), text(&view, cx).starts_with("line\n")), (start, top, true));
	cx.simulate_keystrokes("alt-c");
	cx.simulate_input("/word");
	cx.simulate_keystrokes("enter");                             // the first match, not the one after it
	assert!(line(&view, cx) == 50 && off_center(&view, cx) < 0.1 && cmd(&view, cx) == "/word");
	cx.simulate_keystrokes("f3");
	assert_eq!(line(&view, cx), 200);
	cx.simulate_keystrokes("alt-c");
	cx.simulate_input("/nothing");
	cx.simulate_keystrokes("enter");
	assert!(line(&view, cx) == 200 && cmd(&view, cx).starts_with("E: Pattern not found"));
	cx.simulate_keystrokes("alt-c");
	cx.simulate_input("?wor");
	assert_eq!(line(&view, cx), 100);
	cx.simulate_keystrokes("home delete");                       // no search any more
	assert_eq!(line(&view, cx), 200);
	cx.simulate_keystrokes("alt-e");
}

#[gpui::test]
fn f3_steps_through_the_matches_of_a_pattern_that_is_being_typed(cx: &mut TestAppContext) {
	let (view, cx) = open_words(cx);
	run(&view, cx, ":set incsearch");
	cx.simulate_keystrokes("alt-c");
	cx.simulate_input("/wor");
	cx.simulate_keystrokes("f3 f3");
	assert_eq!((line(&view, cx), cmd(&view, cx).as_str()), (200, "/wor"));
	cx.simulate_input("d");                                      // goes on from there, and it is still a match
	assert_eq!(line(&view, cx), 200);
	cx.simulate_keystrokes("shift-f3");
	assert_eq!(line(&view, cx), 50);
	cx.simulate_keystrokes("enter");
	assert_eq!(line(&view, cx), 50);
	cx.simulate_keystrokes("alt-c");
	cx.simulate_input("?wor");
	assert_eq!(line(&view, cx), 390);                            // round the start of the file
	cx.simulate_keystrokes("f3");
	assert_eq!(line(&view, cx), 201);
	cx.simulate_input("d");
	assert_eq!(line(&view, cx), 201);
	cx.simulate_keystrokes("escape");
	assert_eq!(line(&view, cx), 50);
	// a click takes the text as it is on the screen
	cx.simulate_input("/work");
	cx.simulate_click(point(px(300.0), px(200.0)), Modifiers::none());
	let at = line(&view, cx);
	assert!(at > 85 && at < 100, "{at}");
	// another buffer: the first one is left as it was
	cx.simulate_keystrokes("alt-c");
	cx.simulate_input("/word");
	run(&view, cx, ":e other_file_that_is_not_there.txt");
	run(&view, cx, ":b 1");
	assert_eq!(line(&view, cx), at);
}

#[gpui::test]
fn incremental_search_works_in_a_large_file(cx: &mut TestAppContext) {
	let dir = dir_with("jot_inc_large", &[("a.txt", &("line\n".repeat(3000) + "word\n" + &"line\n".repeat(3000)))]);
	let mut j = new_jot();
	let buf = Buffer::open_mapped(&dir.join("a.txt")).unwrap();
	while buf.scanning() { std::thread::yield_now(); }
	j.ed.load(buf);
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":set incsearch");
	let wait = |cx: &mut VisualTestContext| {
		for _ in 0..500 {
			view.update(cx, |_, cx| cx.notify());
			cx.run_until_parked();
			if view.read_with(cx, |v, _| v.jot.search_job.is_none()) { return; }
			std::thread::sleep(Duration::from_millis(5));
		}
		panic!("the search did not end");
	};
	cx.simulate_keystrokes("alt-c");
	cx.simulate_input("/wo");
	wait(cx);
	assert_eq!((line(&view, cx), cmd(&view, cx).as_str()), (3001, "/wo"));
	cx.simulate_input("x");
	wait(cx);
	assert_eq!(line(&view, cx), 1);
	cx.simulate_keystrokes("backspace enter");                   // Enter may come before the search is done
	wait(cx);
	assert_eq!((line(&view, cx), cmd(&view, cx).as_str()), (3001, "/wo"));
}

#[gpui::test]
fn search_and_scroll_settings_are_read_and_shown(cx: &mut TestAppContext) {
	let (view, cx) = open_words(cx);
	for (set, ask, says) in [
		("", "hlcount?", "hlcount all"), ("hlcount 3", "hlcount?", "hlcount 3"), ("hlcount 0", "hlcount?", "hlcount 3"), ("hlcount all", "hlcount?", "hlcount all"),
		("", "incsearch?", "noincsearch"), ("is", "is?", "incsearch"), ("noincsearch", "is?", "noincsearch"),
		("", "scrolloff?", "scrolloff 0"), ("so 5", "so?", "scrolloff 5"), ("scrolloff x", "so?", "scrolloff 5"), ("noscrolloff", "so?", "scrolloff 0"),
	] {
		if !set.is_empty() {
			run(&view, cx, &format!(":set {set}"));
			assert_eq!(cmd(&view, cx).starts_with("E: "), set.ends_with(['0', 'x']), "{set}");
		}
		run(&view, cx, &format!(":set {ask}"));
		assert_eq!(cmd(&view, cx), says, "after {set}");
	}
	let dir = dir_with("jot_search_settings", &[("s.lua", "jot.opt.incsearch = true\njot.opt.hlcount = 4\njot.opt.scrolloff = 7\njot.opt.hlcount = 'all'\njot.opt.scrolloff = false\njot.opt.hlcount = 2")]);
	view.update(cx, |v, _| v.jot.source(&dir.join("s.lua")));
	view.read_with(cx, |v, _| assert_eq!((v.jot.inc_search, v.jot.hl_count, v.jot.scrolloff), (true, Some(2), 0), "{}", v.jot.cmd));
}

#[gpui::test]
fn indent_settings_are_read_shown_and_used(cx: &mut TestAppContext) {
	let (view, cx) = open_words(cx);
	for (set, ask, says) in [
		("", "ts?", "tabstop 4"), ("ts=8", "tabstop?", "tabstop 8"), ("tabstop 2", "ts?", "tabstop 2"), ("ts=0", "ts?", "tabstop 2"),
		("", "sw?", "shiftwidth 0"), ("sw=3", "shiftwidth?", "shiftwidth 3"), ("sts=-1", "softtabstop?", "softtabstop -1"), ("sts=x", "sts?", "softtabstop -1"),
		("", "et?", "noexpandtab"), ("et", "expandtab?", "expandtab"), ("noet", "et?", "noexpandtab"), ("ai", "autoindent?", "autoindent"),
		("ts=8 sw=4 et noai", "ts?", "tabstop 8"), ("", "sw?", "shiftwidth 4"), ("", "et?", "expandtab"), ("", "ai?", "noautoindent"),
		("ts=0 sw=2", "sw?", "shiftwidth 4"),                 // it stops at the wrong one
		("scrolloff=5", "so?", "scrolloff 5"),
	] {
		if !set.is_empty() {
			run(&view, cx, &format!(":set {set}"));
			assert_eq!(cmd(&view, cx).starts_with("E: "), set.starts_with("ts=0") || set.ends_with('x'), "{set}");
		}
		run(&view, cx, &format!(":set {ask}"));
		assert_eq!(cmd(&view, cx), says, "after {set}");
	}
	let dir = dir_with("jot_indent_settings", &[("s.lua", "jot.opt.tabstop = 4\njot.opt.sw = 2\njot.opt.softtabstop = -1\njot.opt.expandtab = false\njot.opt.et = jot.opt.tabstop == 4 and not jot.opt.expandtab")]);
	view.update(cx, |v, _| v.jot.source(&dir.join("s.lua")));
	view.read_with(cx, |v, _| assert!(v.jot.indent == crate::editor::Indent { tabstop: 4, shiftwidth: 2, softtabstop: -1, expandtab: true }, "{}", v.jot.cmd));
	run(&view, cx, ":1");
	let before = text(&view, cx);
	cx.simulate_keystrokes("alt-e tab");
	assert_eq!(text(&view, cx), format!("  {before}"));
}

#[gpui::test]
fn a_folder_is_browsed_with_the_keys_and_the_mouse(cx: &mut TestAppContext) {
	let dir = dir_with("jot_folder_view_test", &[("one.txt", "1"), ("two.txt", "2")]);
	fs::create_dir_all(dir.join("sub")).unwrap();
	let mut j = new_jot();
	j.work_dir = dir.to_string_lossy().replace('\\', "/");
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":e .");
	let name = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.doc_name(v.jot.cur));
	let list = text(&view, cx);
	cx.simulate_input("x");
	cx.simulate_keystrokes("delete tab ctrl-x");
	assert_eq!((text(&view, cx), view.read_with(cx, |v, _| v.jot.any_dirty())), (list, false));     // it cannot be edited
	cx.simulate_keystrokes("enter");
	assert_eq!(name(cx), "sub/");
	cx.simulate_keystrokes("backspace");
	assert_eq!(name(cx), "jot_folder_view_test/");
	cx.simulate_keystrokes("enter -");
	assert_eq!(name(cx), "jot_folder_view_test/");
	cx.simulate_keystrokes("down enter");
	assert_eq!((name(cx).as_str(), text(&view, cx).as_str()), ("one.txt", "1"));
	cx.simulate_keystrokes("enter backspace -");                 // in a file they are ordinary keys
	assert_eq!(text(&view, cx), "-1");
	run(&view, cx, ":bd!");
	assert_ne!(name(cx), "jot_folder_view_test/");               // the list was closed when the file opened

	// a double click on a name opens it, below the list it does nothing
	run(&view, cx, ":e .");
	cx.simulate_keystrokes("down");
	let row = view.read_with(cx, |v, _| v.jot.ed.caret_bounds);
	let double = |cx: &mut VisualTestContext, at: Point<Pixels>| for click_count in [1, 2] {
		cx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::none(), click_count, first_mouse: false });
		cx.simulate_event(MouseUpEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::none(), click_count });
	};
	double(cx, point(row.center().x, px(400.0)));
	assert_eq!(name(cx), "jot_folder_view_test/");
	double(cx, point(row.center().x, row.center().y + row.size.height));
	assert_eq!((name(cx).as_str(), text(&view, cx).as_str()), ("two.txt", "2"));
}

#[gpui::test]
fn the_list_of_a_folder_closes_when_it_is_left(cx: &mut TestAppContext) {
	let dir = dir_with("jot_folder_left_test", &[("one.txt", "1"), ("two.txt", "2"), ("three.txt", "3")]);
	let mut j = new_jot();
	j.work_dir = dir.to_string_lossy().replace('\\', "/");
	let (view, cx) = open_test(cx, j);
	let names = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| {
		(v.jot.doc_name(v.jot.cur), (0..v.jot.docs.len()).map(|i| v.jot.doc_name(i)).collect::<Vec<_>>().join(" "))
	});
	let is = |cx: &mut VisualTestContext, cur: &str, all: &str| assert_eq!(names(cx), (cur.to_owned(), all.to_owned()));
	let list = "jot_folder_left_test/";
	run(&view, cx, ":e one.txt");
	run(&view, cx, ":e two.txt");
	run(&view, cx, ":b 1");

	// Esc goes back to the buffer it was opened from, also from another folder and after giving up a question
	run(&view, cx, ":e .");
	cx.simulate_keystrokes("backspace enter");
	run(&view, cx, ":e .");
	cx.simulate_input("%");
	cx.simulate_keystrokes("escape");
	is(cx, list, &format!("one.txt two.txt {list}"));
	cx.simulate_keystrokes("escape");
	is(cx, "one.txt", "one.txt two.txt");

	// another buffer, which stays open itself
	run(&view, cx, ":e .");
	run(&view, cx, ":bn");
	is(cx, "one.txt", "one.txt two.txt");
	assert!(cmd(&view, cx).ends_with("1/2"), "{}", cmd(&view, cx));
	run(&view, cx, ":e .");
	run(&view, cx, ":e three.txt");
	is(cx, "three.txt", "one.txt two.txt three.txt");

	// the only buffer: an empty one is left, and Jot stays open
	run(&view, cx, ":bd");
	run(&view, cx, ":bd");
	run(&view, cx, ":bd");
	run(&view, cx, ":e .");
	is(cx, list, list);
	cx.simulate_keystrokes("escape");
	assert_eq!((names(cx).1.contains('/'), text(&view, cx).as_str(), view.read_with(cx, |v, _| (v.jot.docs.len(), v.jot.close))), (false, "", (1, false)));
}

#[gpui::test]
fn files_are_created_renamed_and_deleted_in_a_folder(cx: &mut TestAppContext) {
	let dir = dir_with("jot_folder_keys_test", &[("one.txt", "1"), ("two.txt", "2")]);
	let mut j = new_jot();
	j.work_dir = dir.to_string_lossy().replace('\\', "/");
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":e .");
	let entry = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.ed.buf.line_text(v.jot.ed.buf.line_col(v.jot.ed.caret).0).into_owned());
	let press = |cx: &mut VisualTestContext, key: &str, answer: &str, end: &str| {
		cx.simulate_input(key);
		assert!(view.read_with(cx, |v, _| v.jot.question().is_some()), "{key}");
		cx.simulate_input(answer);
		cx.simulate_keystrokes(end);
		cx.run_until_parked();
	};
	press(cx, "%", "new.txt", "enter");
	assert_eq!((text(&view, cx).as_str(), entry(cx).as_str(), cmd(&view, cx).as_str()), ("../\nnew.txt\none.txt\ntwo.txt\n", "new.txt", "created new.txt"));
	press(cx, "d", "sub", "enter");
	assert_eq!((text(&view, cx).as_str(), entry(cx).as_str()), ("../\nsub/\nnew.txt\none.txt\ntwo.txt\n", "sub/"));
	press(cx, "R", "2", "enter");                          // the old name is there to edit
	assert_eq!((entry(cx).as_str(), dir.join("sub2").is_dir()), ("sub2/", true));
	press(cx, "%", "sub2/deep/x.txt", "enter");
	assert_eq!((entry(cx).as_str(), dir.join("sub2/deep/x.txt").is_file()), ("sub2/", true));
	press(cx, "%", "one.txt", "enter");
	assert!(cmd(&view, cx).starts_with("E: ") && cmd(&view, cx).ends_with("exists already"), "{}", cmd(&view, cx));
	assert_eq!((entry(cx).as_str(), fs::read_to_string(dir.join("one.txt")).unwrap().as_str()), ("sub2/", "1"));

	// only y deletes
	for (answer, end) in [("", "enter"), ("n", "enter"), ("yellow", "enter"), ("y", "escape")] {
		press(cx, "D", answer, end);
		assert!(dir.join("sub2/deep/x.txt").exists(), "{answer} {end}");
	}
	press(cx, "D", "y", "enter");
	assert_eq!((dir.join("sub2").exists(), entry(cx).as_str()), (false, "new.txt"));
	view.update(cx, |v, _| v.jot.ed.goto_line(4));         // the last one: the caret goes to the one before it
	press(cx, "D", "y", "enter");
	assert_eq!((text(&view, cx).as_str(), entry(cx).as_str()), ("../\nnew.txt\none.txt\n", "one.txt"));
	// the folder above is not an entry of this one
	view.update(cx, |v, _| v.jot.ed.goto_line(1));
	cx.simulate_input("RD");
	assert!(view.read_with(cx, |v, _| v.jot.question().is_none()));
	assert_eq!(text(&view, cx), "../\nnew.txt\none.txt\n");
}

#[gpui::test]
fn a_plugin_asks_in_the_command_bar(cx: &mut TestAppContext) {
	let mut j = new_jot();
	crate::config::run(&j.lua.clone(), "t.lua", "jot.map('f7', function() jot.print('hi ' .. tostring(jot.ask('Name: ', 'J'))) end) jot.command('bye', function() jot.sleep(0) jot.cmd('q!') end)", &mut |what, a, b| j.host(what, a, b)).unwrap();
	j.config_dir = dir_with("jot_ask_view", &[("some.txt", "")]);
	let (view, cx) = open_test(cx, j);
	cx.simulate_input("text");
	let bar = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.bar.area().unwrap());
	let before = bar(cx);
	cx.simulate_keystrokes("f7");
	cx.run_until_parked();
	let after = bar(cx);                                   // the question stands to the left of the answer, on the same line
	assert!(after.origin.x > before.origin.x + px(20.0) && after.right() == before.right(), "{before:?} {after:?}");
	assert_eq!((after.origin.y, after.size.height), (before.origin.y, before.size.height));
	cx.simulate_input("e /x");
	cx.simulate_keystrokes("tab up down");                 // nothing to complete (it does not say with what) or recall in an answer
	assert_eq!((cmd(&view, cx).as_str(), text(&view, cx).as_str()), ("Je /x", "text"));
	assert!(view.read_with(cx, |v, _| v.jot.question() == Some("Name: ") && v.jot.preview_re.is_none()));
	cx.simulate_keystrokes("enter");
	assert_eq!(cmd(&view, cx), "hi Je /x");
	cx.simulate_keystrokes("f7 escape");
	assert_eq!(cmd(&view, cx), "hi nil");
	cx.simulate_keystrokes("f7");
	cx.simulate_click(point(px(200.0), px(200.0)), Default::default());      // a click in the text gives it up
	assert_eq!(cmd(&view, cx), "hi nil");
	cx.simulate_input("s");
	assert!(text(&view, cx).contains('s') && view.read_with(cx, |v, _| v.jot.question().is_none()));
	run(&view, cx, ":bye");
	cx.executor().advance_clock(Duration::from_millis(50));
	cx.run_until_parked();
	assert!(view.read_with(cx, |v, _| v.jot.close));
}

#[gpui::test]
fn the_list_completes_an_answer_and_a_command_of_a_plugin(cx: &mut TestAppContext) {
	let mut j = new_jot();
	let code = "local how = { complete = { 'one-a', 'One b', 'two' }, popup = true } jot.map('f7', function() jot.print(jot.ask('Name: ', '', how)) end) jot.command('say', function(arg) jot.print('said ' .. arg) end, how)";
	crate::config::run(&j.lua.clone(), "t.lua", code, &mut |what, a, b| j.host(what, a, b)).unwrap();
	j.config_dir = dir_with("jot_ask_tab", &[("some.txt", "")]);
	let (view, cx) = open_test(cx, j);
	let open = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.bar.completing());
	cx.simulate_keystrokes("f7");
	cx.simulate_input("o");
	assert!(!open(cx), "not before Tab");
	cx.simulate_keystrokes("tab");
	assert!(open(cx) && cmd(&view, cx) == "o" && view.read_with(cx, |v, _| !v.jot.show_hits));
	cx.simulate_input("ne ");                              // typing narrows it, also with what is not a letter
	assert!(open(cx));
	cx.simulate_keystrokes("backspace down enter");
	assert_eq!((cmd(&view, cx).as_str(), open(cx)), ("One b", false));
	assert!(view.read_with(cx, |v, _| v.jot.question().is_some()), "Enter took the entry, not the answer");
	cx.simulate_keystrokes("enter");
	assert_eq!(cmd(&view, cx), "One b");
	// Esc closes the list first, then the question
	cx.simulate_keystrokes("f7 ctrl-space escape");
	assert!(!open(cx) && view.read_with(cx, |v, _| v.jot.question().is_some()));
	cx.simulate_input("T");
	cx.simulate_keystrokes("tab");
	assert_eq!((cmd(&view, cx).as_str(), open(cx)), ("two", false), "the only one is filled in at once");
	cx.simulate_keystrokes("tab escape");
	assert!(view.read_with(cx, |v, _| v.jot.question().is_none()));
	view.update(cx, |v, _| { v.jot.set_mode(Mode::Command); v.jot.cmd = ":say x o".to_owned(); });
	cx.run_until_parked();
	cx.simulate_keystrokes("tab");
	assert!(open(cx));
	cx.simulate_keystrokes("tab enter");
	assert_eq!(cmd(&view, cx), "said x one-a");
}

#[gpui::test]
fn the_status_bar_completes_an_answer_of_a_plugin(cx: &mut TestAppContext) {
	let mut j = new_jot();
	let code = "jot.map('f7', function() jot.print(jot.ask('Name: ', '', { complete = { 'one', 'Only', 'two' } })) end) jot.map('f8', function() jot.ask('Path: ', 'e so') end) jot.map('f6', function() jot.ask('Dir: ', 'fo', { complete = 'dir' }) end)";
	crate::config::run(&j.lua.clone(), "t.lua", code, &mut |what, a, b| j.host(what, a, b)).unwrap();
	j.config_dir = dir_with("jot_ask_status", &[("some.txt", "")]);
	fs::create_dir_all(j.config_dir.join("folder/sub")).unwrap();
	fs::create_dir_all(j.config_dir.join("folder/two")).unwrap();
	j.work_dir = j.config_dir.to_string_lossy().into_owned();
	let (view, cx) = open_test(cx, j);
	let shown = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| (v.jot.show_hits, v.jot.hits.len(), v.bar.completing()));
	cx.simulate_keystrokes("f7");
	cx.simulate_input("o");
	cx.simulate_keystrokes("tab tab");
	assert_eq!((cmd(&view, cx).as_str(), shown(cx)), ("Only", (true, 2, false)));
	cx.simulate_keystrokes("shift-tab");
	assert_eq!(cmd(&view, cx), "one");
	cx.simulate_keystrokes("backspace backspace backspace");
	assert_eq!(shown(cx), (false, 0, false));
	cx.simulate_input("t");
	cx.simulate_keystrokes("tab enter");
	assert_eq!(cmd(&view, cx), "two");
	cx.simulate_keystrokes("f8 tab");                      // an answer is not a command
	assert_eq!((cmd(&view, cx).as_str(), shown(cx)), ("e so", (false, 0, false)));
	cx.simulate_keystrokes("escape f6 tab");               // the only folder: the next Tab goes on inside of it
	assert_eq!((cmd(&view, cx).as_str(), shown(cx)), ("folder/", (true, 2, false)));
	cx.simulate_keystrokes("tab");
	assert_eq!(cmd(&view, cx), "folder/sub/");
}

// Jot with one plugin
fn jot_with_plugin(name: &str, code: &str, files: &[(&str, &str)]) -> Jot {
	let mut all = vec![("settings.lua", "jot.plugin('p')"), ("plugins/p/init.lua", code)];
	all.extend(files);
	let dir = std::env::temp_dir().join(name);
	let _ = fs::remove_dir_all(&dir);
	for (f, t) in all {
		fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
		fs::write(dir.join(f), t).unwrap();
	}
	let mut j = new_jot();
	j.work_dir = dir.to_string_lossy().replace('\\', "/");
	j.config_dir = dir;
	j.load_config();
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
	j
}

fn windows(view: &Entity<JotView>, cx: &mut VisualTestContext) -> Vec<(u64, String, Option<usize>)> {
	view.read_with(cx, |v, _| v.jot.plugins.windows.list.iter().map(|w| (w.id, w.text(), w.selected)).collect())
}

// where a line of a window is
fn in_window(view: &Entity<JotView>, cx: &mut VisualTestContext, id: u64, row: f32) -> Point<Pixels> {
	view.read_with(cx, |v, _| {
		let a = v.jot.plugins.windows.list.iter().find(|w| w.id == id).unwrap().ed.area().unwrap();
		let h = v.jot.plugins.windows.list.iter().find(|w| w.id == id).unwrap().ed.caret_bounds.size.height;
		point(a.left() + px(12.0), a.top() + h * (row + 0.5))
	})
}

const MENU: &str = "
		jot.command('menu', function()
			local w = jot.window({ cols = 20, rows = 3, title = 'Menu' })
			local said, at = {}, 1
			while true do
				w:set({ 'one', 'two', 'three', 'čtyři', 'five' })
				w:select(at)
				w:color(4, 1, 2, '#ff0000')
				w:color(4, 2, 99, 'keyword')
				w:color(99, 1, nil, 'link')
				local ev = jot.wait(w)
				assert(ev.outside or ev.size or ev.window == w)
				for _, k in ipairs({ 'key', 'click', 'hover', 'wheel', 'size', 'outside' }) do
					if ev[k] then said[#said + 1] = k .. ' ' .. tostring(ev[k]) .. (ev.line and ':' .. ev.line or '') end
				end
				if ev.key == 'down' then at = at + 1 end
				if ev.key == 'x' then jot.sleep(0.2) end
				if ev.key == 'enter' then break end
			end
			jot.print(table.concat(said, ', '))
		end)
		jot.command('early', function() jot.window({}) end)
		jot.command('fails', function() local w = jot.window({}) w:color(1, 1, 1, 'nocolor') end)
		jot.command('late', function() local w = jot.window({ cols = 500, rows = 500, x = -4 }) jot.print(w.cols, w.rows, jot.size().cols) w:close() w:close() w:set('') end)";

#[gpui::test]
fn a_plugin_draws_a_menu_that_has_the_keyboard_and_the_mouse(cx: &mut TestAppContext) {
	let j = jot_with_plugin("jot_window_menu", MENU, &[]);
	let (view, cx) = open_test(cx, j);
	cx.simulate_input("text");
	run(&view, cx, ":menu");
	let id = windows(&view, cx)[0].0;
	cx.simulate_keystrokes("down down down j shift-tab ctrl-k");
	assert_eq!(windows(&view, cx)[0].2, Some(3));
	assert!(view.read_with(cx, |v, _| v.jot.plugins.windows.list[0].ed.scroll.y) > 0.0);        // three rows: it had to scroll
	cx.simulate_input("J ");
	let p = in_window(&view, cx, id, 0.0);
	cx.simulate_mouse_move(p, None, Modifiers::none());
	cx.simulate_mouse_move(point(p.x + px(3.0), p.y), None, Modifiers::none());                 // the same line: nothing new
	cx.simulate_click(p, Modifiers::none());
	cx.simulate_event(ScrollEvent { position: p, delta: gpui::ScrollDelta::Lines(point(0.0, 1.0)), ..Default::default() });
	cx.simulate_click(point(px(5.0), px(300.0)), Modifiers::none());
	cx.simulate_resize(size(px(700.0), px(500.0)));
	cx.simulate_keystrokes("x");
	cx.simulate_input("ab");                                             // while it sleeps: kept
	cx.simulate_keystrokes("enter");
	cx.executor().advance_clock(Duration::from_millis(300));
	std::thread::sleep(Duration::from_millis(250));
	view.update(cx, |_, cx| cx.notify());
	cx.run_until_parked();
	assert_eq!(cmd(&view, cx), "key down, key down, key down, key j, key shift+tab, key ctrl+k, key J, key space, hover true:2, click 1:2, wheel -1, outside true, size true, key x, key a, key b, key enter");
	assert!(windows(&view, cx).is_empty());
	assert_eq!(text(&view, cx), "text");
	cx.simulate_input("!");                                              // the keyboard is back
	assert_eq!(text(&view, cx), "text!");

	// Shift+Esc, also while the plugin does something else; an error; a call that ends
	run(&view, cx, ":menu");
	cx.simulate_keystrokes("x shift-escape");
	assert!(windows(&view, cx).is_empty() && view.read_with(cx, |v, _| v.jot.window_keyboard().is_none()));
	cx.simulate_input("?");
	assert_eq!(text(&view, cx), "text!?");
	run(&view, cx, ":early");
	assert!(windows(&view, cx).is_empty());
	run(&view, cx, ":fails");
	assert_eq!((cmd(&view, cx).as_str(), windows(&view, cx).len()), ("E: p/init.lua:23: 'nocolor' is not a color: a name of jot.color, or \"#282a36\"", 0));
	run(&view, cx, ":late");
	assert_eq!(cmd(&view, cx), "E: p/init.lua:24: this window is closed");
}

const BOXES: &str = "
		local function show(w) jot.wait(w) end
		jot.command('box', function()
			local w = jot.window({ x = 5, y = 2, cols = 20, rows = 5, gap = 1, margin = 2, padding = { 1, 3 } })
			w:set({ 'one', 'two' })
			w:put(3, 'right', 'Čabc', 'keyword')
			w:put(3, 2, 'x')
			w:put(1, 'center', 'mid')
			w:put(2, 2, { 'WO', 'y' })
			w:select(2)
			local ev = jot.wait(w)
			w:move({ padding = 0 })
			local at = ev.line
			ev = jot.wait(w)
			jot.print(at, ev.line, w:text():gsub('\\n', '|'))
		end)
		jot.command('big', function()
			local w = jot.window({ cols = 999, rows = 999, margin = 3 })
			local v = jot.window({ cols = 999, rows = 999, margin = 5000, padding = { left = 2 } })
			local s = jot.size()
			jot.print(s.cols - w.cols, s.rows - w.rows, s.cols - v.cols, s.rows - v.rows)
		end)
		jot.command('colors', function()
			local w = jot.window({})
			w:set('abcdef')
			w:color(1, 1, 6, 'keyword')
			w:put(1, 3, 'Č', 'link')
			jot.wait(w)
		end)
		jot.command('bad', function() jot.window({}):put(1, 'left', 'x') end)
		jot.command('bad2', function() jot.window({ margin = 'x' }) end)
		jot.command('bad3', function() jot.window({}):put(1, 1, 'x', 'nocolor') end)";

#[gpui::test]
fn a_window_has_margins_padding_and_places_for_its_content(cx: &mut TestAppContext) {
	let j = jot_with_plugin("jot_window_box", BOXES, &[]);
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":box");
	let (id, text, selected) = windows(&view, cx)[0].clone();
	assert_eq!((text.as_str(), selected), ("one     mid\ntWO\n yx             Čabc".replace("yx", "y ").as_str(), Some(2)));
	let place = |view: &Entity<JotView>, cx: &mut VisualTestContext| view.read_with(cx, |v, _| {
		let p = v.jot.plugins.place(&v.jot.plugins.windows.list[0]);
		(p.x, p.y, p.cols, p.rows, p.padding)
	});
	assert_eq!(place(&view, cx), (10, 5, 20, 5, [1, 3, 1, 3]));          // 5 + 2 + 3, 2 + 2 + 1
	let p = in_window(&view, cx, id, 2.0);
	cx.simulate_click(p, Modifiers::none());
	assert_eq!(place(&view, cx), (7, 4, 20, 5, [0; 4]));
	let p = in_window(&view, cx, id, 1.0);                               // a gap is no line
	cx.simulate_click(p, Modifiers::none());
	assert!(cmd(&view, cx).starts_with("2 nil one     mid|tWO| y "), "{}", cmd(&view, cx));
	run(&view, cx, ":big");
	assert_eq!(cmd(&view, cx), "8 8 4 2");
	run(&view, cx, ":colors");
	view.read_with(cx, |v, _| {
		let c: Vec<_> = v.jot.plugins.windows.list[0].ed.colors.iter().map(|c| (c.0, c.1, c.2)).collect();
		assert_eq!(c, [(0, 0, 2), (0, 4, 7), (0, 2, 4)]);
	});
	cx.simulate_keystrokes("shift-escape");
	for (c, want) in [("bad", "usage: w:put"), ("bad2", "usage: jot.window"), ("bad3", "'nocolor' is not a color")] {
		run(&view, cx, &format!(":{c}"));
		assert!(cmd(&view, cx).starts_with("E: p/init.lua:") && cmd(&view, cx).contains(want), "{}", cmd(&view, cx));
	}
}

#[gpui::test]
fn a_window_has_a_border_and_colors_of_its_own(cx: &mut TestAppContext) {
	use crate::plugins::windows::Border;
	let j = jot_with_plugin("jot_window_look", "
		jot.color.windowborder = '#0000ff'
		jot.command('plain', function() jot.wait(jot.window({ x = 0, y = 0, cols = 999 })) end)
		jot.command('own', function()
			local w = jot.window({ x = 0, y = 0, cols = 999, border = 'none', title = 'T', title_pos = 'center', colors = { background = '#111111', border = '#ff0000', selected = 'link' } })
			jot.wait(w)
			w:move({ border = 'double', colors = { border = 'default', font = '#00ff00' } })
			jot.wait(w)
		end)
		jot.command('bad1', function() jot.window({ border = 'wavy' }) end)
		jot.command('bad2', function() jot.window({ colors = { text = '#ff0000' } }) end)
		jot.command('bad3', function() jot.window({ colors = { font = 'nocolor' } }) end)
		jot.command('bad4', function() jot.window({ title_pos = 'top' }) end)
		jot.command('left', function() pcall(jot.window, { border = 'wavy' }) jot.wait(jot.window({})) end)", &[]);
	let (view, cx) = open_test(cx, j);
	let hex = |s: &str| crate::parse_hex(s).unwrap();
	// the border, its room at the left, and the colors
	let look = |view: &Entity<JotView>, cx: &mut VisualTestContext| view.read_with(cx, |v, _| {
		let (p, w) = (&v.jot.plugins, &v.jot.plugins.windows.list[0]);
		(p.border(w), p.place(w).x, v.jot.theme.window_colors(&w.colors))
	});
	run(&view, cx, ":plain");
	let t = view.read_with(cx, |v, _| (v.jot.theme.background, v.jot.theme.font, v.jot.theme.selection));
	let (border, x, c) = look(&view, cx);
	assert_eq!((border, x, c[0], c[1], c[2], c[4]), (Border::Rounded, 1, t.0, t.1, hex("#0000ff"), t.2));
	cx.simulate_keystrokes("x");
	run(&view, cx, ":set winborder single");
	run(&view, cx, ":plain");
	assert_eq!(look(&view, cx).0, Border::Single);
	cx.simulate_keystrokes("x");

	run(&view, cx, ":own");
	let (border, x, c) = look(&view, cx);
	assert_eq!((border, x, c[0], c[2], c[4]), (Border::None, 0, hex("#111111"), hex("#ff0000"), hex("#0088ff")));
	let all = view.read_with(cx, |v, _| (v.jot.plugins.place(&v.jot.plugins.windows.list[0]).cols, v.jot.plugins.size().0));
	assert_eq!(all.0, all.1);
	cx.simulate_keystrokes("x");
	let (border, x, c) = look(&view, cx);
	assert_eq!((border, x, c[0], c[1], c[2]), (Border::Double, 1, hex("#111111"), hex("#00ff00"), hex("#0000ff")));
	cx.simulate_keystrokes("x");
	for (c, want) in [("bad1", "'wavy' is not a border"), ("bad2", "no color 'text'"), ("bad3", "'nocolor' is not a color"), ("bad4", "title_pos can be")] {
		run(&view, cx, &format!(":{c}"));
		assert!(cmd(&view, cx).starts_with("E: p/init.lua:") && cmd(&view, cx).contains(want), "{}", cmd(&view, cx));
	}
	run(&view, cx, ":left");
	assert_eq!(windows(&view, cx).len(), 1);                             // the wrong one is not left behind
	cx.simulate_keystrokes("x");
	run(&view, cx, ":set winborder x");
	assert!(cmd(&view, cx).starts_with("E:"));
	run(&view, cx, ":color windowborder default");
	assert!(view.read_with(cx, |v, _| v.jot.theme.window == [None; 5]));
}

#[gpui::test]
fn a_window_has_a_footer(cx: &mut TestAppContext) {
	let j = jot_with_plugin("jot_window_footer", "
		jot.command('foot', function()
			local w = jot.window({ x = 5, y = 5, cols = 40, rows = 3, title = 'T', footer = 'Esc:\\nclose', footer_pos = 'right' })
			jot.wait(w)
			w:move({ border = 'solid', footer = 'other', footer_pos = 'left' })
			jot.wait(w)
			w:move({ x = 6 })
			jot.wait(w)
			w:move({ footer = '' })
			jot.wait(w)
			w:move({ footer = 'x', border = 'none' })
			jot.wait(w)
		end)
		jot.command('bad1', function() jot.window({ footer_pos = 'top' }) end)
		jot.command('bad2', function() jot.window({ footer = 3 }) end)", &[]);
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":foot");
	let id = view.read_with(cx, |v, _| v.jot.plugins.windows.list[0].id);
	let name = |s: &str| -> &'static str { format!("{s}{id}").leak() };
	let (title, footer, text) = (name("title"), name("footer"), name("window"));
	let of = |view: &Entity<JotView>, cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.plugins.windows.list[0].footer.clone());
	assert_eq!(of(&view, cx), "Esc: close");
	// as far below the text as the title is above it, at the other end
	let (t, f, w) = (cx.debug_bounds(title).unwrap(), cx.debug_bounds(footer).unwrap(), cx.debug_bounds(text).unwrap());
	let near = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs() < 1.5;
	assert!(near(f.top() - w.bottom(), w.top() - t.bottom()) && f.top() >= w.bottom() - px(1.0), "{t:?} {f:?} {w:?}");
	assert!(near(f.right(), w.right()) && f.left() > t.right(), "{t:?} {f:?} {w:?}");
	cx.simulate_keystrokes("x");
	let (f, w) = (cx.debug_bounds(footer).unwrap(), cx.debug_bounds(text).unwrap());
	assert!(near(f.top(), w.bottom()) && f.left() < w.center().x, "{f:?} {w:?}");
	cx.simulate_keystrokes("x");
	assert_eq!(of(&view, cx), "other");                                  // it stays when it is left out
	cx.simulate_keystrokes("x");
	assert!(cx.debug_bounds(footer).is_none() && cx.debug_bounds(title).is_some());
	cx.simulate_keystrokes("x");
	assert!(cx.debug_bounds(footer).is_none());                          // no frame, no line for it
	cx.simulate_keystrokes("x");
	for (c, want) in [("bad1", "footer_pos can be"), ("bad2", "usage: jot.window")] {
		run(&view, cx, &format!(":{c}"));
		assert!(cmd(&view, cx).starts_with("E: p/init.lua:") && cmd(&view, cx).contains(want), "{}", cmd(&view, cx));
	}
}

#[gpui::test]
fn a_window_in_percent_follows_the_size_of_jot(cx: &mut TestAppContext) {
	let j = jot_with_plugin("jot_window_percent", "
		sizes = {}
		jot.on('resize', function(s) sizes[#sizes + 1] = s.cols == jot.size().cols and s.rows == jot.size().rows end)
		jot.command('sizes', function() jot.print(#sizes, sizes[1]) end)
		jot.command('halves', function()
			local all = { x = '0%', y = '0%', cols = '50%', rows = '100%', padding = { 0, 1 } }
			local left = jot.window(all)
			all.x = '50%'
			local right = jot.window(all)
			local inner = jot.window({ parent = right, cols = '100%', rows = '33.3%', border = 'none' })
			local fixed = jot.window({ x = 1, y = 1, cols = 5, rows = 2 })
			local side = jot.window({ side = 'left', cols = '25%' })
			local line = jot.window({ cols = '50%', rows = '50%', input = '' })
			while true do
				local ev = jot.wait(left)
				if ev.key then left:move({ cols = 7 }) end
			end
		end)
		jot.command('bad1', function() jot.window({ cols = '50' }) end)
		jot.command('bad2', function() jot.window({ x = '-5%' }) end)", &[]);
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":sizes");
	assert_eq!(cmd(&view, cx), "1 true");                                 // what open_test does; the size of the first frame is no new one
	run(&view, cx, ":halves");
	let check = |view: &Entity<JotView>, cx: &mut VisualTestContext| view.read_with(cx, |v, _| {
		let p = &v.jot.plugins;
		let (cols, rows) = p.size();
		let [l, r, i, f, s, line]: [_; 6] = std::array::from_fn(|n| p.place(&p.windows.list[n]));
		// the frame and a column of padding on each side
		assert_eq!((l.x, l.y, l.cols, l.rows), (2, 1, cols / 2 - 4, rows - 2));
		assert_eq!((r.x, r.x + r.cols + 2, r.rows), (cols / 2 + 2, cols, rows - 2));       // they touch, and nothing is left at the right
		assert_eq!((i.x, i.cols, i.rows), (r.x, r.cols, (r.rows as f64 * 0.333) as usize));
		assert_eq!((f.x, f.y, f.cols, f.rows), (1, 1, 5, 2));
		assert_eq!((s.cols, line.cols, line.rows), (cols / 4 - 2, cols / 2 - 2, 1));
		(cols, rows)
	});
	let before = check(&view, cx);
	cx.simulate_resize(size(px(1111.0), px(777.0)));
	assert_ne!(check(&view, cx), before);
	cx.simulate_resize(size(px(533.0), px(400.0)));
	cx.run_until_parked();
	check(&view, cx);
	cx.simulate_keystrokes("x");
	assert_eq!(view.read_with(cx, |v, _| v.jot.plugins.place(&v.jot.plugins.windows.list[0]).cols), 7);      // a number stays
	cx.simulate_keystrokes("shift-escape");
	run(&view, cx, ":sizes");
	assert_eq!(cmd(&view, cx), "3 true");
	for c in ["bad1", "bad2"] {
		run(&view, cx, &format!(":{c}"));
		assert!(cmd(&view, cx).starts_with("E: p/init.lua:") && cmd(&view, cx).contains("usage: jot.window"), "{}", cmd(&view, cx));
	}
}

#[gpui::test]
fn a_title_and_a_footer_have_their_own_size(cx: &mut TestAppContext) {
	let j = jot_with_plugin("jot_title_size", "
		jot.command('sized', function()
			local long = ('0123456789'):rep(6)
			local w = jot.window({ x = 0, y = 0, cols = '100%', rows = 3, title = 'Title', title_size = '200%', footer = long, footer_size = 'fit' })
			jot.wait(w)
			w:move({ cols = 40 })
			jot.wait(w)
			w:move({ cols = 10, title_size = '50%' })
			jot.wait(w)
			w:move({ rows = 999, title_size = '200%', footer_size = '200%', border = 'solid' })
			jot.wait(w)
		end)
		jot.command('bad1', function() jot.window({ title = 'x', title_size = 12 }) end)
		jot.command('bad2', function() jot.window({ footer_size = '300%' }) end)", &[]);
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":sized");
	let id = view.read_with(cx, |v, _| v.jot.plugins.windows.list[0].id);
	let name = |s: &str| -> &'static str { format!("{s}{id}").leak() };
	let (title, footer, text) = (name("title"), name("footer"), name("window"));
	let [t, f, w] = [title, footer, text].map(|n| cx.debug_bounds(n).unwrap());
	let row = f.size.height;
	let full = f.size.width;
	// twice as high, in Jot, and not over the text
	assert!((t.size.height - row * 2.0).abs() < px(1.0) && t.top() >= px(-1.0) && t.bottom() <= w.top() + px(1.0), "{t:?} {f:?} {w:?}");
	cx.simulate_keystrokes("x");
	let [_, f, w] = [title, footer, text].map(|n| cx.debug_bounds(n).unwrap());
	assert!(f.size.width < full * 0.75 && f.size.width > full * 0.6 && f.right() <= w.right(), "{f:?} {w:?} {full:?}");      // 60 characters in 40 columns, all of them
	assert!((f.size.height - row).abs() < px(0.1));
	cx.simulate_keystrokes("x");
	let [t2, f, w] = [title, footer, text].map(|n| cx.debug_bounds(n).unwrap());
	assert!(t2.size.width < t.size.width * 0.4 && f.right() <= w.right() + px(1.0), "{t2:?} {f:?} {w:?}");                    // it is cut now
	cx.simulate_keystrokes("x");
	let [t, f, w] = [title, footer, text].map(|n| cx.debug_bounds(n).unwrap());
	assert!(t.top() >= px(-1.0) && t.bottom() <= w.top() + px(1.0) && f.top() >= w.bottom() - px(1.0), "{t:?} {f:?} {w:?}");
	cx.simulate_keystrokes("shift-escape");
	for (c, want) in [("bad1", "title_size can be"), ("bad2", "footer_size can be")] {
		run(&view, cx, &format!(":{c}"));
		assert!(cmd(&view, cx).starts_with("E: p/init.lua:") && cmd(&view, cx).contains(want), "{}", cmd(&view, cx));
	}
}

#[gpui::test]
fn a_window_can_be_in_another_one(cx: &mut TestAppContext) {
	let j = jot_with_plugin("jot_window_parent", "
		jot.command('panes', function()
			local outer = jot.window({ x = 10, y = 5, cols = 30, rows = 9 })
			local left = jot.window({ parent = outer, x = 1, y = 1, cols = 8, rows = 99, margin = 1 })
			local right = jot.window({ parent = outer, cols = 10, rows = 3 })
			local deep = jot.window({ parent = right, x = 99, y = 99, cols = 2, rows = 1 })
			jot.wait(outer)
			outer:move({ x = 12 })
			jot.wait(outer)
			right:close()
			jot.wait(outer)
			outer:close()
			jot.print(pcall(jot.window, { parent = outer }))
		end)
		jot.command('bad', function() jot.window({ parent = 3 }) end)", &[]);
	let (view, cx) = open_test(cx, j);
	let places = |view: &Entity<JotView>, cx: &mut VisualTestContext| view.read_with(cx, |v, _| {
		let p = &v.jot.plugins;
		p.windows.list.iter().map(|w| p.place(w)).map(|p| (p.x, p.y, p.cols, p.rows)).collect::<Vec<_>>()
	});
	run(&view, cx, ":panes");
	assert_eq!(places(&view, cx), [(10, 5, 30, 9), (12, 7, 8, 5), (20, 8, 10, 3), (27, 9, 2, 1)]);
	cx.simulate_keystrokes("x");
	assert_eq!(places(&view, cx), [(12, 5, 30, 9), (14, 7, 8, 5), (22, 8, 10, 3), (29, 9, 2, 1)]);
	cx.simulate_keystrokes("x");
	assert_eq!(places(&view, cx).len(), 2);
	cx.simulate_keystrokes("x");
	assert!(places(&view, cx).is_empty() && cmd(&view, cx).ends_with("the parent window is closed"), "{}", cmd(&view, cx));
	run(&view, cx, ":bad");
	assert!(cmd(&view, cx).contains("usage: jot.window"), "{}", cmd(&view, cx));
}

#[gpui::test]
fn find_opens_a_file_of_the_project(cx: &mut TestAppContext) {
	let read = |name: &str| fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(name)).ok();
	let (Some(finder), Some(grep)) = (read("plugins/finder/init.lua"), read("plugins/finder/grep.lua")) else { return };
	let mut j = jot_with_plugin("jot_find", "
		jot.command('from', function()
			local item = require('finder').pick('Fruit', jot.lines({ 'apple', 'banana', 'cherry' }), 'an')
			jot.print(item and item.n .. item.text)
		end)
		jot.command('gone', function() local l = jot.lines('a') kept = l end)
		jot.command('use', function() kept:count() end)
		jot.command('nowhere', function() jot.files({ cwd = 'nope' }) end)",
		&[("settings.lua", "jot.plugin('p') jot.plugin('finder')"), ("plugins/finder/init.lua", &finder), ("plugins/finder/grep.lua", &grep), ("src/main.rs", "fn main() {}\n"), ("src/deep/other.rs", "// other\n"), (".hidden/main.rs", ""), ("out/main.rs", ""), (".ignore", "out\n")]);
	j.wake = Wake::default();                        // the tests do not allow it from other threads
	let (view, cx) = open_test(cx, j);
	// frames, until it is so
	let until = |view: &Entity<JotView>, cx: &mut VisualTestContext, what: &dyn Fn(&JotView) -> bool| {
		for _ in 0..500 {
			view.update(cx, |_, cx| cx.notify());
			cx.run_until_parked();
			if view.read_with(cx, |v, _| what(v)) {
				return;
			}
			std::thread::sleep(Duration::from_millis(5));
		}
		panic!("it did not happen: {:?} {}", windows(view, cx), cmd(view, cx));
	};
	// the windows: background, results, prompt, input, preview
	let count = |v: &JotView| v.jot.plugins.windows.list.get(2).map(|w| w.text().trim_start_matches(['>', ' ']).to_owned()).unwrap_or_default();
	cx.simulate_resize(size(px(1400.0), px(800.0)));
	run(&view, cx, ":find");
	until(&view, cx, &|v| count(v) == "12 / 12");
	cx.simulate_input("main");
	until(&view, cx, &|v| count(v) == "1 / 12");
	let all = windows(&view, cx);
	let rows = all[1].1.lines().count();                                 // the best one is in the last row, at the prompt
	assert_eq!((all[1].1.trim_start_matches('\n'), all[1].2), ("> src/main.rs", Some(rows - 1)));
	until(&view, cx, &|v| v.jot.plugins.windows.list[4].text() == "fn main() {}\n");
	cx.simulate_keystrokes("backspace backspace backspace backspace o t h enter");       // Enter before the results are there
	until(&view, cx, &|v| v.jot.plugins.windows.list.is_empty());
	assert_eq!(text(&view, cx), "// other\n");
	assert!(view.read_with(cx, |v, _| v.jot.plugins.windows.lists.is_empty()));

	for (command, title, typed) in [(":find files grep", "Find Files", "grep"), (":find grep", "Live Grep", ""), (":find greppy x", "Find Files", "greppy x")] {
		run(&view, cx, command);
		assert_eq!(view.read_with(cx, |v, _| (v.jot.plugins.windows.list[2].title.clone(), v.jot.plugins.windows.list[3].text())), (title.to_owned(), typed.to_owned()));
		cx.simulate_keystrokes("escape");
	}
	run(&view, cx, ":from");
	until(&view, cx, &|v| count(v) == "1 / 3");
	cx.simulate_keystrokes("enter");
	assert_eq!(cmd(&view, cx), "2banana");
	run(&view, cx, ":gone");
	run(&view, cx, ":use");
	assert_eq!(cmd(&view, cx), "E: p/init.lua:7: this list is gone, the call that made it has ended");
	run(&view, cx, ":nowhere");
	assert!(cmd(&view, cx).starts_with("E: p/init.lua:8: there is no folder "), "{}", cmd(&view, cx));
}

#[gpui::test]
fn grep_goes_to_a_line_of_the_project(cx: &mut TestAppContext) {
	let read = |name: &str| fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(name)).ok();
	let (Some(finder), Some(grep)) = (read("plugins/finder/init.lua"), read("plugins/finder/grep.lua")) else { return };
	let long = format!("{}\n\tlet {} = word();\n", "\n".repeat(98), "x".repeat(300));
	let mut j = jot_with_plugin("jot_grep_view", "
		jot.command('first', function()
			local list, w = jot.grep({ cwd = 'src' }), jot.window({ rows = 1 })
			list:query('WORD')
			repeat jot.wait(w, list) until list:done()
			local i = list:items(1, 1)[1]
			jot.print(i.text .. '|' .. i.path:sub(-9) .. '|' .. i.line .. '|' .. i.col .. '|' .. i.matches[1][1] .. '-' .. i.matches[1][2] .. '|' .. table.concat({ list:count() }, '/'))
		end)
		jot.command('usage', function() jot.grep(1) end)",
		&[("settings.lua", "jot.plugin('p') jot.plugin('finder')"), ("plugins/finder/init.lua", &finder), ("plugins/finder/grep.lua", &grep), ("src/a.rs", "one\n  a word( here\n"), ("src/b.rs", &long), ("out/c.rs", "word"), (".ignore", "out\n")]);
	j.wake = Wake::default();
	j.run(":set ignorecase");
	let (view, cx) = open_test(cx, j);
	let until = |view: &Entity<JotView>, cx: &mut VisualTestContext, what: &dyn Fn(&JotView) -> bool| {
		for _ in 0..500 {
			view.update(cx, |_, cx| cx.notify());
			cx.run_until_parked();
			if view.read_with(cx, |v, _| what(v)) {
				return;
			}
			std::thread::sleep(Duration::from_millis(5));
		}
		panic!("it did not happen: {:?} {}", windows(view, cx), cmd(view, cx));
	};
	cx.simulate_resize(size(px(1400.0), px(800.0)));
	run(&view, cx, ":first");
	until(&view, cx, &|v| v.jot.plugins.windows.list.is_empty());
	assert_eq!(cmd(&view, cx), "a.rs:2: a word( here|/src/a.rs|2|5|11-14|2/2");
	run(&view, cx, ":usage");
	assert!(cmd(&view, cx).starts_with("E: p/init.lua:9: usage: jot.grep()"), "{}", cmd(&view, cx));

	run(&view, cx, ":find grep word\\(");
	until(&view, cx, &|v| v.jot.plugins.windows.list.get(1).is_some_and(|w| w.text().contains("> src/a.rs:2: a word( here")));
	let all = windows(&view, cx);
	assert!(all[1].1.contains("  src/b.rs:100: let xxx") && all[1].1.contains('…'), "{}", all[1].1);
	cx.simulate_keystrokes("up");
	until(&view, cx, &|v| v.jot.plugins.windows.list[4].selected == Some(99) && v.jot.plugins.windows.list[4].text().starts_with("\n\n"));
	cx.simulate_keystrokes("enter");
	until(&view, cx, &|v| v.jot.plugins.windows.list.is_empty());
	assert_eq!(view.read_with(cx, |v, _| v.jot.filename.ends_with("b.rs")), true);
	assert_eq!(view.read_with(cx, |v, _| v.jot.ed.line_col_1based()), (100, 309));
}

// the example of the tutor
#[gpui::test]
fn the_menu_of_the_tutor_works(cx: &mut TestAppContext) {
	let tutor = include_str!("../tutor.txt").replace("\r\n", "\n");
	let start = tutor.find("\tjot.command(\"fruit\"").unwrap();
	let end = start + tutor[start..].find("\n\tend)\n").unwrap() + 6;
	let j = jot_with_plugin("jot_window_tutor", &tutor[start..end], &[]);
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":fruit");
	cx.simulate_keystrokes("down down down up enter");
	assert_eq!(text(&view, cx), "banana");
	run(&view, cx, ":fruit");
	let id = windows(&view, cx)[0].0;
	let p = in_window(&view, cx, id, 2.0);
	cx.simulate_click(p, Modifiers::none());
	assert_eq!((text(&view, cx).as_str(), windows(&view, cx).len()), ("bananacherry", 0));
}

// the example of the tutor
#[gpui::test]
fn the_slider_of_the_tutor_follows_the_mouse(cx: &mut TestAppContext) {
	let tutor = include_str!("../tutor.txt").replace("\r\n", "\n");
	let start = tutor.find("\tjot.command(\"slider\"").unwrap();
	let end = start + tutor[start..].find("\n\tend)\n").unwrap() + 6;
	let j = jot_with_plugin("jot_slider_tutor", &tutor[start..end], &[]);
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":slider");
	let id = windows(&view, cx)[0].0;
	let p = in_window(&view, cx, id, 0.0);
	let filled = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| {
		let colors = &v.jot.plugins.windows.list[0].ed.colors;
		assert!(colors.len() == 1 && colors[0].4);
		colors[0].2
	});
	cx.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
	let first = filled(cx);
	cx.simulate_mouse_move(point(p.x + px(60.0), p.y), MouseButton::Left, Modifiers::none());
	assert!(filled(cx) > first && filled(cx) < 20, "{}", filled(cx));
	// far beside and below the window it stays at the nearest place
	cx.simulate_mouse_move(point(p.x + px(900.0), p.y + px(200.0)), MouseButton::Left, Modifiers::none());
	assert_eq!(filled(cx), 20);
	cx.simulate_mouse_move(point(px(1.0), px(1.0)), MouseButton::Left, Modifiers::none());
	assert_eq!(filled(cx), 1);
	cx.simulate_mouse_up(point(px(1.0), px(1.0)), MouseButton::Left, Modifiers::none());
	cx.simulate_mouse_move(point(p.x + px(60.0), p.y), None, Modifiers::none());
	assert_eq!(filled(cx), 1);
}

const DRAGS: &str = "
		jot.command('drags', function()
			local w = jot.window({ cols = 10, rows = 4, gap = 1 })
			local v = jot.window({ x = 1, y = 1, cols = 5, rows = 1 })
			w:set({ 'Čabcdefgh', 'two' })
			w:color(1, 1, 2, nil, 'link')
			w:color(1, 3, 3, 'keyword', '#ff0000')
			w:put(2, 1, 't', nil, 'link')
			local said = {}
			while true do
				local ev = jot.wait(w, v)
				assert(ev.window == w)
				if ev.key then break end
				for _, k in ipairs({ 'click', 'drag', 'release', 'hover' }) do
					if ev[k] then said[#said + 1] = k .. ' ' .. ev.line end
				end
			end
			jot.copy(table.concat(said, ', '))
		end)
		jot.command('bad', function() jot.window({}):put(1, 1, 'x', nil, 'nocolor') end)
		jot.command('bad2', function() jot.window({}):color(1, 1, 1, 'keyword', 'nocolor') end)
		jot.command('bad3', function() jot.window({}):color(1, 1, 1) end)
		jot.command('bad4', function() jot.copy() end)";

#[gpui::test]
fn a_plugin_follows_a_drag_paints_behind_text_and_copies(cx: &mut TestAppContext) {
	let (view, cx) = open_test(cx, jot_with_plugin("jot_window_drags", DRAGS, &[]));
	run(&view, cx, ":drags");
	let id = windows(&view, cx)[0].0;
	view.read_with(cx, |v, _| {
		let c: Vec<_> = v.jot.plugins.windows.list[0].ed.colors.iter().map(|c| (c.0, c.1, c.2, c.4)).collect();
		assert_eq!(c, [(0, 0, 2, true), (0, 2, 3, false), (0, 2, 3, true), (2, 0, 1, true)]);
	});
	let at = |cx: &mut VisualTestContext, row: f32| in_window(&view, cx, id, row);
	let (p, gap, two) = (at(cx, 0.0), at(cx, 1.0), at(cx, 2.0));
	cx.simulate_click(p, Modifiers::none());
	cx.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
	for to in [point(p.x + px(1.0), p.y), gap, two, point(two.x + px(1.0), two.y)] {             // the first and the last are no other place
		cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
	}
	cx.simulate_mouse_move(p, None, Modifiers::none());                                          // the button came up outside of Jot
	cx.simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
	cx.simulate_keystrokes("x");
	assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("click 1, click 1, drag 1, drag 2, release 2"));
	for (c, want) in [("bad", "'nocolor' is not a color"), ("bad2", "'nocolor' is not a color"), ("bad3", "usage: w:color"), ("bad4", "usage: jot.copy")] {
		run(&view, cx, &format!(":{c}"));
		assert!(cmd(&view, cx).contains(want), "{}", cmd(&view, cx));
	}
}

#[gpui::test]
fn the_pick_plugin_finds_a_file(cx: &mut TestAppContext) {
	let Ok(pick) = fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/pick/init.lua")) else { return };
	let j = jot_with_plugin("jot_window_pick", &pick, &[("d/one.txt", "1\n2\n"), ("d/other.txt", "hello\n"), ("d/sub/deep.txt", "deep\n"), ("d/bin", "x")]);
	fs::write(j.config_dir.join("d/bin"), [0xffu8, 0xfe, 0]).unwrap();
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":pick d");
	let w = windows(&view, cx);
	assert_eq!((w[1].1.as_str(), w[1].2), ("bin\none.txt\nother.txt\nsub/", Some(0)), "{}", cmd(&view, cx));
	assert!(w[2].1.starts_with("cannot show "), "{}", w[2].1);
	cx.simulate_input("otx");
	cx.simulate_keystrokes("backspace");
	cx.simulate_input("h");
	assert_eq!(view.read_with(cx, |v, _| v.jot.plugins.windows.list[0].text()), "oth");
	assert_eq!(windows(&view, cx)[1..].iter().map(|w| w.1.as_str()).collect::<Vec<_>>(), ["other.txt", "hello\n"]);
	cx.simulate_keystrokes("secondary-a");
	cx.write_to_clipboard(ClipboardItem::new_string("deep\n".to_owned()));
	cx.simulate_keystrokes("secondary-v");
	assert_eq!(windows(&view, cx)[1].1, "");
	cx.simulate_keystrokes("secondary-a backspace up down down down enter");
	assert_eq!(windows(&view, cx)[1].1, "deep.txt");
	cx.simulate_keystrokes("alt-up");
	assert!(windows(&view, cx)[1].1.starts_with("bin\n"));
	let id = windows(&view, cx)[1].0;
	let p = in_window(&view, cx, id, 1.0);
	cx.simulate_click(p, Modifiers::none());
	assert!(windows(&view, cx).is_empty());
	assert_eq!(text(&view, cx), "1\n2\n");
}

#[gpui::test]
#[cfg(unix)]
fn ctrl_c_ends_a_wait_and_other_keys_come_after_it(cx: &mut TestAppContext) {
	let j = jot_with_plugin("jot_frozen_test", "
		jot.command('short', function() jot.run({ 'sleep', '0.2' }, { wait = true }) jot.buf():insert('[done]') end)
		jot.command('long', function() jot.run({ 'sleep', '60' }, { wait = true }) end)
		jot.on('quit', function() jot.write('quit.txt', 'x') jot.run({ 'sleep', '0.2' }, { wait = true }) jot.write('quit.txt', 'end') end)", &[]);
	let log = j.config_dir.join("quit.txt");
	let (view, cx) = open_test(cx, j);
	view.update(cx, |v, _| v.jot.wake = Wake::default());                  // gpui's tests allow no other threads
	let thawed = |cx: &mut VisualTestContext| for _ in 0..200 {
		if !view.read_with(cx, |v, _| v.jot.frozen()) {
			return cx.run_until_parked();
		}
		std::thread::sleep(Duration::from_millis(5));
		view.update(cx, |_, cx| cx.notify());
		cx.run_until_parked();
	};
	run(&view, cx, ":short");
	cx.simulate_input("ab");
	cx.simulate_keystrokes("left");
	cx.simulate_input("c");
	cx.simulate_click(point(px(300.0), px(200.0)), Modifiers::none());
	assert_eq!(text(&view, cx), "");
	thawed(cx);
	assert_eq!(text(&view, cx), "[done]acb");
	cx.simulate_keystrokes("secondary-a");
	cx.write_to_clipboard(ClipboardItem::new_string("mine".to_owned()));
	run(&view, cx, ":long");
	cx.simulate_input("lost");
	cx.simulate_keystrokes("ctrl-c");
	assert_eq!((cmd(&view, cx).as_str(), text(&view, cx).as_str()), ("E: p: interrupted", "[done]acb"));
	assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("mine"));
	cx.simulate_keystrokes("ctrl-c");                                      // it copies again
	assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("[done]acb"));
	// the close button: refused, no event; then the code that asked for time gets it
	assert!(!cx.simulate_close() && !log.exists());
	view.update(cx, |v, _| v.jot.dirty = false);
	assert!(!cx.simulate_close());
	assert_eq!(fs::read_to_string(&log).unwrap(), "x");
	for _ in 0..200 {
		std::thread::sleep(Duration::from_millis(5));
		if fs::read_to_string(&log).unwrap() == "end" || cx.windows().is_empty() {
			break;
		}
		let _ = view.update(cx, |_, cx| cx.notify());
		cx.run_until_parked();
	}
	assert_eq!(fs::read_to_string(&log).unwrap(), "end");
	assert!(cx.windows().is_empty());
}

const SIDE: &str = "
		log = {}
		jot.command('side', function()
			w = jot.window({ keep = true, side = 'left', cols = 20, title = 'Side' })
			w:set({ 'one', 'two' })
			while true do
				local e = jot.wait(w)
				table.insert(log, e.key or e.click and 'click' or e.closed and 'closed' or '?')
				if e.key == 'q' then w:close() end
				if w:closed() then return end
				if e.key == 'p' then
					local p = jot.window({ cols = 10, rows = 2 })
					jot.wait(p)
					p:close()
				end
			end
		end)
		jot.command('pane', function() w = jot.window({ keep = true, side = 'right', cols = 10, rows = 1 }) end)
		jot.command('shut', function() w:close() end)
		jot.command('fill', function() w:set({ 'later' }) end)
		jot.command('again', function() w:focus() end)
		jot.command('bad', function() jot.window({ keep = true, cols = 5, rows = 1 }) error('oops') end)
		jot.command('log', function() jot.print(table.concat(log, ',') .. (w:closed() and ' closed' or ' open')) end)
	";

#[gpui::test]
fn a_kept_window_stays_beside_the_text(cx: &mut TestAppContext) {
	let j = jot_with_plugin("jot_window_keep", SIDE, &[]);
	let (view, cx) = open_test(cx, j);
	let left = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.ed.area().unwrap().left());
	let at_first = left(cx);
	run(&view, cx, ":side");
	// it does not take the keyboard, and the text goes on beside it
	cx.simulate_input("a");
	assert_eq!(text(&view, cx).trim_end(), "a");
	assert!(left(cx) > at_first + px(100.0), "{}", cmd(&view, cx));
	let id = windows(&view, cx)[0].0;
	let area = view.read_with(cx, |v, _| v.jot.plugins.windows.list[0].ed.area().unwrap());
	assert!(area.right() <= left(cx), "{area:?}");
	assert!(area.size.height > px(400.0), "{area:?}");
	// there and back: with the keys, with the mouse
	cx.simulate_keystrokes("alt-w");
	cx.simulate_input("x");
	assert_eq!(windows(&view, cx).len(), 1, "{}", cmd(&view, cx));
	cx.simulate_keystrokes("alt-w");
	cx.simulate_input("b");
	assert_eq!(windows(&view, cx).len(), 1, "{}", cmd(&view, cx));
	let p = in_window(&view, cx, id, 1.0);
	cx.simulate_click(p, Modifiers::none());
	cx.simulate_input("y");
	cx.simulate_keystrokes("alt-e");
	cx.simulate_input("c");
	assert_eq!(text(&view, cx).trim_end(), "abc");
	run(&view, cx, ":log");
	assert!(cmd(&view, cx).ends_with("x,click,y open"), "{}", cmd(&view, cx));
	// a window over it that is not kept has the keyboard, and it comes back
	cx.simulate_keystrokes("alt-w");
	cx.simulate_input("p");
	assert_eq!(windows(&view, cx).len(), 2);
	cx.simulate_input("z");
	assert_eq!(windows(&view, cx).len(), 1);
	cx.simulate_input("q");
	assert_eq!(windows(&view, cx).len(), 0);
	assert_eq!(left(cx), at_first);
	cx.simulate_input("d");
	assert_eq!(text(&view, cx).trim_end(), "abcd");
	run(&view, cx, ":log");
	assert!(cmd(&view, cx).ends_with(" closed"), "{}", cmd(&view, cx));
}

#[gpui::test]
fn a_kept_window_is_closed_and_filled_by_other_functions(cx: &mut TestAppContext) {
	let (view, cx) = open_test(cx, jot_with_plugin("jot_window_keep_others", SIDE, &[]));
	// the one that waits is told
	run(&view, cx, ":side");
	run(&view, cx, ":shut");
	run(&view, cx, ":log");
	assert!(cmd(&view, cx).ends_with("closed closed"), "{}", cmd(&view, cx));

	// the call has ended: the window stays, others can fill it, and one can wait for it
	run(&view, cx, ":pane");
	assert_eq!(windows(&view, cx).len(), 1);
	run(&view, cx, ":fill");
	assert_eq!(windows(&view, cx)[0].1.trim_end(), "later");
	run(&view, cx, ":mode window");
	assert!(cmd(&view, cx).contains("no window"), "{}", cmd(&view, cx));
	run(&view, cx, ":again");
	assert!(cmd(&view, cx).contains("nobody waits"), "{}", cmd(&view, cx));
	// a call that fails takes its own along
	run(&view, cx, ":bad");
	assert_eq!(windows(&view, cx).len(), 1);
	run(&view, cx, ":plugin p disable");
	assert_eq!(windows(&view, cx).len(), 0);
}

#[gpui::test]
fn a_later_call_waits_for_a_kept_window(cx: &mut TestAppContext) {
	let j = jot_with_plugin("jot_window_adopt", "
		jot.command('pane', function() w = jot.window({ keep = true, side = 'right', cols = 10, rows = 1 }) end)
		jot.command('adopt', function()
			while true do
				local e = jot.wait(w)
				if e.key == 'escape' then return end
				w:set({ e.key })
			end
		end)
	", &[]);
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":pane");
	run(&view, cx, ":adopt");
	cx.simulate_keystrokes("alt-w");
	cx.simulate_input("k");
	assert_eq!(windows(&view, cx).first().map(|w| w.1.trim_end().to_owned()), Some("k".to_owned()), "{}", cmd(&view, cx));
	cx.simulate_keystrokes("escape");
	assert_eq!(windows(&view, cx).len(), 1);       // and it stays again
	cx.simulate_input("t");
	assert_eq!(text(&view, cx).trim_end(), "t");
	run(&view, cx, ":adopt");
	cx.simulate_keystrokes("alt-w shift-escape");
	assert_eq!(windows(&view, cx).len(), 0);
}

const COMMIT: &str = "
		jot.command('commit', function(first)
			local back = jot.window({ cols = 50, rows = 16 })
			local one = jot.window({ parent = back, x = 1, y = 1, cols = 40, input = 'sum' })
			local more = jot.window({ parent = back, x = 1, y = 4, cols = 30, rows = 5, gap = 2, input = 'a\\r\\nb', multiline = true })
			assert(one.rows == 1 and more.rows == 5 and more:text() == 'a\\nb')
			if first == 'more' then more:focus() end
			local texts = 0
			while true do
				local ev = jot.wait(back, one, more)
				if ev.text then texts = texts + 1 end
				if ev.key == 'tab' then (ev.window == one and more or one):focus() end
				if ev.key == 'f2' then jot.wait(one) end
				if ev.key == 'escape' then return jot.print('gave up') end
				if ev.key == 'ctrl+enter' then
					return jot.print(one:text() .. '|' .. more:text():gsub('\\n', '/') .. '|' .. texts)
				end
				if ev.key == 'enter' then jot.print('enter in ' .. (ev.window == one and 'one' or 'more')) end
			end
		end)";

#[gpui::test]
fn a_box_with_several_lines_is_typed_in_like_the_text(cx: &mut TestAppContext) {
	let j = jot_with_plugin("jot_window_multiline", COMMIT, &[]);
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":commit");
	let texts = |cx: &mut VisualTestContext| windows(&view, cx)[1..].iter().map(|w| w.1.clone()).collect::<Vec<_>>();
	// the first input has the keyboard, and is as it was: Enter and Up are for the plugin
	cx.simulate_input("1");
	cx.simulate_keystrokes("enter up");
	assert_eq!((cmd(&view, cx).as_str(), texts(cx)), ("enter in one", vec!["sum1".to_owned(), "a\nb".to_owned()]));
	// Tab goes to the box: Enter, the arrows, selecting, cut, paste and undo work in it
	cx.simulate_keystrokes("tab");
	cx.simulate_input("x");
	cx.simulate_keystrokes("enter");
	cx.simulate_input("cd");
	cx.simulate_keystrokes("up up end");
	cx.simulate_input("!");
	assert_eq!(texts(cx)[1], "a!\nbx\ncd");
	cx.simulate_keystrokes("shift-down ctrl-x ctrl-end ctrl-v");
	assert_eq!(texts(cx)[1], "a!\ncd\nbx");
	cx.simulate_keystrokes("ctrl-z ctrl-z");
	assert_eq!(texts(cx)[1], "a!\nbx\ncd");
	assert_eq!(texts(cx)[0], "sum1");
	// more cursors: the first Esc is for them
	cx.simulate_keystrokes("ctrl-home ctrl-alt-down");
	cx.simulate_input("-");
	assert_eq!(texts(cx)[1], "-a!\n-bx\ncd");
	cx.simulate_keystrokes("escape");
	cx.simulate_input("+");
	assert_eq!(texts(cx)[1], "-a!\n-+bx\ncd");
	// a long text wraps and scrolls
	let scroll = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.plugins.windows.list[2].ed.scroll);
	cx.simulate_keystrokes("ctrl-end");
	assert_eq!(scroll(cx), Point::default());
	cx.simulate_input(&" word".repeat(30));
	let s = scroll(cx);
	assert!(s.y > 0.0 && s.x == 0.0, "{s:?}");
}

#[gpui::test]
fn a_click_chooses_the_box_to_type_in(cx: &mut TestAppContext) {
	let (view, cx) = open_test(cx, jot_with_plugin("jot_window_multiline_click", COMMIT, &[]));
	run(&view, cx, ":commit");
	let texts = |cx: &mut VisualTestContext| windows(&view, cx)[1..].iter().map(|w| w.1.clone()).collect::<Vec<_>>();
	cx.simulate_keystrokes("tab");
	// a click gives the keyboard, and puts the caret there
	let (one, more) = (windows(&view, cx)[1].0, windows(&view, cx)[2].0);
	let p = in_window(&view, cx, one, 0.0);
	cx.simulate_click(p, Modifiers::none());
	cx.simulate_keystrokes("end");
	cx.simulate_input("2");
	assert_eq!(texts(cx)[0], "sum2");
	// ... but not to a window that the plugin does not wait for now, or its keys would be lost
	cx.simulate_keystrokes("f2");
	let p = in_window(&view, cx, more, 0.0);
	cx.simulate_click(p, Modifiers::none());
	cx.simulate_input("3");
	cx.simulate_keystrokes("ctrl-a");
	cx.simulate_input("s");
	assert_eq!(texts(cx)[0], "s");
	cx.simulate_click(p, Modifiers::none());
	cx.simulate_keystrokes("ctrl-a");
	cx.simulate_input("m");
	cx.simulate_keystrokes("enter");
	cx.simulate_input("n");
	cx.simulate_keystrokes("ctrl-enter");
	assert!(cmd(&view, cx).starts_with("s|m/n|"), "{}", cmd(&view, cx));
	assert!(windows(&view, cx).is_empty());

	// w:focus() before the first jot.wait
	run(&view, cx, ":commit more");
	cx.simulate_input("c");
	assert_eq!(texts(cx), ["sum", "a\nbc"]);
	cx.simulate_keystrokes("escape");
	assert_eq!((cmd(&view, cx).as_str(), text(&view, cx).as_str()), ("gave up", ""));
}

// a line for a folder, a box for words and a line without `complete`, in the lower left corner of Jot
const COMPLETES: &str = "
	jot.command('fill', function(how)
		local back = how == 'out' and jot.window({ external = true, cols = 20, rows = 9 }) or jot.window({ cols = 60, rows = 12, x = 1, y = 99 })
		local path = jot.window({ parent = back, x = 1, y = 1, cols = 40, input = '', complete = 'dir', popup = true })
		local box = jot.window({ parent = back, x = 1, y = 4, cols = 40, rows = 2, input = 'x\\n', multiline = true, complete = function(word, line)
			asked = word .. '|' .. line
			if word == 'bad' then error('no words') end
			return { 'red', 'Rose', 'blue' }
		end })
		local plain = jot.window({ parent = back, x = 1, y = 8, cols = 40, input = '' })
		local said = {}
		while true do
			local ev = jot.wait(path, box, plain)
			if ev.key or ev.text then said[#said + 1] = ev.key or '=' .. ev.text end
			if ev.key == 'tab' then (ev.window == path and box or plain):focus() end
			if ev.key == 'f2' then path:set('other') end
			if ev.key == 'escape' then break end
		end
		jot.print(table.concat(said, ' '), asked)
	end)
	jot.command('wrong1', function() jot.window({ input = '', complete = 'x' }) end)
	jot.command('wrong2', function() jot.window({ complete = 'dir' }) end)";

fn listing(view: &Entity<JotView>, cx: &mut VisualTestContext) -> bool {
	view.read_with(cx, |v, _| v.jot.plugins.windows.list.iter().any(|w| w.ed.completing()))
}

#[gpui::test]
fn the_list_completes_what_is_typed_in_a_window(cx: &mut TestAppContext) {
	let files = [("dir/one/a", ""), ("dir/Only/a", ""), ("dir/on.txt", ""), ("dir/two/a", "")];
	let (view, cx) = open_test(cx, jot_with_plugin("jot_window_complete", COMPLETES, &files));
	run(&view, cx, ":fill");
	let texts = |cx: &mut VisualTestContext| windows(&view, cx)[1..].iter().map(|w| w.1.clone()).collect::<Vec<_>>();
	// the only one is filled in at once, and the list has folders only
	cx.simulate_input("di");
	cx.simulate_keystrokes("ctrl-space");
	assert_eq!((texts(cx)[0].as_str(), listing(&view, cx)), ("dir/", false));
	cx.simulate_input("O");
	cx.simulate_keystrokes("ctrl-space");
	assert!(listing(&view, cx));
	cx.simulate_keystrokes("down up down enter");
	assert_eq!((texts(cx)[0].as_str(), listing(&view, cx)), ("dir/Only/", false));
	// Esc is first for the list, w:set closes it, and Tab goes to the next window only without it
	cx.simulate_keystrokes("ctrl-a");
	cx.simulate_input("dir/");
	cx.simulate_keystrokes("ctrl-space escape ctrl-space");
	assert!(listing(&view, cx));
	cx.simulate_keystrokes("f2");
	assert_eq!((texts(cx)[0].as_str(), listing(&view, cx)), ("other", false));
	cx.simulate_keystrokes("ctrl-a");
	cx.simulate_input("dir/t");
	cx.simulate_keystrokes("ctrl-space tab");
	assert_eq!(texts(cx)[0], "dir/two/");
	// in a box it is the last word in front of the caret
	cx.simulate_input("a r z");
	cx.simulate_keystrokes("left left ctrl-space");
	assert!(listing(&view, cx));
	cx.simulate_input("o");
	cx.simulate_keystrokes("tab");
	assert_eq!((texts(cx)[1].as_str(), listing(&view, cx)), ("x\na Rose z", false));
	// without `complete` the key is the plugin's
	cx.simulate_keystrokes("tab ctrl-space escape");
	assert_eq!(cmd(&view, cx), "=d =di =dir/ =dir/O =dir/Only/ =d =di =dir =dir/ f2 =d =di =dir =dir/ =dir/t =dir/two/ tab =x\na =x\na  =x\na r =x\na r  =x\na r z =x\na ro z =x\na Rose z tab ctrl+space escape r|a r");
	for (c, want) in [("wrong1", "where complete is"), ("wrong2", "complete is for a window to type in")] {
		run(&view, cx, &format!(":{c}"));
		assert!(cmd(&view, cx).contains(want), "{}", cmd(&view, cx));
	}
}

#[gpui::test]
fn the_list_works_in_a_window_outside_of_jot_and_an_error_is_shown(cx: &mut TestAppContext) {
	let files = [("one/a", ""), ("two/a", "")];
	let (view, cx) = open_test(cx, jot_with_plugin("jot_window_complete_place", COMPLETES, &files));
	run(&view, cx, ":fill");
	cx.simulate_keystrokes("ctrl-space");
	assert!(listing(&view, cx), "with nothing typed all of them are in it");
	cx.simulate_keystrokes("escape tab");
	cx.simulate_input("bad");
	cx.simulate_keystrokes("ctrl-space");
	assert!(cmd(&view, cx).contains("no words") && !listing(&view, cx), "{}", cmd(&view, cx));
	cx.simulate_keystrokes("shift-escape");
	assert!(windows(&view, cx).is_empty());
	// in a window outside of Jot
	run(&view, cx, ":fill out");
	let mut other = VisualTestContext::from_window(outside(cx)[0].into(), cx);
	other.update(|window, _| window.activate_window());
	other.run_until_parked();
	other.simulate_input("t");
	other.simulate_keystrokes("ctrl-space");
	assert_eq!(windows(&view, cx)[1].1, "two/");
}

// the example of the tutor
#[gpui::test]
fn the_folder_window_of_the_tutor_works(cx: &mut TestAppContext) {
	let tutor = include_str!("../tutor.txt").replace("\r\n", "\n");
	let start = tutor.find("\tjot.command(\"choosefolder\"").unwrap();
	let end = start + tutor[start..].find("\n\tend)\n").unwrap() + 6;
	let j = jot_with_plugin("jot_window_complete_tutor", &tutor[start..end], &[("sub/a", "")]);
	let folder = j.work_dir.clone();
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":choosefolder");
	cx.simulate_input("s");
	cx.simulate_keystrokes("ctrl-space enter");
	assert_eq!(cmd(&view, cx), format!("{folder}/sub/"));
}

// the example of the tutor
#[gpui::test]
fn the_note_of_the_tutor_works(cx: &mut TestAppContext) {
	let tutor = include_str!("../tutor.txt").replace("\r\n", "\n");
	let start = tutor.find("\tjot.command(\"note\"").unwrap();
	let end = start + tutor[start..].find("\n\tend)\n").unwrap() + 6;
	let j = jot_with_plugin("jot_note_tutor", &tutor[start..end], &[]);
	let (view, cx) = open_test(cx, j);
	run(&view, cx, ":note");
	cx.simulate_input("T");
	cx.simulate_keystrokes("tab");
	cx.simulate_input("a");
	cx.simulate_keystrokes("enter");
	cx.simulate_input("b");
	cx.simulate_keystrokes("tab");
	cx.simulate_input("!");
	cx.simulate_keystrokes("ctrl-enter");
	assert_eq!(text(&view, cx), "T!\n\na\nb\n");
}

#[gpui::test]
fn a_message_is_never_text_to_edit(cx: &mut TestAppContext) {
	let (view, cx) = open_test(cx, new_jot());
	let mode = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.jot.mode);
	cx.simulate_keystrokes("alt-c");
	cx.simulate_input("foo");
	cx.simulate_keystrokes("enter");                                       // no ":", so the error comes from the bar itself
	let error = cmd(&view, cx);
	assert!(error.starts_with("E: ") && mode(cx) == Mode::Edit, "{error}");
	cx.simulate_input("x");
	cx.simulate_keystrokes("backspace");
	assert_eq!((cmd(&view, cx), text(&view, cx).as_str()), (error, ""));
	cx.simulate_keystrokes("alt-c");
	assert_eq!(cmd(&view, cx), "");
	// what comes while a command is typed waits until command mode is left, whoever says it
	cx.simulate_input(":e so");
	let (tx, rx) = std::sync::mpsc::channel();
	let folder = dir_with("jot_view_message", &[("a.txt", "a")]);
	view.update(cx, |v, cx| { v.jot.inbox = Some(rx); cx.notify(); });
	tx.send(vec![folder.join("a.txt").display().to_string()]).unwrap();
	view.update(cx, |_, cx| cx.notify());
	cx.run_until_parked();
	assert_eq!((cmd(&view, cx).as_str(), text(&view, cx).as_str()), (":e so", "a"));
	cx.simulate_keystrokes("alt-e");
	assert!(cmd(&view, cx).contains("a.txt"), "{}", cmd(&view, cx));
	cx.simulate_keystrokes("alt-c");
	cx.simulate_input(":e");
	for says in ["f3", "print", "fail"] {
		match says {
			"f3" => cx.simulate_keystrokes("f3"),                          // there is no pattern yet
			"print" => view.update(cx, |v, _| assert_eq!(v.jot.plugin_host("print", "hello", ""), None)),
			_ => view.update(cx, |v, _| v.jot.call_lua(("no such call", 1))),
		}
		assert_eq!((cmd(&view, cx).as_str(), mode(cx) == Mode::Command), (":e", true), "{says}");
		cx.simulate_keystrokes("alt-e");
		assert!(!cmd(&view, cx).is_empty(), "{says}");
		cx.simulate_keystrokes("alt-c");
		cx.simulate_input(":e");
	}
}

fn drag(cx: &mut VisualTestContext, handle: &'static str, by: (f32, f32)) {
	let from = cx.debug_bounds(handle).unwrap_or_else(|| panic!("no {handle}")).center();
	let to = from + point(px(by.0), px(by.1));
	cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
	cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
	cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
}

// the one window that is open: x, y, columns and rows of its text
fn place(view: &Entity<JotView>, cx: &mut VisualTestContext) -> (usize, usize, usize, usize) {
	view.read_with(cx, |v, _| {
		let p = v.jot.plugins.place(&v.jot.plugins.windows.list[0]);
		(p.x, p.y, p.cols, p.rows)
	})
}

// the names of the handles have the number of the window
fn name(what: &str, view: &Entity<JotView>, cx: &mut VisualTestContext) -> &'static str {
	let id = windows(view, cx)[0].0;
	format!("{what} {id}").leak()
}

#[gpui::test]
fn the_user_moves_and_resizes_a_window(cx: &mut TestAppContext) {
	let code = r#"jot.command("box", function(arg)
		local w = jot.window({ x = 10, y = 5, cols = 20, rows = 6, padding = 1, movable = arg ~= "fixed", resizable = arg ~= "fixed", input = arg == "line" and "" or nil })
		while true do
			local ev = jot.wait(w)
			if ev.size then w.sizes = (w.sizes or 0) + 1 jot.print(w.sizes .. ": " .. w.cols .. " " .. w.rows) end
			if ev.key == "escape" or ev.outside then return end
		end
	end)"#;
	let (view, cx) = open_test(cx, jot_with_plugin("jot_view_drag", code, &[]));
	let cell = view.update(cx, |v, _| v.jot.font_px);
	let cell = cx.update(|window, _| editor::cell_size(&editor::font_of(&"Hack".into(), true), cell, window));
	run(&view, cx, ":box");
	assert_eq!(place(&view, cx), (11, 6, 20, 6));
	let grab = name("Move", &view, cx);
	drag(cx, grab, (3.0 * cell.0, -2.0 * cell.1));
	assert_eq!((place(&view, cx), cmd(&view, cx).as_str()), ((14, 4, 20, 6), ""));
	drag(cx, grab, (-3000.0, -3000.0));                    // not out of Jot
	assert_eq!(place(&view, cx), (2, 2, 20, 6));
	drag(cx, grab, (8.0 * cell.0, 3.0 * cell.1));
	let grab = name("Resize(1, true)", &view, cx);
	drag(cx, grab, (5.0 * cell.0, 2.0 * cell.1));
	assert_eq!((place(&view, cx), cmd(&view, cx).as_str()), ((10, 5, 25, 8), "1: 25 8"));
	let grab = name("Resize(-1, false)", &view, cx);
	drag(cx, grab, (4.0 * cell.0, 2.0 * cell.1));          // the right edge stays
	assert_eq!(place(&view, cx), (14, 5, 21, 8));
	drag(cx, grab, (3000.0, 0.0));
	assert_eq!(place(&view, cx), (34, 5, 1, 8));
	let grab = name("Resize(1, false)", &view, cx);
	drag(cx, grab, (3000.0, 0.0));
	let (x, _, cols, _) = place(&view, cx);
	assert_eq!((x, x + cols + 2), (34, view.read_with(cx, |v, _| v.jot.plugins.size().0)));
	cx.simulate_keystrokes("escape");

	run(&view, cx, ":box line");                            // one row stays one row
	let grab = name("Resize(1, true)", &view, cx);
	assert!(cx.debug_bounds(grab).is_none());
	let grab = name("Resize(1, false)", &view, cx);
	drag(cx, grab, (2.0 * cell.0, 0.0));
	assert_eq!(place(&view, cx), (11, 6, 22, 1));
	cx.simulate_keystrokes("escape");

	run(&view, cx, ":box fixed");
	for what in ["Move", "Resize(1, false)", "Resize(1, true)"] {
		let grab = name(what, &view, cx);
		assert!(cx.debug_bounds(grab).is_none());
	}
}

#[gpui::test]
fn the_user_resizes_a_window_beside_the_text(cx: &mut TestAppContext) {
	let code = r#"jot.command("tree", function() jot.window({ keep = true, side = "left", cols = 20, movable = true, resizable = true }) end)"#;
	let (view, cx) = open_test(cx, jot_with_plugin("jot_view_drag_side", code, &[]));
	run(&view, cx, ":tree");
	let cell = view.read_with(cx, |v, _| v.jot.font_px);
	let cell = cx.update(|window, _| editor::cell_size(&editor::font_of(&"Hack".into(), true), cell, window));
	for what in ["Move", "Resize(-1, false)", "Resize(1, true)"] {
		let grab = name(what, &view, cx);
		assert!(cx.debug_bounds(grab).is_none());
	}
	let grab = name("Resize(1, false)", &view, cx);
	drag(cx, grab, (4.0 * cell.0, 0.0));
	assert_eq!(place(&view, cx).2, 24);
}

fn outside(cx: &mut VisualTestContext) -> Vec<gpui::WindowHandle<external::External>> {
	cx.update(|_, cx| cx.windows().into_iter().filter_map(|w| w.downcast()).collect())
}

const OUTSIDE: &str = r#"
	local w
	jot.command("out", function()
		w = jot.window({ external = true, cols = 30, rows = 5, title = "Notes" })
		local line = jot.window({ parent = w, x = 1, y = 1, cols = 10, input = "" })
		w:set("Hello")
		line:focus()
		while true do
			local ev = jot.wait(w, line)
			if ev.closed then return jot.print("closed") end
			if ev.size then jot.print(w.cols .. " " .. w.rows) end
			if ev.text then jot.print(ev.text) end
			if ev.key == "enter" then w:move({ title = "Other", cols = 40 }) end
		end
	end)
	jot.command("shut", function() w:close() end)
	jot.command("info", function() jot.window({ external = true, resizable = false }):set("only text") end)
	jot.command("wrong", function() jot.window({ external = true, side = "left" }) end)"#;

#[gpui::test]
fn a_window_outside_of_jot_is_one_of_the_system(cx: &mut TestAppContext) {
	let (view, cx) = open_test(cx, jot_with_plugin("jot_view_external", OUTSIDE, &[]));
	run(&view, cx, ":out");
	let out = outside(cx);
	assert_eq!(out.len(), 1);
	assert_eq!(place(&view, cx), (0, 0, 30, 5));
	let main = cx.update(|window, _| window.window_handle());
	let mut other = VisualTestContext::from_window(out[0].into(), cx);
	other.run_until_parked();
	assert!(other.update(|window, _| window.is_resizable()));
	other.simulate_input("abc");
	assert_eq!((cmd(&view, cx).as_str(), text(&view, cx).as_str()), ("abc", ""));

	// the other way: the text gets the keys when Jot's window is the active one
	cx.update(|window, _| window.activate_window());
	cx.run_until_parked();
	cx.simulate_input("x");
	assert_eq!(text(&view, cx), "x");
	other.update(|window, _| window.activate_window());
	other.run_until_parked();
	other.simulate_input("d");
	assert_eq!((cmd(&view, cx).as_str(), text(&view, cx).as_str()), ("abcd", "x"));

	other.simulate_resize(size(px(700.0), px(300.0)));
	other.run_until_parked();
	let (_, _, cols, rows) = place(&view, cx);
	assert!(cols > 60 && rows > 10);
	assert_eq!(cmd(&view, cx), format!("{cols} {rows}"));
	other.simulate_keystrokes("enter");
	other.run_until_parked();
	let asked = other.update(|window, _| window.bounds().size);       // the test platform only notes the size
	other.simulate_resize(asked);
	other.run_until_parked();
	let (_, _, cols, now) = place(&view, cx);
	assert_eq!((cols, now, other.window_title().as_deref()), (40, rows, Some("Other")));
	run(&view, cx, ":shut");
	assert_eq!((outside(cx).len(), windows(&view, cx).len()), (0, 0));
	assert!(cx.update(|_, cx| cx.windows().contains(&main)));
}

#[gpui::test]
fn the_user_closes_a_window_outside_of_jot(cx: &mut TestAppContext) {
	let (view, cx) = open_test(cx, jot_with_plugin("jot_view_external_close", OUTSIDE, &[]));
	run(&view, cx, ":out");
	let mut other = VisualTestContext::from_window(outside(cx)[0].into(), cx);
	assert!(other.simulate_close());
	cx.run_until_parked();
	assert_eq!((windows(&view, cx).len(), cmd(&view, cx).as_str()), (0, "closed"));

	// one that nobody waits for does not take keys, and they do not end up in the text
	run(&view, cx, ":info");
	let mut other = VisualTestContext::from_window(outside(cx)[0].into(), cx);
	assert!(!other.update(|window, _| window.is_resizable()));
	other.simulate_input("q");
	other.simulate_keystrokes("enter");
	assert_eq!(text(&view, cx), "");
	run(&view, cx, ":wrong");
	assert!(cmd(&view, cx).contains("no parent and no side"), "{}", cmd(&view, cx));
}
