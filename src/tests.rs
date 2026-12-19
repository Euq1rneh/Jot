use super::*;

#[test]
fn syntax_is_a_setting_a_command_and_colors() {
	let mut j = new_jot();
	j.run(":set syntax?");
	assert_eq!(j.cmd, "syntax");                                    // on by default: with no packs it does nothing
	j.run(":set nosyntax");
	j.run(":set syntax?");
	assert_eq!(j.cmd, "nosyntax");
	j.run(":syntax on");
	assert!(j.syntax_on);
	j.run(":set syntax Python rust");
	j.run(":set syntax?");
	assert_eq!(j.cmd, "syntax python rust");                        // an allow-list, case does not matter
	j.run(":set syntax");
	j.run(":set syntax?");
	assert_eq!(j.cmd, "syntax");                                    // plain set syntax: every pack again
	j.run(":syntax nonsense");
	assert!(j.cmd.starts_with("E: Wrong argument"));
	j.run(":color keyword 112233");
	assert_eq!(j.theme.syntax[0], egui::Color32::from_rgb(0x11, 0x22, 0x33));
	j.run(":color function 445566");
	assert_eq!(j.theme.syntax[syntax::GROUPS.iter().position(|g| *g == "function").unwrap()], egui::Color32::from_rgb(0x44, 0x55, 0x66));
	j.run(":color nonsense 112233");
	assert!(j.cmd.starts_with("E: Unknown color element"));
	// a pack dropped into the config folder shows up in :syntax
	let dir = std::env::temp_dir().join("jot_syntax_cmd");
	let _ = fs::remove_dir_all(&dir);
	j.config_dir = dir.clone();
	assert!(j.ensure_config());
	assert!(dir.join(LANGUAGES_DIR_NAME).join("README.txt").exists());
	j.run(":syntax");
	assert_eq!(j.cmd, "syntax | no language packs | this file: no pack for it");
	fs::create_dir_all(dir.join(LANGUAGES_DIR_NAME).join("zed")).unwrap();
	fs::write(dir.join(LANGUAGES_DIR_NAME).join("zed").join("manifest.jot"), "ext zed zd\n").unwrap();
	fs::write(dir.join(LANGUAGES_DIR_NAME).join("zed").join(format!("zed.{}", syntax::LIB_EXT)), "").unwrap();
	fs::write(dir.join(LANGUAGES_DIR_NAME).join("zed").join("highlights.scm"), "").unwrap();
	j.filename = "/a/b.zd".to_owned();
	j.run(":syntax reload");
	assert_eq!(j.cmd, "syntax | zed(zed zd) | this file: zed");
}

#[test]
fn jumps_are_absolute_or_relative() {
	assert!(matches!(parse_jump("2"), Some(Jump::Line(2))));
	assert!(matches!(parse_jump("+2"), Some(Jump::By(2))));
	assert!(matches!(parse_jump("-2"), Some(Jump::By(-2))));
	assert!(parse_jump("+").is_none() && parse_jump("x").is_none() && parse_jump("$").is_none());
}

#[test]
fn buffers_open_switch_and_close() {
	let dir = std::env::temp_dir().join("jot_buffers_test");
	fs::create_dir_all(&dir).unwrap();
	for (n, t) in [("a.txt", "aaa\n"), ("b.txt", "bbb\n"), ("c.txt", "ccc\n")] {
		fs::write(dir.join(n), t).unwrap();
	}
	let mut j = new_jot();
	j.work_dir = dir.to_string_lossy().replace('\\', "/");
	let name = |j: &Jot| j.doc_name(j.cur);
	j.run(":e a.txt");
	assert_eq!((j.docs.len(), name(&j)), (1, "a.txt".to_owned()));   // the empty unnamed buffer was filled
	j.run(":e b.txt");
	j.run(":e c.txt");
	assert_eq!((j.docs.len(), j.cur), (3, 2));
	j.run(":e a.txt");                                // already open: go there
	assert_eq!((j.docs.len(), j.cur), (3, 0));
	j.run(":b c");
	assert_eq!(name(&j), "c.txt");
	j.run(":b 2");
	assert_eq!(name(&j), "b.txt");
	j.ed.buf.edit(0, 0, "X", 0, 1, buffer::EditKind::Other);
	j.dirty = true;
	j.run(":b a");
	j.run(":ls");
	assert!(j.show_ls);
	j.run(":b b");
	assert!(!j.show_ls);
	assert_eq!((j.ed.buf.slice_string(0, 99), j.dirty, j.cur), ("Xbbb\n".to_owned(), true, 1));   // each buffer keeps its text and flag
	j.run(":bn");
	j.run(":bn");
	assert_eq!(j.cur, 0);                             // wraps around
	j.run(":bp");
	assert_eq!(j.cur, 2);
	j.run(":b zzz");
	assert!(j.cmd.starts_with("E: No buffer"), "{}", j.cmd);
	j.cmd = ":b ".to_owned();
	j.build_hits();
	assert_eq!(j.hits, ["a.txt", "b.txt", "c.txt"]);
	j.run(":b b");
	j.run(":bd");                                     // modified: refused
	assert_eq!(j.docs.len(), 3);
	j.run(":b a");
	j.run(":qa");                                     // b is modified, though not the current buffer
	assert!(!j.close);
	j.run(":b b");
	j.run(":bd!");
	assert_eq!((j.docs.len(), name(&j), j.any_dirty()), (2, "c.txt".to_owned(), false));
	j.run(":q");
	assert!(j.docs.len() == 1 && !j.close);
	j.run(":q");
	assert!(j.close);                                 // the last buffer
}

