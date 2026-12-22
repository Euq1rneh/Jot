use super::*;
use crate::{DEFAULT_SPLASH, SPLASH_FILE, new_jot, rgb};
use gpui::{TestAppContext, VisualTestContext, point};

// Jot in a window without a screen
fn open_test(cx: &mut TestAppContext, jot: Jot) -> (Entity<JotView>, &mut VisualTestContext) {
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
	// the mouse: a title, the text, a terminal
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
	// one in a buffer: it has the place of the text, and the keyboard when the panel does not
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

fn line(view: &Entity<JotView>, cx: &mut VisualTestContext) -> i32 {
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

	// a double click on a name opens it, below the list it does nothing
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
	cx.simulate_keystrokes("tab up down");                 // nothing to complete or recall in an answer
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