#[test]
fn the_current_tab_flows_into_the_text_box() {
	let dir = std::env::temp_dir().join("jot_buffers_test");
	fs::create_dir_all(&dir).unwrap();
	fs::write(dir.join("a.txt"), "a\n").unwrap();
	fs::write(dir.join("b.txt"), "b\n").unwrap();
	let mut j = new_jot();
	j.work_dir = dir.to_string_lossy().replace('\\', "/");
	j.run(":e a.txt");
	j.run(":e b.txt");
	let ctx = egui::Context::default();
	let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0))), ..Default::default() };
	let mut out = ctx.run_ui(input, |ui| {
		egui::Panel::top("tabs").show(ui, |ui| { j.draw_tabs(ui); });
	});
	out.textures_delta.clear();
	let rect_of = |fill: egui::Color32| out.shapes.iter().find_map(|s| match &s.shape {
		egui::Shape::Rect(r) if r.fill == fill => Some(r.rect),
		_ => None,
	});
	let (open, closed) = (rect_of(j.theme.background).unwrap(), rect_of(j.theme.cborder).unwrap());
	assert!(open.height() > closed.height());                  // the current tab reaches further down
	assert_eq!(open.min.y, closed.min.y);
	assert!(open.min.x > closed.min.x);                        // b.txt is the second tab, and the current one
	// own colors for the tabs, and "default" gives the old ones back
	j.run(":color tab 111111");
	j.run(":color tabselected 222222");
	let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0))), ..Default::default() };
	let mut out = ctx.run_ui(input, |ui| {
		egui::Panel::top("tabs").show(ui, |ui| { j.draw_tabs(ui); });
	});
	out.textures_delta.clear();
	let has = |c: egui::Color32| out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == c));
	assert!(has(egui::Color32::from_rgb(0x11, 0x11, 0x11)) && has(egui::Color32::from_rgb(0x22, 0x22, 0x22)));
	j.run(":color tab default");
	j.run(":color modeedit 112233");
	assert_eq!(j.theme.modeedit, egui::Color32::from_rgb(0x11, 0x22, 0x33));
	j.run(":color tabselected default");
	assert!(j.theme.tab.is_none() && j.theme.tabselected.is_none());
	j.run(":color font default");
	assert!(j.cmd.starts_with("E:"));
}

#[test]
fn autosave_and_swap_intervals_are_bounded() {
	let mut j = new_jot();
	j.run(":set autosave");
	assert_eq!(j.autosave, Some(AUTOSAVE_DEFAULT));
	j.run(":set autosave 60");
	assert_eq!(j.autosave, Some(60));
	for bad in ["4", "3601", "0", "x", "-5"] {
		j.run(&format!(":set autosave {bad}"));
		assert!(j.cmd.starts_with("E: autosave needs"), "{bad}: {}", j.cmd);
		assert_eq!(j.autosave, Some(60));              // unchanged
	}
	j.run(":set noautosave");
	assert_eq!(j.autosave, None);
	j.run(":set swap 1");
	assert!(j.cmd.starts_with("E: swap needs"));
	assert_eq!(j.swap, None);                          // off by default
	j.run(":set swap 300");
	j.run(":set swap?");
	assert_eq!(j.cmd, "swap 300");
	j.run(":set noswap");
	j.run(":set swap?");
	assert_eq!(j.cmd, "noswap");
}

#[test]
fn keys_are_parsed_mapped_and_applied() {
	assert!(parse_key("ctrl+s").is_some() && parse_key("Ctrl+Shift+Tab").is_some() && parse_key("f5").is_some());
	assert!(parse_key("s").is_none() && parse_key("shift+f").is_none() && parse_key("ctrl+").is_none() && parse_key("ctrl+nokey").is_none());
	assert_eq!(key_label(&parse_key("Alt+Shift+PgDn").unwrap()), "alt+shift+pagedown");
	let mut j = new_jot();
	assert!(j.keymap.iter().any(|k| key_label(&k.0) == "ctrl+s" && k.1 == ":w<CR>"));
	j.map_cmd("ctrl+s :wa<CR>");                                // replaces the default
	j.map_cmd("ctrl+shift+s :w");
	let n = j.keymap.len();
	assert_eq!(j.keymap.iter().filter(|k| key_label(&k.0) == "ctrl+s").count(), 1);
	assert!(j.keymap[0].0.modifiers.shift, "the shortcut that asks for Shift is checked first");
	j.map_cmd("ctrl+s");
	assert_eq!(j.cmd, "ctrl+s :wa<CR>");
	j.map_cmd("s :w");
	assert!(j.cmd.starts_with("E: bad key s"));
	j.apply_key(":e ");                                         // no <CR>: waits in the command bar
	assert!(j.mode == Mode::Command && j.cmd == ":e " && j.caret_end);
	j.apply_key(":pwd<CR>");                                    // with <CR>: runs
	assert!(j.mode == Mode::Edit && !j.cmd.is_empty());
	j.run(":unmap ctrl+shift+s");
	assert_eq!(j.keymap.len(), n - 1);
	j.run(":mapclear");
	assert!(j.keymap.is_empty());
}

#[test]
fn the_tutor_index_points_at_its_headings_and_the_command_opens_it() {
	let lines: Vec<&str> = TUTOR.lines().collect();
	let mut n = 0;
	for l in &lines {
		// "\t3. Indenting and de-indenting lines (:54)": line 54 is "INDENTING AND DE-INDENTING LINES"
		let Some((title, num)) = l.strip_prefix('\t').and_then(|l| l.split_once(". ")).and_then(|(_, r)| r.rsplit_once(" (:")).and_then(|(t, r)| Some((t, r.strip_suffix(')')?.parse::<usize>().ok()?))) else { continue };
		assert_eq!(lines[num - 1], title.to_uppercase(), "index entry {title}");
		n += 1;
	}
	assert_eq!(n, 19);
	let mut j = new_jot();
	j.run(":tutor");
	assert!(j.docs.len() == 1 && j.ed.buf.slice_string(0, 1000).contains("playground") && !j.dirty);
	assert_eq!(j.filename, TUTOR_NAME);
	assert!(!j.write("") && j.cmd.starts_with("E: the tutor"));      // not even under another name
	assert!(!j.write("copy.txt") && !Path::new("copy.txt").exists());
	j.ed.buf.edit(0, 5, "", 0, 0, buffer::EditKind::Other);
	j.dirty = true;
	j.run(":e");                                                  // puts the text back
	assert!(j.ed.buf.slice_string(0, 1000).contains("playground") && !j.any_dirty());
	j.run(":e other.txt");                                        // another buffer next to it
	j.run(":help");
	assert!(j.docs.len() == 2 && j.cur == 0, "the open tutor is reused");
	j.run(":qa");
	assert!(j.close, "the tutor never blocks quitting");
}

#[test]
fn files_from_a_later_jot_open_as_buffers() {
	let dir = std::env::temp_dir().join("jot_incoming_test");
	std::fs::create_dir_all(&dir).unwrap();
	let (a, b) = (dir.join("a.txt"), dir.join("b b.txt"));
	std::fs::write(&a, "one").unwrap();
	std::fs::write(&b, "two").unwrap();
	let (tx, rx) = std::sync::mpsc::channel();
	let mut j = new_jot();
	j.inbox = Some(rx);
	tx.send(vec![a.to_string_lossy().into_owned(), b.to_string_lossy().into_owned()]).unwrap();
	tx.send(vec![a.to_string_lossy().into_owned()]).unwrap();   // already open: it is only switched to
	let ctx = egui::Context::default();
	let mut out = ctx.run_ui(Default::default(), |ui| j.open_incoming(ui));
	out.textures_delta.clear();
	assert_eq!(j.docs.len(), 2);
	assert!(j.ed.buf.slice_string(0, 9) == "one");
	assert!(j.filename.ends_with("a.txt") && j.docs.iter().flatten().any(|d| d.filename.ends_with("b b.txt")));
}

#[test]
fn the_start_screen_shows_until_something_is_typed_or_opened() {
	let dir = std::env::temp_dir().join("jot_splash_test");
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).unwrap();
	let mut j = new_jot();
	j.config_dir = dir.clone();
	j.start_screen(false);
	assert!(!j.splash, "a file was given: no start screen");
	j.start_screen(true);
	assert!(j.splash && j.splash_text == DEFAULT_SPLASH);
	let ctx = egui::Context::default();
	let texts = |j: &mut Jot, ctx: &egui::Context| {
		let mut out = ctx.run_ui(Default::default(), |ui| j.draw_edit_area(ui));
		out.textures_delta.clear();
		out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Text(_))).count()
	};
	assert!(texts(&mut j, &ctx) >= DEFAULT_SPLASH.lines().count(), "the text is painted");
	std::fs::write(dir.join(SPLASH_FILE), "my own\nscreen {version}").unwrap();   // customized
	j.start_screen(true);
	assert_eq!(j.splash_text, "my own\nscreen {version}");
	let on = texts(&mut j, &ctx);
	j.splash = false;
	assert_eq!(on - texts(&mut j, &ctx), 2, "two lines of text more than without it");
	j.splash = true;
	j.ed.insert("x");                                                 // typing ends it
	texts(&mut j, &ctx);
	assert!(!j.splash);
	j.run(":set nosplash");
	j.start_screen(true);
	assert!(!j.splash);
	j.run(":set splash");
	j.ed.load(Buffer::new());
	j.start_screen(true);
	assert!(j.splash);
	j.run(":e some_new_file.txt");                                    // opening ends it, even for a file that does not exist yet
	texts(&mut j, &ctx);
	assert!(!j.splash);
}

// run a command line and wait for its job to finish (what the frame loop does)
fn run_and_wait(j: &mut Jot, line: &str) {
	j.run(line);
	let ctx = egui::Context::default();
	for _ in 0..500 {
		if j.shell_job.is_none() {
			return;
		}
		j.poll_shell(&ctx);
		std::thread::sleep(Duration::from_millis(10));
	}
	panic!("the command did not finish");
}

#[test]
#[cfg(unix)]
fn bang_shows_the_output_in_a_buffer_and_r_bang_inserts_it() {
	let mut j = new_jot();
	j.work_dir = std::env::temp_dir().to_string_lossy().into_owned();
	run_and_wait(&mut j, ":!echo one; echo two 1>&2; exit 3");
	assert_eq!(j.ed.buf.slice_string(0, 999), "$ echo one; echo two 1>&2; exit 3\none\ntwo\n[exit code 3]\n");
	assert!(j.filename == NO_NAME && !j.dirty && j.docs.len() == 1, "the empty buffer you start with is filled");
	assert_eq!(j.doc_name(0), "[Output]");
	let before = j.ed.buf.slice_string(0, 999);
	j.ed.insert("typed");
	j.run(":%s/one/ONE/");
	assert_eq!(j.ed.buf.slice_string(0, 999), before, "the output buffer cannot be edited");
	assert!(j.ed.readonly);
	j.dirty = true;                                  // it never counts as unsaved work
	assert!(!j.any_dirty());
	j.run(":wa");
	assert!(j.cmd.is_empty() || !j.cmd.starts_with("E:"), "{}", j.cmd);
	j.dirty = false;
	run_and_wait(&mut j, ":!!");                                   // the last command again
	assert_eq!(j.docs.len(), 1);
	run_and_wait(&mut j, ":!printf 'x\\ny\\n'");
	assert!(j.ed.buf.slice_string(0, 999).ends_with("x\ny\n"));
	// another buffer, then back: the output buffer is reused, not a new one each time
	j.run(":e other_buffer.txt");
	assert_eq!(j.docs.len(), 2);
	run_and_wait(&mut j, ":!echo again");
	assert_eq!((j.docs.len(), j.cur), (2, 0));
	assert!(j.ed.buf.slice_string(0, 999).contains("again"));
	j.run(":e");                                                    // in the output buffer: run it again
	assert!(j.shell_job.is_some());
	let ctx = egui::Context::default();
	while j.shell_job.is_some() { j.poll_shell(&ctx); }
	// :r ! puts the output below the caret's line
	j.run(":b 2");
	j.ed.load(Buffer::from_text("first\nlast"));
	j.ed.jump_to(0);
	run_and_wait(&mut j, ":r !printf 'a\\nb\\n'");
	assert_eq!(j.ed.buf.slice_string(0, 99), "first\na\nb\nlast");
	// saved under a name, the output buffer is an ordinary file and the next :! makes a new one
	let p = std::env::temp_dir().join("jot_output_saved.txt");
	j.run(":b 1");
	j.run(&format!(":w {}", p.display()));
	assert!(p.exists() && j.output_index().is_none());
	run_and_wait(&mut j, ":!echo new");
	assert_eq!(j.docs.len(), 3);
}

#[test]
#[cfg(unix)]
fn output_shows_up_while_the_command_still_runs() {
	let mut j = new_jot();
	j.run(":!echo a$((1+1)); sleep 1; echo b$((2+2))");
	let ctx = egui::Context::default();
	let t = Instant::now();
	while !j.ed.buf.slice_string(0, 999).contains("a2") {
		assert!(t.elapsed() < Duration::from_millis(900), "nothing arrived before the command ended");
		j.poll_shell(&ctx);
		std::thread::sleep(Duration::from_millis(10));
	}
	assert!(j.shell_job.is_some() && !j.ed.buf.slice_string(0, 999).contains("b4"));
	assert_eq!(j.ed.caret, j.ed.buf.len_chars(), "the caret follows the end");
	while j.shell_job.is_some() { j.poll_shell(&ctx); std::thread::sleep(Duration::from_millis(10)); }
	assert_eq!(j.ed.buf.slice_string(0, 999), "$ echo a$((1+1)); sleep 1; echo b$((2+2))\na2\nb4\n");
	// Esc: what came so far stays, and a note says it was stopped
	j.run(":!echo k$((1+1)); sleep 30");
	let t = Instant::now();
	while !j.ed.buf.slice_string(0, 999).contains("k2") && t.elapsed() < Duration::from_secs(2) { j.poll_shell(&ctx); std::thread::sleep(Duration::from_millis(10)); }
	j.cancel_shell();
	assert!(j.ed.buf.slice_string(0, 999).ends_with("k2\n[stopped]\n"));
}

#[test]
fn take_text_keeps_split_chars_and_line_endings_together() {
	let mut p = "é".as_bytes()[..1].to_vec();                 // half of a two-byte char
	assert_eq!(take_text(&mut p, false), "");
	p.push("é".as_bytes()[1]);
	p.extend_from_slice(b"a\r");                              // a "\r" may be the start of "\r\n"
	assert_eq!(take_text(&mut p, false), "éa");
	p.extend_from_slice(b"\nb\xFFc");
	assert_eq!(take_text(&mut p, false), "\nb\u{FFFD}c");
	p.extend_from_slice(&[0xE2, 0x82]);                        // cut off for good
	assert_eq!(take_text(&mut p, true), "\u{FFFD}");
}

#[test]
#[cfg(unix)]
fn the_output_buffer_is_ignored_by_write_and_quit_commands() {
	let mut j = new_jot();
	run_and_wait(&mut j, ":!echo hi");
	j.run(":e other_buffer.txt");
	j.run(":b 1");                                   // the output buffer
	j.run(":wq");                                    // closes, no error, no file name asked for
	assert_eq!(j.docs.len(), 1);
	assert!(!j.cmd.starts_with("E:"), "{}", j.cmd);
	run_and_wait(&mut j, ":!echo again");
	j.run(":qa");
	assert!(j.close, "[Output] must not keep Jot from quitting");
}

#[test]
#[cfg(unix)]
fn commands_can_be_stopped_and_are_not_run_from_sourced_files() {
	let mut j = new_jot();
	j.run(":!sleep 30");
	assert!(j.shell_job.is_some());
	j.run(":!echo no");
	assert!(j.cmd.starts_with("E: a command is still running"));
	let t = Instant::now();
	j.cancel_shell();
	assert!(j.shell_job.is_none() && t.elapsed() < Duration::from_secs(2));
	j.source_stack.push(PathBuf::from("settings.jot"));
	j.run(":!echo no");
	assert!(j.cmd.starts_with("E: a sourced file cannot run commands") && j.shell_job.is_none());
	j.source_stack.clear();
	j.run(":!");
	assert!(j.cmd.starts_with("E: :!command"));
	j.run(":r file.txt");
	assert!(j.cmd.starts_with("E: :!command"));
	j.run(":!nonexistent_command_xyz");                          // the shell reports it: a message in the output, not a crash
	let ctx = egui::Context::default();
	while j.shell_job.is_some() { j.poll_shell(&ctx); }
	assert!(j.ed.buf.slice_string(0, 999).contains("[exit code 127]"));
}

#[test]
fn up_and_down_walk_through_the_command_history() {
	let mut j = new_jot();
	j.history = vec!["set number".into(), "ls".into()];
	j.cmd = "se".into();
	assert!(j.recall(true) && j.cmd == "ls");
	assert!(j.recall(true) && j.cmd == "set number");
	assert!(j.recall(true) && j.cmd == "set number");      // stops at the oldest
	assert!(j.recall(false) && j.cmd == "ls");
	assert!(j.recall(false) && j.cmd == "se");             // past the newest: what was typed comes back
	assert!(!j.recall(false));
	j.history.clear();
	assert!(!j.recall(true));
}

#[test]
fn a_crash_leaves_a_swap_file_that_recover_brings_back() {
	let dir = std::env::temp_dir().join("jot_swap_test");
	let _ = fs::remove_dir_all(&dir);
	fs::create_dir_all(&dir).unwrap();
	fs::write(dir.join("doc.txt"), "one\n").unwrap();
	let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");

	// session 1: edit, let the swap file be written, then "crash" (nothing is saved or cleaned up)
	let mut a = new_jot();
	a.swap = Some(SWAP_DEFAULT);      // it is off by default
	a.config_dir = dir.join("cfg");
	a.work_dir = slash(&dir);
	a.run(":e doc.txt");
	a.ed.buf.edit(0, 0, "typed ", 0, 6, buffer::EditKind::Other);
	a.dirty = true;
	a.swap_stale = true;
	a.write_swap();
	assert_eq!(fs::read_to_string(dir.join("doc.txt")).unwrap(), "one\n");   // the real file was not touched
	assert_eq!(fs::read_dir(dir.join("cfg").join("swap")).unwrap().count(), 1);

	// session 2 (another process id would be different; the files are found whatever their names)
	let mut b = new_jot();
	b.swap = Some(SWAP_DEFAULT);      // it is off by default
	b.config_dir = dir.join("cfg");
	b.work_dir = slash(&dir);
	b.check_swaps();
	assert!(b.cmd.starts_with("1 recovery file"), "{}", b.cmd);
	b.run(":recover");
	assert_eq!((b.ed.buf.slice_string(0, 99), b.dirty), ("typed one\n".to_owned(), true));
	assert!(b.filename.ends_with("doc.txt"));
	assert_eq!(b.docs.len(), 1);                       // the empty start buffer was filled
	// saving removes the swap file (this session's name for it is the same file, so nothing is left)
	b.run(":w");
	assert_eq!(fs::read_to_string(dir.join("doc.txt")).unwrap(), "typed one\n");
	assert_eq!(fs::read_dir(dir.join("cfg").join("swap")).unwrap().count(), 0);
	b.check_swaps();
	b.run(":recover!");
	assert_eq!(b.cmd, "0 recovery files deleted");

	// :recover! throws leftovers away
	a.write_swap();
	assert_eq!(a.leftover_swaps().len(), 1);
	a.run(":recover!");
	assert_eq!(a.leftover_swaps().len(), 0);
}

#[test]
fn autosave_writes_a_changed_named_file() {
	let dir = std::env::temp_dir().join("jot_autosave_test");
	let _ = fs::remove_dir_all(&dir);
	fs::create_dir_all(&dir).unwrap();
	fs::write(dir.join("f.txt"), "x\n").unwrap();
	let mut j = new_jot();
	j.swap = Some(SWAP_DEFAULT);      // it is off by default
	j.config_dir = dir.join("cfg");
	j.work_dir = dir.to_string_lossy().replace('\\', "/");
	j.run(":e f.txt");
	j.autosave_now();                                   // off: nothing happens
	j.run(":set autosave 5");
	j.autosave_now();                                   // nothing changed yet
	assert_eq!(fs::read_to_string(dir.join("f.txt")).unwrap(), "x\n");
	j.ed.buf.edit(0, 0, "A", 0, 1, buffer::EditKind::Other);
	j.dirty = true;
	j.swap_stale = true;
	j.write_swap();
	assert_eq!(fs::read_dir(dir.join("cfg").join("swap")).unwrap().count(), 1);
	j.autosave_now();
	assert_eq!(fs::read_to_string(dir.join("f.txt")).unwrap(), "Ax\n");
	assert!(!j.dirty && j.cmd.contains("autosaved"), "{}", j.cmd);
	assert_eq!(fs::read_dir(dir.join("cfg").join("swap")).unwrap().count(), 0);   // saved: no swap file
	// an unnamed buffer is never autosaved (it has nowhere to go), and a failing save turns autosave off
	let mut k = new_jot();
	k.swap = Some(SWAP_DEFAULT);      // it is off by default
	k.config_dir = dir.join("cfg");
	k.autosave = Some(5);
	k.dirty = true;
	k.autosave_now();
	assert!(k.dirty && k.autosave == Some(5));
	// a file that is not on disk yet is never created by autosave, whatever is typed in it
	k.filename = slash_path(&dir.join("new.txt"));
	k.work_dir = slash_path(&dir);
	k.ed.buf.edit(0, 0, "text", 0, 4, buffer::EditKind::Other);
	k.autosave_now();
	assert!(!dir.join("new.txt").exists() && k.dirty && k.autosave == Some(5));
	k.write("");                                        // :w makes it, and from then on autosave keeps it up to date
	assert!(dir.join("new.txt").exists());
	k.ed.buf.edit(0, 0, "A", 0, 1, buffer::EditKind::Other);
	k.dirty = true;
	k.autosave_now();
	assert_eq!(fs::read_to_string(dir.join("new.txt")).unwrap(), "Atext");
}

fn slash_path(p: &Path) -> String {
	p.to_string_lossy().replace('\\', "/")
}

#[test]
fn substitute_parses_and_replaces() {
	let p = |s: &str| parse_substitute(s);
	assert_eq!(p("/a/b/gi"), Some(("a".into(), "b".into(), "gi".into())));
	assert_eq!(p("/a/b"), Some(("a".into(), "b".into(), "".into())));
	assert_eq!(p("#a\\#b#c#"), Some(("a#b".into(), "c".into(), "".into())));
	assert_eq!(p("/a"), None);
	let re = regex::Regex::new("(o)(x)").unwrap();
	assert_eq!(substitute("oxox\r\nxo\nox", &re, "$2$1", false), ("xoox\r\nxo\nxo".to_owned(), 2));
	assert_eq!(substitute("oxox\r\nxo\nox", &re, "$2$1", true), ("xoxo\r\nxo\nxo".to_owned(), 3));
	assert_eq!(substitute("abc", &re, "_", true), ("abc".to_owned(), 0));
}

#[test]
fn pairs_are_parsed() {
	assert_eq!(parse_pairs("()[]"), Some(vec![('(', ')'), ('[', ']')]));
	assert_eq!(parse_pairs("\"\"''``").map(|p| p.len()), Some(3));
	assert_eq!(parse_pairs(DEFAULT_PAIRS).map(|p| p.len()), Some(6));
	assert_eq!(parse_pairs("<>"), Some(vec![('<', '>')]));		for bad in ["", "(", "()[", "( )", "(\t)"] {
		assert_eq!(parse_pairs(bad), None, "{bad:?}");
	}
}

#[test]
fn the_language_server_follows_the_buffer_and_answers_the_commands() {
	use serde_json::{json, Value};
	let ctx = egui::Context::default();
	let mut j = new_jot();
	let path = std::env::temp_dir().join("jot_lsp_flow").join("a.rs").to_string_lossy().replace('\\', "/");
	let (out, input) = j.lsp.attach_fake("lsp rs fakels\n");
	let sent = || -> Vec<Value> { out.try_iter().map(|o| serde_json::from_str(&o.body()).unwrap()).filter(|m: &Value| m["method"] != "workspace/didChangeConfiguration").collect() };
	j.filename = path.clone();
	j.ed.load(Buffer::from_text("fn main() {\n    let x = \u{1F600};\n}\n"));
	j.poll_lsp(&ctx);
	let m = sent();
	assert_eq!(m.len(), 1);
	assert_eq!(m[0]["method"], "textDocument/didOpen");

	j.ed.insert("//");                                   // typed: the next frame tells the server
	j.poll_lsp(&ctx);
	let m = sent();
	assert_eq!(m[0]["method"], "textDocument/didChange");
	assert_eq!(m[0]["params"]["contentChanges"][0]["text"], "//");
	let version = m[0]["params"]["textDocument"]["version"].clone();

	// a problem on the emoji (UTF-16 columns 12..14), for an old text and for this one
	let diag = |v: Value| json!({"method": "textDocument/publishDiagnostics", "params": {"uri": url::Url::from_file_path(&path).unwrap().to_string(), "version": v, "diagnostics": [
		{"range": {"start": {"line": 1, "character": 12}, "end": {"line": 1, "character": 14}}, "severity": 1, "message": "no\nemoji"}]}});
	input.send(diag(json!(1))).unwrap();
	j.poll_lsp(&ctx);
	assert!(j.ed.diagnostics.is_empty());
	input.send(diag(version)).unwrap();
	j.poll_lsp(&ctx);
	assert_eq!((j.ed.diagnostics.len(), j.ed.diagnostics[0].from, j.ed.diagnostics[0].to), (1, 12, 13));
	assert_eq!(j.ed.diag_counts(), (1, 0));
	j.run(":dn");
	assert_eq!(j.cmd, "2:13 no\nemoji");
	assert_eq!(j.ed.buf.line_col(j.ed.caret), (1, 12));

	// :hover answers into the command bar
	j.run(":hover");
	let m = sent();
	let id = m.iter().find(|m| m["method"] == "textDocument/hover").unwrap()["id"].clone();
	assert_eq!(m.iter().find(|m| m["method"] == "textDocument/hover").unwrap()["params"]["position"], json!({"line": 1, "character": 12}));
	input.send(json!({"id": id, "result": {"contents": {"kind": "markdown", "value": "```rust\nlet x\n```\nthe x"}}})).unwrap();
	j.poll_lsp(&ctx);
	assert_eq!(j.cmd, "let x the x");

	// :def lands in this file
	j.run(":def");
	let id = sent().iter().find(|m| m["method"] == "textDocument/definition").unwrap()["id"].clone();
	let uri = url::Url::from_file_path(&path).unwrap().to_string();
	input.send(json!({"id": id, "result": [{"uri": uri, "range": {"start": {"line": 2, "character": 0}, "end": {"line": 2, "character": 1}}}]})).unwrap();
	j.poll_lsp(&ctx);
	assert_eq!(j.ed.buf.line_col(j.ed.caret), (2, 0));

	// :fmt: the edit is applied, and one undo step
	j.dirty = false;
	j.run(":fmt");
	let m = sent();
	let f = m.iter().find(|m| m["method"] == "textDocument/formatting").unwrap();
	assert_eq!(f["params"]["options"]["tabSize"], 4);
	input.send(json!({"id": f["id"], "result": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}, "newText": ""}]})).unwrap();
	j.poll_lsp(&ctx);
	assert!(j.dirty && j.ed.buf.slice_string(0, 7) == "fn main");
	assert_eq!(j.cmd, "formatted");
	j.ed.buf.undo();
	assert!(j.ed.buf.slice_string(0, 9).starts_with("//fn main"));

	// :diag lists in the output buffer, which is not followed
	j.run(":diag");
	assert!(j.ed.buf.slice_string(0, 999).contains("a.rs:2:13: E no emoji"));
	j.poll_lsp(&ctx);
	assert!(sent().iter().all(|m| m["method"] != "textDocument/didClose"));   // [No Name] was never opened; a.rs is parked, still open

	// :lsp, and off: the servers are stopped and the problems go
	j.run(":lsp");
	assert!(j.cmd.contains("fake") || j.cmd.contains("followed") || j.cmd.contains("no language"), "{}", j.cmd);
	j.run(":set nolsp");
	j.poll_lsp(&ctx);
	assert!(j.docs.iter().flatten().all(|d| d.ed.diagnostics.is_empty()) && !j.docs.iter().flatten().any(|d| d.ed.buf.tracking()));
	j.run(":def");
	assert!(j.cmd.starts_with("E: lsp:"));
	j.run(":lsp nonsense");
	assert!(j.cmd.starts_with("E: Wrong argument"));
}

#[test]
fn completion_asks_the_server_and_opens_the_list_for_the_word() {
	use serde_json::{json, Value};
	let ctx = egui::Context::default();
	let mut j = new_jot();
	let path = std::env::temp_dir().join("jot_lsp_comp").join("a.rs").to_string_lossy().replace('\\', "/");
	let (out, input) = j.lsp.attach_fake("lsp rs fakels\n");
	let sent = || -> Vec<Value> { out.try_iter().map(|o| serde_json::from_str(&o.body()).unwrap()).collect() };
	j.filename = path;
	j.ed.load(Buffer::from_text("let x = fo"));
	j.ed.jump_to(10);
	j.poll_lsp(&ctx);
	sent();
	j.lsp_complete(true);
	let m = sent();
	assert_eq!(m[0]["method"], "textDocument/completion");
	assert_eq!(m[0]["params"]["position"], json!({"line": 0, "character": 10}));
	let items = json!([{"label": "foo(…)", "kind": 3, "filterText": "foo", "textEdit": {"newText": "foo()"}}, {"label": "bar", "kind": 6}]);
	input.send(json!({"id": m[0]["id"], "result": items})).unwrap();
	j.lsp_complete(false);                     // a newer request: the first answer is out of date
	let m2 = sent();
	input.send(json!({"id": m2[0]["id"], "result": items})).unwrap();
	j.poll_lsp(&ctx);
	assert!(j.ed.close_completion(), "the list is open, with only what matches 'fo'");
	// the answer for a word that was left meanwhile is not shown
	j.lsp_complete(false);
	let id = sent()[0]["id"].clone();
	j.ed.jump_to(0);
	input.send(json!({"id": id, "result": items})).unwrap();
	j.poll_lsp(&ctx);
	assert!(!j.ed.close_completion());
	// nothing to show: Ctrl+Space says so
	j.ed.jump_to(10);
	j.lsp_complete(true);
	let id = sent()[0]["id"].clone();
	input.send(json!({"id": id, "result": []})).unwrap();
	j.poll_lsp(&ctx);
	assert!(j.cmd.starts_with("no completions: the server sent none"), "{}", j.cmd);
	j.run(":complete");
	assert_eq!(j.ed.comp_request, Some(true));
	assert_eq!(comp_kind(3), 'f');
}

#[test]
fn set_lsplog_is_off_until_asked_and_names_the_file() {
	let mut j = new_jot();
	let dir = std::env::temp_dir().join("jot_lsplog_set");
	std::fs::create_dir_all(&dir).unwrap();
	let _ = std::fs::remove_file(dir.join(lsp::LOG_FILE));
	j.config_dir = dir.clone();
	j.run(":set lsplog?");
	assert_eq!(j.cmd, "nolsplog");
	assert!(!dir.join(lsp::LOG_FILE).exists());
	j.run(":set lsplog");
	assert!(j.cmd.contains("lsp.log") && dir.join(lsp::LOG_FILE).exists(), "{}", j.cmd);
	j.run(":set lsplog?");
	assert_eq!(j.cmd, "lsplog");
	j.run(":set nolsplog");
	j.run(":set lsplog?");
	assert_eq!(j.cmd, "nolsplog");
}
