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
	assert_eq!(j.theme.syntax[0], rgb(0x11, 0x22, 0x33));
	j.run(":color function 445566");
	assert_eq!(j.theme.syntax[syntax::GROUPS.iter().position(|g| *g == "function").unwrap()], rgb(0x44, 0x55, 0x66));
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
fn bd_takes_a_buffer_like_b() {
	let dir = std::env::temp_dir().join("jot_bd_test");
	fs::create_dir_all(&dir).unwrap();
	let mut j = new_jot();
	j.work_dir = dir.to_string_lossy().replace('\\', "/");
	j.config_dir = dir.join("config");
	for n in ["a.txt", "b.txt", "c.txt", "d.md"] {
		fs::write(dir.join(n), n).unwrap();
		j.run(&format!(":e {n}"));
	}
	let names = |j: &Jot| (0..j.docs.len()).map(|i| j.doc_name(i)).collect::<Vec<_>>().join(" ");
	for command in ["bd", "bd!", "bdelete", "bdelete!"] {
		j.cmd = format!(":{command} ");
		j.build_hits();
		assert_eq!(j.hits, ["a.txt", "b.txt", "c.txt", "d.md"]);
	}
	for (arg, says) in [("9", "E: No buffer matching 9"), ("0", "E: No buffer matching 0"), ("zzz", "E: No buffer matching zzz"), ("txt", "E: More than one buffer matches txt")] {
		j.run(&format!(":bd {arg}"));
		assert_eq!((j.cmd.as_str(), j.docs.len()), (says, 4));
	}
	// one before the current buffer, which stays the current one
	j.run(":bd 1");
	assert_eq!((names(&j).as_str(), j.doc_name(j.cur).as_str()), ("b.txt c.txt d.md", "d.md"));
	// changes in another buffer: refused, and thrown away with its recovery file
	j.run(":b c");
	j.ed.insert("+");
	(j.dirty, j.swap, j.swap_stale) = (true, Some(1), true);
	j.run(":b b");
	let swap = j.swap_path(&j.doc_path(1), j.doc_id(1));
	j.disk.wait();
	assert!(swap.is_file());
	j.run(":bd c.txt");
	assert_eq!((j.cmd.as_str(), j.docs.len()), ("No write since last change", 3));
	j.run(":bd! c.txt");
	j.disk.wait();
	assert_eq!((names(&j).as_str(), j.cur, swap.exists()), ("b.txt d.md", 0, false));
	// the current one by its name, and then without one
	j.run(":bd b");
	assert_eq!((names(&j).as_str(), j.close), ("d.md", false));
	j.run(":bd");
	assert_eq!((names(&j).as_str(), j.close), (NO_NAME, false));
}

#[test]
#[cfg(unix)]
fn bd_closes_a_terminal_by_number_and_not_the_one_in_the_panel() {
	let mut j = new_jot();
	j.ed.insert("text");
	run_and_wait(&mut j, ":term full echo one");
	j.run(":b 1");
	run_and_wait(&mut j, ":!echo two");
	assert_eq!((j.docs.len(), j.panel.panes.len()), (2, 2));
	j.panel.focus = true;
	j.run(":bd 2");                                   // the terminal in a buffer ends with it
	assert_eq!((j.docs.len(), j.cur, j.panel.panes.len(), j.panel.focus), (1, 0, 1, true));
	j.run(":bd 1");                                   // the buffer, though a terminal has the keyboard
	assert_eq!((j.ed.buf.len_chars(), j.panel.panes.len()), (0, 1));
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
	let at = |key: &str| j.keymap.iter().position(|k| key_label(&k.0) == key).unwrap();
	assert!(at("ctrl+shift+s") < at("ctrl+s"), "the shortcut that asks for Shift is checked first");
	j.map_cmd("ctrl+s");
	assert_eq!(j.cmd, "ctrl+s :wa<CR>");
	j.map_cmd("s :w");
	assert!(j.cmd.starts_with("E: bad key s"));
	j.apply_key(":e ");                                         // no <CR>: waits in the command bar
	assert!(j.mode == Mode::Command && j.cmd == ":e ");
	j.apply_key(":pwd<CR>");                                    // with <CR>: runs
	assert!(j.mode == Mode::Edit && !j.cmd.is_empty());
	j.run(":unmap ctrl+shift+s");
	assert_eq!(j.keymap.len(), n - 1);
	j.run(":mapclear");
	assert!(j.keymap.is_empty());
}

#[test]
fn chords_are_parsed_and_mapped() {
	let mut j = new_jot();
	let n = j.keymap.len();
	let text = |j: &Jot, key: &str| j.keymap.iter().find(|k| key_label(&k.0) == key).map(|k| k.1.clone());
	assert_eq!(j.host("map", "Ctrl+Shift+G  a", ":! git add .<CR>"), None);
	j.run(":map ctrl+k ctrl+b shift+c :e x : y");
	j.run(":map ctrl+k slash /");
	assert_eq!(j.cmd, "");
	assert_eq!(text(&j, "ctrl+shift+g a").unwrap(), ":! git add .<CR>");
	assert_eq!(text(&j, "ctrl+k ctrl+b shift+c").unwrap(), ":e x : y");
	assert_eq!(text(&j, "ctrl+k slash").unwrap(), "/");
	j.run(":map ctrl+shift+g a");                               // shows it
	assert_eq!(j.cmd, "ctrl+shift+g a :! git add .<CR>");
	// what worked before chords
	j.run(":map ctrl+l :e a :b");
	j.run(":map ctrl+j some text");
	assert_eq!((text(&j, "ctrl+l").unwrap().as_str(), text(&j, "ctrl+j").unwrap().as_str()), (":e a :b", "some text"));
	// a shortcut and the start of a chord exclude each other
	assert_eq!(j.host("map", "ctrl+s a", ":w<CR>").unwrap(), "ctrl+s is a shortcut, so it cannot start ctrl+s a (:unmap ctrl+s first)");
	assert!(j.host("map", "ctrl+shift+g", ":w<CR>").unwrap().starts_with("ctrl+shift+g starts the chord ctrl+shift+g a,"));
	assert_eq!(j.host("map", "ctrl+shift+g a", ":w<CR>"), None);   // the same chord is replaced
	assert_eq!(j.keymap.len(), n + 5);
	j.run(":unmap ctrl+shift+g a");
	assert_eq!(j.host("map", "ctrl+shift+g", ":w<CR>"), None);
	for (bad, says) in [("ctrl+shift+g+a", ": write ctrl+shift+g a for"), ("ctrl+g+shift+a", ": write ctrl+g shift+a for"), ("a ctrl+b", "needs ctrl or alt"), ("ctrl+k nokey", "needs ctrl or alt"), ("ctrl++", "needs ctrl or alt"), ("", "needs ctrl or alt")] {
		let e = j.host("map", bad, ":w<CR>").unwrap();
		assert!(e.starts_with(&format!("bad key {bad}:")) && e.contains(says), "{e}");
	}
}

#[test]
fn the_tutor_index_points_at_its_headings_and_the_command_opens_it() {
	let lines: Vec<&str> = TUTOR.lines().collect();
	let mut count = 0;
	for l in &lines {
		// "\t3. [Indenting and de-indenting lines](*indenting*)": one line is "INDENTING AND DE-INDENTING LINES *indenting*"
		let Some((n, title, name)) = l.strip_prefix('\t').and_then(|l| l.split_once(". [")).and_then(|(n, r)| {
			let (title, name) = r.strip_suffix("*)")?.split_once("](*")?;
			Some((n.parse::<usize>().ok()?, title, name))
		}) else { continue };
		count += 1;
		assert_eq!(n, count, "index entry {title}");
		assert_eq!(lines.iter().filter(|l| l.ends_with(&format!(" *{name}*")) && l.to_uppercase().starts_with(&title.to_uppercase())).count(), 1, "index entry {title}");
	}
	assert_eq!(count, 21);
	// "\t\t8.2 [Fonts](*fonts*)" is the line "8.2 Fonts *fonts*", and they are in the order of the text
	let mut at = 0;
	let subs: Vec<String> = lines.iter().filter_map(|l| Some(l.strip_prefix("\t\t")?.strip_suffix("*)")?.split_once(" [")?)).filter(|(n, _)| n.contains('.')).map(|(n, r)| {
		let (title, name) = r.split_once("](*").unwrap();
		format!("{n} {title} *{name}*")
	}).collect();
	for s in &subs {
		let i = lines.iter().position(|l| l == s).unwrap_or_else(|| panic!("no line {s}"));
		assert!(i > at && lines[i - 1].is_empty(), "{s}");
		at = i;
	}
	let headings = lines.iter().filter(|l| l.starts_with(|c: char| c.is_ascii_digit()) && links::scan(l).anchor.is_some()).count();
	assert!(subs.len() > 20 && headings == subs.len(), "{} in the index, {headings} in the text", subs.len());
	let mut j = new_jot();
	j.run(":tutor");
	assert!(j.docs.len() == 1 && j.ed.buf.slice_string(0, 1000).contains("playground") && !j.dirty);
	assert_eq!(j.filename, TUTOR_NAME);
	assert!(!j.write("") && j.cmd.starts_with("E: a help page"));      // not even under another name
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
	assert!(j.open_incoming() && !j.open_incoming());
	assert_eq!(j.docs.len(), 2);
	assert!(j.ed.buf.slice_string(0, 9) == "one");
	assert!(j.filename.ends_with("a.txt") && j.docs.iter().flatten().any(|d| d.filename.ends_with("b b.txt")));
}

// run a command line and wait for its job to finish (what the frame loop does)
fn run_and_wait(j: &mut Jot, line: &str) {
	j.run(line);
	let ctx = Wake::default();
	for _ in 0..1000 {
		j.poll_shell(&ctx);
		j.poll_terminals();
		if j.shell_job.is_none() && j.term().is_none_or(|t| t.exit().is_some()) {
			return;
		}
		std::thread::sleep(Duration::from_millis(10));
	}
	panic!("the command did not finish");
}

fn term_text(j: &Jot) -> String {
	j.term().expect("a terminal has the keyboard").text()
}

#[test]
#[cfg(unix)]
fn bang_runs_in_the_panel_and_r_bang_inserts_the_output() {
	let mut j = new_jot();
	j.work_dir = std::env::temp_dir().to_string_lossy().into_owned();
	j.ed.load(Buffer::from_text("first\nlast"));
	run_and_wait(&mut j, ":!echo one; echo two 1>&2; test -t 1 && echo tty; exit 3");
	assert_eq!(term_text(&j), "one\ntwo\ntty\n[exit code 3]\n");
	assert!(j.cmd.contains(": exit code 3 (Enter goes on"), "{}", j.cmd);
	assert!(j.docs.len() == 1 && j.ed.buf.len_chars() == 10, "the text is not touched");
	assert!(j.panel.focused().unwrap().title().starts_with("1 !echo one"));
	run_and_wait(&mut j, ":!!");                                   // the last command again, in the same place
	assert_eq!((j.panel.panes.len(), term_text(&j).as_str()), (1, "one\ntwo\ntty\n[exit code 3]\n"));
	run_and_wait(&mut j, ":!echo again");
	assert_eq!((j.panel.panes.len(), term_text(&j).as_str()), (1, "again\n"));
	j.run("/ag");
	assert_eq!(j.term().unwrap().selected_text().as_deref(), Some("ag"));
	j.run("/nothing");
	assert!(j.cmd.starts_with("E:"), "{}", j.cmd);
	run_and_wait(&mut j, ":e");                                     // in a terminal: run it again
	assert_eq!(term_text(&j), "again\n");
	// :w saves what the terminal shows, under a name that has to be given; the file of the text is another matter
	let p = std::env::temp_dir().join("jot_terminal_saved.txt");
	let mine = std::env::temp_dir().join("jot_not_the_terminal.txt").to_string_lossy().into_owned();
	j.filename = mine.clone();
	j.run(&format!(":w {}", p.display()));
	assert_eq!(fs::read_to_string(&p).unwrap(), "again\n");
	assert!(j.term().is_some() && j.filename == mine);
	j.run(":w");
	assert!(j.cmd.starts_with("E:") && !Path::new(&mine).exists());
	let _ = fs::remove_file(&p);
	// back in the text: :r ! puts the output below the caret's line
	j.panel.focus = false;
	j.ed.jump_to(0);
	run_and_wait(&mut j, ":r !printf 'a\\nb\\n'");
	assert_eq!(j.ed.buf.slice_string(0, 99), "first\na\nb\nlast");
}

#[test]
#[cfg(unix)]
fn the_panel_holds_several_terminals_and_is_toggled() {
	fn on_screen(j: &Jot) -> Vec<usize> {
		j.panel.visible().map(|p| p.n).collect()
	}
	let focused = |j: &Jot| j.panel.focused().map(|p| p.n);
	let mut j = new_jot();
	j.run(":term");                                                 // the first time it starts a shell
	assert_eq!((on_screen(&j), focused(&j)), (vec![1], Some(1)));
	j.run(":!sleep 30");
	run_and_wait(&mut j, ":!echo next");
	assert_eq!((on_screen(&j), focused(&j)), (vec![1, 2, 3], Some(3)), "those that run are left alone");
	run_and_wait(&mut j, ":!echo more");
	assert_eq!(on_screen(&j), [1, 2, 3], "one that ended is used again");
	j.run(":term");
	assert_eq!((on_screen(&j), focused(&j)), (vec![], None));
	assert!(j.panel.panes.len() == 3 && j.panel.get(2).unwrap().term.exit().is_none(), "what is hidden goes on");
	j.run(":term");
	assert_eq!((on_screen(&j), focused(&j)), (vec![1, 2, 3], Some(3)), "all of them are back");
	j.run(":term 2");
	assert_eq!((on_screen(&j), focused(&j)), (vec![1, 3], Some(3)));
	j.run(":term");
	j.run(":term");
	assert_eq!(on_screen(&j), [1, 3], "one that was hidden by itself stays hidden");
	j.run(":term");
	j.run(":term 2");
	assert_eq!((on_screen(&j), focused(&j)), (vec![2], Some(2)), "only the one that was asked for");
	j.run(":e");
	assert!(j.cmd.starts_with("E: a command is still running"));
	j.run(":q");                                                     // stops it, and it was the last one on screen
	assert!(!j.close && j.docs.len() == 1 && j.panel.panes.len() == 2 && focused(&j).is_none());
	j.run(":term");
	assert_eq!(on_screen(&j), [1, 3], "with nothing to bring back, all come");
	j.run(":term 5");
	j.run(":term new");
	assert_eq!((on_screen(&j), focused(&j)), (vec![1, 2, 3, 5], Some(2)), "the lowest free number");
	j.panel.step(true);
	assert_eq!(focused(&j), Some(3));
	j.panel.step(false);
	j.panel.step(false);
	j.panel.step(false);
	assert_eq!(focused(&j), Some(1), "it stops at the end");
	j.run(":e other_buffer.txt");
	assert!(focused(&j).is_none() && on_screen(&j).len() == 4, "a file is opened in the text, and gets the keyboard");
	j.run(":!");
	assert_eq!(focused(&j), Some(1), ":! goes to the first shell");
	j.term().unwrap().input("exit\r");
	let t = Instant::now();
	while j.panel.get(1).is_some() {
		assert!(t.elapsed() < Duration::from_secs(10), "the shell did not end");
		j.poll_terminals();
		std::thread::sleep(Duration::from_millis(10));
	}
	assert!(focused(&j) == Some(2) && j.cmd.starts_with("shell 1 ended"), "its neighbor gets the keyboard");
	for bad in [":term x", ":term 0", ":set termsize 0"] {
		j.run(bad);
		assert!(j.cmd.starts_with("E:"), "{bad}");
	}
	j.run(":set termsize 20");
	assert_eq!(j.panel.rows, 20);
}

#[test]
#[cfg(unix)]
fn terminals_are_cycled_and_killed_and_go_on_with_a_shell() {
	let mut j = new_jot();
	let state = |j: &Jot| (j.panel.visible().map(|p| p.n).collect::<Vec<_>>(), j.panel.focused().map(|p| p.n));
	j.run(":term");
	j.run(":term");
	run_and_wait(&mut j, ":!printf 'one\\ntwo'");                    // the panel was closed: only this one shows
	assert_eq!(state(&j), (vec![2], Some(2)));
	j.panel.cycle(true);
	assert_eq!(state(&j), (vec![1], Some(1)), "wraps around, and shows the one that was hidden");
	j.panel.cycle(false);
	assert_eq!(state(&j), (vec![2], Some(2)));
	// a shell takes over from the command, below its output
	j.go_on();
	j.term().unwrap().input("echo $((40+2))\r");
	let t = Instant::now();
	while !term_text(&j).lines().any(|l| l.trim() == "42") {
		assert!(t.elapsed() < Duration::from_secs(10), "{}", term_text(&j));
		j.poll_terminals();
		std::thread::sleep(Duration::from_millis(10));
	}
	assert!(term_text(&j).starts_with("one\ntwo\n"), "{}", term_text(&j));
	run_and_wait(&mut j, ":!echo next");
	assert_eq!(state(&j), (vec![2, 3], Some(3)), "it is a shell now, and left alone");
	j.run(":kill");
	assert_eq!((state(&j), j.cmd.as_str()), ((vec![2], Some(2)), "terminal 3 closed"));
	j.panel.focus = false;
	j.run(":kill");
	assert_eq!((state(&j), j.panel.panes.len()), ((vec![], None), 1), "from the text: the last one used");
	j.run(":kill");
	assert!(j.cmd.starts_with("no terminal") && j.panel.panes.len() == 1);
	j.run(":kill 7");
	assert!(j.cmd.starts_with("E:"));
	j.run(":term full");
	j.run(":kill all");
	assert!(j.panel.panes.is_empty() && j.full.is_none() && j.docs.len() == 1 && !j.close);
}

#[test]
#[cfg(unix)]
fn a_terminal_can_be_a_buffer() {
	let mut j = new_jot();
	j.ed.load(Buffer::from_text("text"));
	run_and_wait(&mut j, ":term full echo one; exit 3");
	assert_eq!((term_text(&j).as_str(), j.docs.len(), j.cur), ("one\n[exit code 3]\n", 2, 1));
	assert!(!j.panel.is_visible() && j.doc_name(1) == "1 !echo one; exit 3 (exit code 3)", "{}", j.doc_name(1));
	run_and_wait(&mut j, ":e");                                     // runs again, in its place
	assert_eq!((term_text(&j).as_str(), j.docs.len(), j.panel.panes.len()), ("one\n[exit code 3]\n", 2, 1));
	j.run(":r !echo no");
	assert!(j.shell_job.is_none(), "there is no text to put it in");
	// the panel is another matter: it opens below, and leaves the buffer alone
	run_and_wait(&mut j, ":!echo two");
	assert_eq!((term_text(&j).as_str(), j.panel.panes.len()), ("two\n", 2));
	j.run(":term");
	assert_eq!(term_text(&j), "one\n[exit code 3]\n", "without the panel the keyboard is in the buffer");
	j.run(":term");
	assert_eq!((j.panel.visible().count(), j.panel.focused().map(|p| p.n)), (1, Some(2)));
	// out of the panel, and by its number
	j.run(":term full 2");
	assert!(j.docs.len() == 3 && j.full == Some(2) && !j.panel.is_visible());
	j.run(":b 1");
	assert!(j.term().is_none() && j.ed.buf.len_chars() == 4);
	j.run(":term 1");
	assert_eq!((j.cur, j.full), (1, Some(1)));
	j.run(":bn");
	j.run(":q");
	assert!(!j.close && j.docs.len() == 2 && j.panel.get(2).is_none());
	j.run(":wa");
	assert!(!j.any_dirty() && !j.cmd.starts_with("E:"), "{}", j.cmd);
	// a shell that ends takes its buffer along, wherever you are, and leaves a command that is being typed alone
	for here in [true, false] {
		j.run(":term full");
		let n = j.full.unwrap();
		let docs = j.docs.len();
		j.term().unwrap().input("exit\r");
		if !here { j.run(":b 1") }
		j.set_mode(Mode::Command);
		j.cmd = ":half".to_owned();
		let t = Instant::now();
		while j.panel.get(n).is_some() {
			assert!(t.elapsed() < Duration::from_secs(10), "the shell did not end");
			j.poll_terminals();
			std::thread::sleep(Duration::from_millis(10));
		}
		assert_eq!((j.docs.len(), j.cmd.as_str()), (docs - 1, ":half"));
		j.set_mode(Mode::Edit);
	}
	assert!(j.cur == 0 && j.ed.buf.len_chars() == 4);
	// the empty buffer you start with is used, and the last one quits
	let mut j = new_jot();
	run_and_wait(&mut j, ":term full echo hi");
	assert_eq!(j.docs.len(), 1);
	j.run(":q");
	assert!(j.close);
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
fn a_terminal_is_closed_by_wq_and_does_not_keep_jot_from_quitting() {
	let mut j = new_jot();
	run_and_wait(&mut j, ":!echo hi");
	// :wa and autosave are about the files, also while a terminal has the keyboard
	let p = std::env::temp_dir().join("jot_wa_beside_a_terminal.txt");
	fs::write(&p, "old").unwrap();
	j.filename = p.to_string_lossy().into_owned();
	for (text, auto) in [("by hand", false), ("by itself", true)] {
		j.ed.load(Buffer::from_text(text));
		j.ed.buf.disk = buffer::stamp(&p);           // as if it had been opened
		j.dirty = true;
		if auto { j.autosave = Some(30); j.autosave_now(); j.poll_save(true) } else { j.run(":wa") }
		assert_eq!((fs::read_to_string(&p).unwrap().as_str(), j.dirty), (text, false));
		assert!(j.term().is_some() && !j.cmd.starts_with("E:"), "{}", j.cmd);
	}
	let _ = fs::remove_file(&p);
	j.run(":wq");                                    // no file name asked for
	assert!(j.panel.panes.is_empty() && !j.close && !j.cmd.starts_with("E:"), "{}", j.cmd);
	j.run(":!sleep 30");
	j.run(":qa");
	assert!(j.close);
}

#[test]
#[cfg(unix)]
fn inserting_commands_can_be_stopped_and_nothing_runs_from_sourced_files() {
	let mut j = new_jot();
	j.run(":r !sleep 30");
	assert!(j.shell_job.is_some());
	j.run(":r !echo no");
	assert!(j.cmd.starts_with("E: a command is still running"));
	let t = Instant::now();
	j.cancel_shell();
	assert!(j.shell_job.is_none() && t.elapsed() < Duration::from_secs(2));
	j.source_stack.push(PathBuf::from("settings.lua"));
	for line in [":!echo no", ":!", ":term", ":term new", ":term 3", ":term full", ":term full echo no", ":kill", ":r !echo no"] {
		j.run(line);
		assert!(j.cmd.starts_with("E: a sourced file cannot run commands") && j.shell_job.is_none() && j.panel.panes.is_empty());
	}
	j.source_stack.clear();
	j.last_shell.clear();
	j.run(":!!");
	assert!(j.cmd.starts_with("E: :!command"));
	j.run(":r !");
	assert!(j.cmd.starts_with("E: :!command"));
	j.run(":r file.txt");
	assert!(j.cmd.starts_with("E: :!command"));
	run_and_wait(&mut j, ":!nonexistent_command_xyz");              // the shell reports it: a message in the terminal, not a crash
	assert!(term_text(&j).contains("[exit code 127]"));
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
	a.write_swap(); a.disk.wait();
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
	b.disk.wait();
	assert_eq!(fs::read_dir(dir.join("cfg").join("swap")).unwrap().count(), 0);
	b.check_swaps();
	b.run(":recover!");
	assert_eq!(b.cmd, "0 recovery files deleted");

	// :recover! throws leftovers away
	a.write_swap(); a.disk.wait();
	assert_eq!(a.leftover_swaps().len(), 1);
	a.run(":recover!");
	assert_eq!(a.leftover_swaps().len(), 0);
}

#[test]
fn recover_opens_the_copy_of_a_save_that_a_crash_cut_off() {
	let dir = std::env::temp_dir().join("jot_cut_off_save");
	let _ = fs::remove_dir_all(&dir);
	fs::create_dir_all(dir.join("cfg").join("swap")).unwrap();
	let path = dir.join("doc.txt");
	let mut j = new_jot();
	j.config_dir = dir.join("cfg");
	j.work_dir = slash_path(&dir);
	let (copy, head) = j.save_copy(&path, Format::default());
	fs::write(&copy, format!("{head}the whole\ntext\n")).unwrap();
	std::thread::sleep(Duration::from_millis(20));
	fs::write(&path, "the wh").unwrap();                 // what the crash left
	j.check_swaps();
	assert!(j.cmd.starts_with("1 recovery file"), "{}", j.cmd);
	j.run(":recover");
	assert_eq!((j.ed.buf.slice_string(0, 99), j.dirty), ("the whole\ntext\n".to_owned(), true));
	j.run(":w!");
	assert_eq!(fs::read_to_string(&path).unwrap(), "the whole\ntext\n");
	assert_eq!(j.leftover_swaps().len(), 0);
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
	j.autosave_now(); j.poll_save(true);                                   // off: nothing happens
	j.run(":set autosave 5");
	j.autosave_now(); j.poll_save(true);                                   // nothing changed yet
	assert_eq!(fs::read_to_string(dir.join("f.txt")).unwrap(), "x\n");
	j.ed.buf.edit(0, 0, "A", 0, 1, buffer::EditKind::Other);
	j.dirty = true;
	j.swap_stale = true;
	j.write_swap(); j.disk.wait();
	assert_eq!(fs::read_dir(dir.join("cfg").join("swap")).unwrap().count(), 1);
	j.autosave_now(); j.poll_save(true);
	assert_eq!(fs::read_to_string(dir.join("f.txt")).unwrap(), "Ax\n");
	assert!(!j.dirty && j.cmd.contains("autosaved"), "{}", j.cmd);
	j.disk.wait();
	assert_eq!(fs::read_dir(dir.join("cfg").join("swap")).unwrap().count(), 0);   // saved: no swap file
	// an unnamed buffer is never autosaved (it has nowhere to go), and a failing save turns autosave off
	let mut k = new_jot();
	k.swap = Some(SWAP_DEFAULT);      // it is off by default
	k.config_dir = dir.join("cfg");
	k.autosave = Some(5);
	k.dirty = true;
	k.autosave_now(); k.poll_save(true);
	assert!(k.dirty && k.autosave == Some(5));
	// a file that is not on disk yet is never created by autosave, whatever is typed in it
	k.filename = slash_path(&dir.join("new.txt"));
	k.work_dir = slash_path(&dir);
	k.ed.buf.edit(0, 0, "text", 0, 4, buffer::EditKind::Other);
	k.autosave_now(); k.poll_save(true);
	assert!(!dir.join("new.txt").exists() && k.dirty && k.autosave == Some(5));
	k.write("");                                        // :w makes it, and from then on autosave keeps it up to date
	assert!(dir.join("new.txt").exists());
	k.ed.buf.edit(0, 0, "A", 0, 1, buffer::EditKind::Other);
	k.dirty = true;
	k.autosave_now(); k.poll_save(true);
	assert_eq!(fs::read_to_string(dir.join("new.txt")).unwrap(), "Atext");
}

fn read_text(p: &Path) -> String {
	fs::read_to_string(p).unwrap()
}

fn type_text(j: &mut Jot, t: &str) {
	j.ed.buf.edit(0, 0, t, 0, t.len(), buffer::EditKind::Other);
	j.dirty = true;
}

// f.txt is open, and only "x" is in it
fn outside(name: &str) -> (Jot, PathBuf) {
	let dir = std::env::temp_dir().join(name);
	let _ = fs::remove_dir_all(&dir);
	fs::create_dir_all(&dir).unwrap();
	fs::write(dir.join("f.txt"), "x\n").unwrap();
	let mut j = new_jot();
	j.config_dir = dir.join("cfg");
	j.work_dir = slash_path(&dir);
	j.run(":e f.txt");
	(j, dir)
}

#[test]
fn saving_never_overwrites_what_another_program_wrote_unless_forced() {
	let (mut j, dir) = outside("jot_outside_test");
	let (f, g) = (dir.join("f.txt"), dir.join("g.txt"));
	for t in ["a", "b"] {                             // Jot's own saves are not outside changes
		type_text(&mut j, t);
		j.run(":w");
		assert!(!j.dirty, "{}", j.cmd);
	}
	assert_eq!(read_text(&f), "bax\n");

	// every way to save refuses, and leaves the file, the text and the buffer alone
	fs::write(&f, "from outside\n").unwrap();
	type_text(&mut j, "c");
	j.autosave = Some(5);
	for cmd in [":w", ":w f.txt", ":wq", ":wa", ":wqa", ":xa", "autosave"] {
		j.cmd.clear();
		if cmd == "autosave" { j.autosave_now(); j.poll_save(true) } else { j.run(cmd) }
		assert!(j.cmd.starts_with("E: not saved, another program changed it") && j.cmd.ends_with("\"f.txt\""), "{cmd}: {}", j.cmd);
		assert!(j.dirty && !j.close && j.docs.len() == 1, "{cmd}");
		assert_eq!((read_text(&f).as_str(), j.ed.buf.slice_string(0, 99).as_str()), ("from outside\n", "cbax\n"), "{cmd}");
	}
	assert_eq!(j.autosave, Some(5), "autosave goes on for the other files");
	j.run(":w g.txt");                                // a copy is fine, and does not count as saving f.txt
	assert_eq!(read_text(&g), "cbax\n");
	j.run(":w");
	assert!(j.cmd.starts_with("E:") && read_text(&f) == "from outside\n");
	j.run(":w!");
	assert!(!j.dirty && read_text(&f) == "cbax\n", "{}", j.cmd);
	type_text(&mut j, "d");
	j.run(":w");                                      // and from then on it is an ordinary file again
	assert_eq!(read_text(&f), "dcbax\n");

	// the other forced ones, and :e! which takes the version on disk
	for cmd in [":wa!", ":e!"] {
		fs::write(&f, "outside, once more\n").unwrap();
		type_text(&mut j, "e");
		j.run(cmd);
		assert!(!j.dirty, "{cmd}: {}", j.cmd);
		type_text(&mut j, "f");
		j.run(":w");
		assert!(!j.dirty, "{cmd}: {}", j.cmd);
	}
	assert_eq!(read_text(&f), "foutside, once more\n");
	fs::remove_file(&f).unwrap();                     // deleted: nothing to lose, it is written again
	j.run(":w");
	assert_eq!(read_text(&f), "foutside, once more\n");
}

#[test]
fn a_file_that_another_program_made_or_wrote_since_is_not_overwritten() {
	let (mut j, dir) = outside("jot_outside_new_test");
	let f = dir.join("f.txt");
	// a new file that somebody else made first
	j.run(":e new.txt");
	type_text(&mut j, "mine");
	fs::write(dir.join("new.txt"), "theirs").unwrap();
	j.run(":w");
	assert!(j.cmd.starts_with("E:") && read_text(&dir.join("new.txt")) == "theirs", "{}", j.cmd);
	j.run(":wq!");
	assert!(j.docs.len() == 1 && read_text(&dir.join("new.txt")) == "mine", "{}", j.cmd);

	// text recovered after a crash, when the file was written after the recovery file
	j.swap = Some(SWAP_DEFAULT);
	type_text(&mut j, "lost ");
	j.swap_stale = true;
	j.write_swap(); j.disk.wait();
	std::thread::sleep(Duration::from_millis(50));
	fs::write(&f, "later").unwrap();
	let mut k = new_jot();
	k.config_dir = dir.join("cfg");
	k.run(":recover");
	k.run(":w");
	assert!(k.dirty && k.cmd.starts_with("E: not saved, another program") && read_text(&f) == "later", "{}", k.cmd);
}

#[test]
fn saving_under_a_name_that_is_taken_asks_for_the_bang() {
	let dir = std::env::temp_dir().join("jot_taken_test");
	let _ = fs::remove_dir_all(&dir);
	fs::create_dir_all(&dir).unwrap();
	let other = dir.join("other.txt");
	let read = || fs::read_to_string(&other).unwrap();
	fs::write(&other, "old").unwrap();
	fs::write(dir.join("mine.txt"), "mine").unwrap();
	let mut j = new_jot();                            // an unnamed buffer first, then one with a name
	j.config_dir = dir.join("cfg");
	j.work_dir = slash_path(&dir);
	j.ed.buf.edit(0, 0, "new", 0, 3, buffer::EditKind::Other);
	j.dirty = true;
	for cmd in [":w other.txt", ":wq other.txt"] {
		j.run(cmd);
		assert!(j.cmd.starts_with("E: not saved, there is a file") && j.dirty && !j.close && j.filename == NO_NAME, "{cmd}: {}", j.cmd);
		assert_eq!(read(), "old");
	}
	j.run(":w! other.txt");
	assert!(!j.dirty && read() == "new" && j.filename.ends_with("other.txt"), "{}", j.cmd);
	j.run(":w other.txt");                            // its own name is not somebody else's file
	assert!(j.cmd.ends_with("written"), "{}", j.cmd);
	j.run(":e mine.txt");
	j.run(":w other.txt");
	assert!(j.cmd.starts_with("E: not saved, there is a file") && read() == "new", "{}", j.cmd);
	j.run(":w! other.txt");
	assert!(read() == "mine" && j.filename.ends_with("mine.txt"), "{}", j.cmd);
	j.run(":w fresh.txt");
	assert!(dir.join("fresh.txt").exists());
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
fn the_language_server_follows_the_buffer() {
	use serde_json::{json, Value};
	let wake = Wake::default();
	let mut j = new_jot();
	let path = std::env::temp_dir().join("jot_lsp_flow").join("a.rs").to_string_lossy().replace('\\', "/");
	let (out, input) = j.lsp.attach_fake("lsp rs fakels\n");
	let sent = || -> Vec<Value> { out.try_iter().filter_map(|o| Some(serde_json::from_str(&o.body()?).unwrap())).filter(|m: &Value| m["method"] != "workspace/didChangeConfiguration").collect() };
	j.filename = path.clone();
	j.ed.load(Buffer::from_text("fn main() {\n    let x = \u{1F600};\n}\n"));
	j.poll_lsp(&wake);
	let m = sent();
	assert_eq!(m.len(), 1);
	assert_eq!(m[0]["method"], "textDocument/didOpen");

	j.ed.insert("//");                                   // typed: the next frame tells the server
	j.poll_lsp(&wake);
	let m = sent();
	assert_eq!(m[0]["method"], "textDocument/didChange");
	assert_eq!(m[0]["params"]["contentChanges"][0]["text"], "//");
	let version = m[0]["params"]["textDocument"]["version"].clone();

	// a problem on the emoji (UTF-16 columns 12..14), for an old text and for this one
	let diag = |v: Value| json!({"method": "textDocument/publishDiagnostics", "params": {"uri": url::Url::from_file_path(&path).unwrap().to_string(), "version": v, "diagnostics": [
		{"range": {"start": {"line": 1, "character": 12}, "end": {"line": 1, "character": 14}}, "severity": 1, "message": "no\nemoji"}]}});
	input.send(diag(json!(1))).unwrap();
	j.poll_lsp(&wake);
	assert!(j.ed.diagnostics.is_empty());
	input.send(diag(version)).unwrap();
	j.poll_lsp(&wake);
	assert_eq!((j.ed.diagnostics.len(), j.ed.diagnostics[0].from, j.ed.diagnostics[0].to), (1, 12, 13));
	assert_eq!(j.ed.diag_counts(), (1, 0));
	j.run(":dn");
	assert_eq!(j.cmd, "2:13 no\nemoji");
	assert_eq!(j.ed.buf.line_col(j.ed.caret), (1, 12));

	// :diag lists in the output buffer, which is not followed
	j.run(":diag");
	assert!(j.ed.buf.slice_string(0, 999).contains("a.rs:2:13: E no emoji"));
	j.poll_lsp(&wake);
	assert!(sent().iter().all(|m| m["method"] != "textDocument/didClose"));   // [No Name] was never opened; a.rs is parked, still open

	// :lsp, and off: the servers are stopped and the problems go
	j.run(":lsp");
	assert!(j.cmd.contains("fake") || j.cmd.contains("followed") || j.cmd.contains("no language"), "{}", j.cmd);
	j.run(":set nolsp");
	j.poll_lsp(&wake);
	assert!(j.docs.iter().flatten().all(|d| d.ed.diagnostics.is_empty()) && !j.docs.iter().flatten().any(|d| d.ed.buf.tracking()));
	j.run(":def");
	assert!(j.cmd.starts_with("E: lsp:"));
	j.run(":lsp nonsense");
	assert!(j.cmd.starts_with("E: Wrong argument"));
}

#[test]
fn the_language_server_answers_the_commands() {
	use serde_json::{json, Value};
	let wake = Wake::default();
	let mut j = new_jot();
	let path = std::env::temp_dir().join("jot_lsp_answers").join("a.rs").to_string_lossy().replace('\\', "/");
	let (out, input) = j.lsp.attach_fake("lsp rs fakels\n");
	let sent = || -> Vec<Value> { out.try_iter().filter_map(|o| Some(serde_json::from_str(&o.body()?).unwrap())).filter(|m: &Value| m["method"] != "workspace/didChangeConfiguration").collect() };
	j.filename = path.clone();
	j.ed.load(Buffer::from_text("//fn main() {\n    let x = \u{1F600};\n}\n"));
	j.poll_lsp(&wake);
	j.ed.jump_to(j.ed.buf.idx_at(1, 12));

	// :hover answers into the command bar
	j.run(":hover");
	let m = sent();
	let id = m.iter().find(|m| m["method"] == "textDocument/hover").unwrap()["id"].clone();
	assert_eq!(m.iter().find(|m| m["method"] == "textDocument/hover").unwrap()["params"]["position"], json!({"line": 1, "character": 12}));
	input.send(json!({"id": id, "result": {"contents": {"kind": "markdown", "value": "```rust\nlet x\n```\nthe x"}}})).unwrap();
	j.poll_lsp(&wake);
	assert_eq!(j.cmd, "let x the x");

	// :def lands in this file
	j.run(":def");
	let id = sent().iter().find(|m| m["method"] == "textDocument/definition").unwrap()["id"].clone();
	let uri = url::Url::from_file_path(&path).unwrap().to_string();
	input.send(json!({"id": id, "result": [{"uri": uri, "range": {"start": {"line": 2, "character": 0}, "end": {"line": 2, "character": 1}}}]})).unwrap();
	j.poll_lsp(&wake);
	assert_eq!(j.ed.buf.line_col(j.ed.caret), (2, 0));

	// :fmt: the edit is applied, and one undo step
	j.dirty = false;
	j.run(":fmt");
	let m = sent();
	let f = m.iter().find(|m| m["method"] == "textDocument/formatting").unwrap();
	assert_eq!(f["params"]["options"]["tabSize"], 4);
	input.send(json!({"id": f["id"], "result": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}, "newText": ""}]})).unwrap();
	j.poll_lsp(&wake);
	assert!(j.dirty && j.ed.buf.slice_string(0, 7) == "fn main");
	assert_eq!(j.cmd, "formatted");
	j.ed.buf.undo();
	assert!(j.ed.buf.slice_string(0, 9).starts_with("//fn main"));
}

#[test]
fn completion_asks_the_server_and_opens_the_list_for_the_word() {
	use serde_json::{json, Value};
	let wake = Wake::default();
	let mut j = new_jot();
	let path = std::env::temp_dir().join("jot_lsp_comp").join("a.rs").to_string_lossy().replace('\\', "/");
	let (out, input) = j.lsp.attach_fake("lsp rs fakels\n");
	let sent = || -> Vec<Value> { out.try_iter().filter_map(|o| Some(serde_json::from_str(&o.body()?).unwrap())).collect() };
	j.filename = path;
	j.ed.load(Buffer::from_text("let x = fo"));
	j.ed.jump_to(10);
	j.poll_lsp(&wake);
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
	j.poll_lsp(&wake);
	assert!(j.ed.close_completion(), "the list is open, with only what matches 'fo'");
	// the answer for a word that was left meanwhile is not shown
	j.lsp_complete(false);
	let id = sent()[0]["id"].clone();
	j.ed.jump_to(0);
	input.send(json!({"id": id, "result": items})).unwrap();
	j.poll_lsp(&wake);
	assert!(!j.ed.close_completion());
	// nothing to show: Ctrl+Space says so
	j.ed.jump_to(10);
	j.lsp_complete(true);
	let id = sent()[0]["id"].clone();
	input.send(json!({"id": id, "result": []})).unwrap();
	j.poll_lsp(&wake);
	assert!(j.cmd.starts_with("no completions: the server sent none"), "{}", j.cmd);
	j.run(":complete");
	assert_eq!(j.ed.comp_request, Some(true));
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

fn jot_in(name: &str) -> (Jot, PathBuf) {
	let dir = std::env::temp_dir().join(name);
	let _ = fs::remove_dir_all(&dir);
	fs::create_dir_all(&dir).unwrap();
	let mut j = new_jot();
	j.config_dir = dir.clone();
	(j, dir)
}

#[test]
fn the_default_lua_files_load_and_match_the_built_in_settings() {
	let (mut j, dir) = jot_in("jot_lua_defaults");
	j.load_config();
	assert!(j.cmd.starts_with("Sourced") && !j.converted, "{}", j.cmd);
	assert!(j.ignore_case && j.smart_case && Some(j.theme.font) == parse_hex("FFFFFF"));
	assert_eq!(j.comments.len(), 24);
	j.filename = "a.py".to_owned();
	assert_eq!(j.comment_token(), Some("#"));
	j.filename = "a.vim".to_owned();
	assert_eq!(j.comment_token(), Some("\""));
	j.run(":lsp reload");
	assert_eq!(j.cmd, "0 language servers in servers.lua");
	// the commented examples work once the -- is gone
	fs::write(dir.join("servers.lua"), DEFAULT_SERVERS.replace("--{", "{")).unwrap();
	j.run(":lsp reload");
	assert_eq!(j.cmd, "5 language servers in servers.lua");
	fs::write(dir.join("servers.lua"), "return {").unwrap();
	j.run(":lsp reload");
	assert!(j.cmd.starts_with("E: servers.lua:1: "), "{}", j.cmd);
	fs::write(dir.join("keybindings.lua"), DEFAULT_KEYBINDINGS.replace("--jot", "jot") + "jot.map('ctrl+l', ':e ')").unwrap();
	j.source(&dir.join("keybindings.lua"));
	assert!(j.keymap.iter().any(|k| k.1 == ":q<CR>" && key_label(&k.0) == "ctrl+q") && !j.keymap.iter().any(|k| key_label(&k.0) == "ctrl+h"), "{}", j.cmd);
	assert!(j.keymap.iter().any(|k| k.1 == ":e "), "the blank at the end is kept");
}

#[test]
fn old_jot_files_are_converted_once_and_kept() {
	let (mut j, dir) = jot_in("jot_lua_migrate");
	fs::write(dir.join("settings.jot"), "source keybindings.jot\nsource sub/dark.jot\nset cursorline\nset nonumber\nset caret line\n").unwrap();
	fs::write(dir.join("keybindings.jot"), "# only comments\n").unwrap();
	fs::create_dir(dir.join("sub")).unwrap();
	fs::write(dir.join("sub").join("dark.jot"), "source more.jot\ncolor background 010203\n").unwrap();
	fs::write(dir.join("sub").join("more.jot"), "color caret 040506\n").unwrap();
	fs::write(dir.join("servers.jot"), "lsp rs rust-analyzer\n").unwrap();
	fs::write(dir.join("languages.jot"), "comment zig //\n").unwrap();
	j.load_config();
	assert!(j.cmd.starts_with("your .jot files are Lua files now"), "{}", j.cmd);
		assert!(j.cursorline && !j.line_numbers && !j.block_caret);
	assert!(Some(j.theme.background) == parse_hex("010203") && Some(j.theme.caret) == parse_hex("040506"));
	assert_eq!(j.comments, [("zig".to_owned(), "//".to_owned())]);
	assert_eq!(fs::read_to_string(dir.join("keybindings.lua")).unwrap(), DEFAULT_KEYBINDINGS);
	assert!(fs::read_to_string(dir.join("settings.jot")).unwrap().starts_with("source keybindings.jot"));
	j.run(":lsp reload");
	assert_eq!(j.cmd, "1 language server in servers.lua");
	// the second start reads the Lua files and leaves them alone
	fs::write(dir.join("settings.lua"), "jot.opt.wrap = true").unwrap();
	let mut k = new_jot();
	k.config_dir = dir.clone();
	k.load_config();
	assert!(k.wrap && !k.cursorline && k.cmd.starts_with("Sourced"));
	// an old theme that is sourced by hand is converted too
	fs::write(dir.join("light.jot"), "color background FFFFFF\n").unwrap();
	k.run(&format!(":source {}", dir.join("light.jot").display()));
	assert!(k.cmd.ends_with("light.lua successfully") && Some(k.theme.background) == parse_hex("FFFFFF"), "{}", k.cmd);
}

#[test]
fn errors_in_sourced_files_say_where() {
	let (mut j, dir) = jot_in("jot_lua_errors");
	let write = |n: &str, t: &str| fs::write(dir.join(n), t).unwrap();
	write("a.lua", "jot.opt.wrap = true\njot.source('b.lua')\njot.opt.wrap = false");
	write("b.lua", "\n\njot.color.caret = '#12345'");
	j.source(&dir.join("a.lua"));
	assert_eq!(j.cmd, "E: a.lua:2: b.lua:3: Invalid hex color #12345");
	assert!(j.wrap && j.source_stack.is_empty());
	write("b.lua", "jot.source('a.lua')");
	j.source(&dir.join("a.lua"));
	assert_eq!(j.cmd, "E: a.lua:2: b.lua:1: Circular source of a.lua (a.lua -> b.lua)");
	for i in 0..20 {
		write(&format!("d{i}.lua"), &format!("jot.source('d{}.lua')", i + 1));
	}
	j.source(&dir.join("d0.lua"));
	assert!(j.cmd.ends_with("Source nesting deeper than 16"), "{}", j.cmd);
	write("a.lua", "jot.cmd('!echo no')");
	j.source(&dir.join("a.lua"));
	assert!(j.cmd.starts_with("E: a.lua:1: a sourced file cannot run commands") && j.shell_job.is_none());
	write("a.lua", "jot.cmd('mode terminal')");
	j.source(&dir.join("a.lua"));
	assert!(j.cmd.starts_with("E: a.lua:1: a sourced file cannot run commands") && j.panel.panes.is_empty());
	j.run(":mode x");
	assert!(j.cmd.starts_with("E: Wrong argument x"));
	write("a.lua", "jot.cmd('source b.lua')");
	write("b.lua", "jot.opt.cursorline = true");
	j.source(&dir.join("a.lua"));
	assert!(j.cursorline && j.cmd.starts_with("Sourced"), "{}", j.cmd);
}

#[test]
fn only_startup_takes_the_working_folder_from_a_file() {
	let (mut j, dir) = jot_in("jot_source_cd");
	let (one, two) = (dir.join("one"), dir.join("two"));
	fs::create_dir(&one).unwrap();
	fs::create_dir(&two).unwrap();
	let is_in = |j: &Jot, d: &Path| path_key(Path::new(&j.work_dir)) == path_key(d);
	fs::write(dir.join("more.lua"), format!("jot.cmd([[cd {}]])", one.display())).unwrap();
	for line in ["jot.source('more.lua')", "jot.cmd('source more.lua')"] {
		fs::write(dir.join(SETTINGS_FILE), line).unwrap();
		j.load_config();
		assert!(is_in(&j, &one), "{}", j.work_dir);
		j.run(&format!(":cd {}", two.display()));
		j.run(&format!(":source {}", dir.join(SETTINGS_FILE).display()));
		assert!(j.cmd.starts_with("Sourced") && is_in(&j, &two), "{} {}", j.cmd, j.work_dir);
	}
	// also when the file stops with an error, and from a shortcut
	fs::write(dir.join("bad.lua"), format!("jot.cmd([[cd {}]])\nerror('x')", one.display())).unwrap();
	j.run(&format!(":source {}", dir.join("bad.lua").display()));
	assert!(j.cmd.starts_with("E: ") && is_in(&j, &two), "{}", j.work_dir);
	j.host("source", &dir.join("more.lua").display().to_string(), "");
	assert!(is_in(&j, &two), "{}", j.work_dir);
}

#[test]
fn fonts_are_looked_for_in_the_configuration_folder() {
	let (mut j, dir) = jot_in("jot_font_dir");
	fs::create_dir(dir.join(FONTS_DIR_NAME)).unwrap();
	fs::write(dir.join(FONTS_DIR_NAME).join("x.ttf"), "").unwrap();
	j.run(":set font x.ttf");
	assert!(j.font_file == Some(dir.join(FONTS_DIR_NAME).join("x.ttf")), "{}", j.cmd);
	j.run(":set font y.ttf");
	assert!(j.cmd.starts_with("E: Could not find font"));
}

// Autosave runs beside the typing: what is typed meanwhile stays unsaved, and going to another buffer does not matter.
#[test]
fn typing_goes_on_while_autosave_writes() {
	let dir = std::env::temp_dir().join("jot_autosave_thread_test");
	let _ = fs::remove_dir_all(&dir);
	fs::create_dir_all(&dir).unwrap();
	for f in ["a.txt", "b.txt"] { fs::write(dir.join(f), "x\n").unwrap(); }
	let mut j = new_jot();
	j.config_dir = dir.join("cfg");
	j.work_dir = slash_path(&dir);
	let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
	let edit = |j: &mut Jot, t: &str| {
		j.ed.buf.edit(0, 0, t, 0, t.len(), buffer::EditKind::Other);
		j.dirty = true;
	};
	j.run(":e a.txt");
	j.autosave = Some(5);
	edit(&mut j, "one ");
	j.autosave_now();
	assert!(j.save_job.is_some() && j.dirty);
	edit(&mut j, "two ");                              // typed before the save is over
	j.poll_save(true);
	assert_eq!((read("a.txt").as_str(), j.dirty), ("one x\n", true));
	j.autosave_now();
	j.run(":e b.txt");                                // the save ends while another buffer is current
	j.poll_save(true);
	assert!(read("a.txt") == "two one x\n" && !j.any_dirty(), "{}", j.cmd);
	// the time of the file is known, so :w does not take the autosave for a change by another program
	j.run(":b 1");
	edit(&mut j, "three ");
	j.autosave_now();
	edit(&mut j, "four ");
	j.run(":w");
	assert!(!j.dirty && read("a.txt") == "four three two one x\n", "{}", j.cmd);
	// and quitting waits for it
	edit(&mut j, "five ");
	j.autosave_now();
	j.run(":q");
	assert!(j.docs.len() == 1 && read("a.txt").starts_with("five "), "{}", j.cmd);
}

// a Jot with a.rs on the screen, b.rs next to it on the disk, and a language server that says what the test wants
fn with_server(name: &str) -> (Jot, std::path::PathBuf, std::sync::mpsc::Receiver<lsp::Out>, lsp::Fake) {
	let dir = std::env::temp_dir().join(name);
	let _ = fs::remove_dir_all(&dir);
	fs::create_dir_all(&dir).unwrap();
	fs::write(dir.join("a.rs"), "mod b;\nfn main() { b::old(); }\n").unwrap();
	fs::write(dir.join("b.rs"), "pub fn old() {}\r\n// \u{1F600} old\r\n").unwrap();
	let mut j = new_jot();
	j.config_dir = dir.join("config");
	let (out, input) = j.lsp.attach_fake("lsp rs fakels\n");
	j.edit(&dir.join("a.rs").to_string_lossy(), false);
	j.poll_lsp(&Wake::default());
	j.ed.jump_to(24);          // in old
	(j, dir, out, input)
}

fn asked(out: &std::sync::mpsc::Receiver<lsp::Out>, method: &str) -> serde_json::Value {
	out.try_iter().filter_map(|o| serde_json::from_str::<serde_json::Value>(&o.body()?).ok()).find(|m| m["method"] == method).unwrap_or_else(|| panic!("no {method}"))
}

fn uri(p: &Path) -> String {
	url::Url::from_file_path(p).unwrap().to_string()
}

fn range(line: usize, from: usize, to: usize) -> serde_json::Value {
	serde_json::json!({"start": {"line": line, "character": from}, "end": {"line": line, "character": to}})
}

fn text(j: &Jot) -> String {
	j.ed.buf.slice_string(0, j.ed.buf.len_chars())
}

#[test]
fn rename_changes_every_file_and_saves_none() {
	use serde_json::json;
	let wake = Wake::default();
	let (mut j, dir, out, input) = with_server("jot_rename");
	j.run(":rename");
	assert!(j.mode == Mode::Command && j.cmd == ":rename old", "{}", j.cmd);
	j.run(":rename new_name");
	let m = asked(&out, "textDocument/rename");
	assert_eq!((&m["params"]["newName"], &m["params"]["position"]), (&json!("new_name"), &json!({"line": 1, "character": 17})));
	let edits = json!({"changes": {
		uri(&dir.join("a.rs")): [{"range": range(1, 15, 18), "newText": "new_name"}],
		uri(&dir.join("b.rs")): [{"range": range(0, 7, 10), "newText": "new_name"}, {"range": range(1, 6, 9), "newText": "new_name"}],
	}});
	input.send(json!({"id": m["id"], "result": edits})).unwrap();
	j.poll_lsp(&wake);
	assert_eq!(j.cmd, "renamed to new_name: 3 changes in 2 files, :wa saves them");
	assert!(j.filename.ends_with("a.rs") && j.docs.len() == 2 && j.doc_dirty(0) && j.doc_dirty(1));
	assert_eq!(text(&j), "mod b;\nfn main() { b::new_name(); }\n");
	assert!(fs::read_to_string(dir.join("b.rs")).unwrap().contains("fn old"), "nothing is saved yet");
	j.run(":wa");
	assert_eq!(fs::read_to_string(dir.join("b.rs")).unwrap(), "pub fn new_name() {}\r\n// \u{1F600} new_name\r\n");
	j.switch_to(1);
	assert!(!j.ed.changed && !j.any_dirty());
	j.ed.undo();
	assert!(text(&j).starts_with("pub fn old() {}\r\n// \u{1F600} old"), "one undo step in each file");

	// the text changed after the question: the answer is for another text, and no file is touched
	j.switch_to(0);
	j.ed.jump_to(24);
	j.run(":rename x");
	let m = asked(&out, "textDocument/rename");
	j.ed.jump_to(0);
	j.ed.insert("// ");
	let before = text(&j);
	input.send(json!({"id": m["id"], "result": edits})).unwrap();
	j.poll_lsp(&wake);
	assert!(j.cmd.starts_with("E: lsp: a.rs changed since"), "{}", j.cmd);
	assert_eq!(text(&j), before);

	// not on a name, and a server without renames
	j.ed.jump_to(0);
	j.run(":rename x");
	assert!(j.cmd.starts_with("E: put the cursor on"), "{}", j.cmd);
	let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_rename_can_move_files_and_does_nothing_when_a_part_is_impossible() {
	use serde_json::json;
	let wake = Wake::default();
	let (mut j, dir, out, input) = with_server("jot_rename_file");
	j.edit(&dir.join("b.rs").to_string_lossy(), false);
	j.ed.insert("//");                       // unsaved work moves along
	j.dirty = true;
	j.switch_to(0);
	j.poll_lsp(&wake);
	let version = j.lsp.doc_version(&j.filename);
	let steps = |to: &str| json!({"documentChanges": [
		{"textDocument": {"uri": uri(&dir.join("a.rs")), "version": version}, "edits": [{"range": range(0, 4, 5), "newText": "c"}]},
		{"kind": "rename", "oldUri": uri(&dir.join("b.rs")), "newUri": uri(&dir.join(to))},
	]});
	j.ed.jump_to(4);
	j.run(":rename c");
	let m = asked(&out, "textDocument/rename");
	input.send(json!({"id": m["id"], "result": steps("a.rs")})).unwrap();       // taken
	j.poll_lsp(&wake);
	assert!(j.cmd.contains("exists already") && text(&j).starts_with("mod b;"), "{}", j.cmd);
	j.run(":rename c");
	let m = asked(&out, "textDocument/rename");
	input.send(json!({"id": m["id"], "result": steps("sub/c.rs")})).unwrap();
	j.poll_lsp(&wake);
	assert_eq!(j.cmd, "renamed to c: 1 change in 1 file, :wa saves it, b.rs is now c.rs");
	assert!(text(&j).starts_with("mod c;") && !dir.join("b.rs").exists() && dir.join("sub/c.rs").exists());
	assert!(j.doc_path(1).ends_with("sub/c.rs") && j.doc_dirty(1));
	j.run(":wa");
	assert!(fs::read_to_string(dir.join("sub/c.rs")).unwrap().starts_with("//pub fn old"), "{}", j.cmd);
	assert!(!dir.join("b.rs").exists());
	// a step that Jot does not know
	j.run(":rename d");
	let m = asked(&out, "textDocument/rename");
	input.send(json!({"id": m["id"], "result": {"documentChanges": [{"kind": "delete", "uri": uri(&dir.join("a.rs"))}]}})).unwrap();
	j.poll_lsp(&wake);
	assert!(j.cmd.contains("wants to delete a file") && dir.join("a.rs").exists(), "{}", j.cmd);
	let _ = fs::remove_dir_all(dir);
}

// what a server may offer for the file `a`
fn actions(a: &str) -> serde_json::Value {
	serde_json::json!([
		{"title": "with an edit", "kind": "quickfix", "edit": {"changes": {a: [{"range": range(0, 0, 0), "newText": "// 1\n"}]}}, "command": {"title": "c", "command": "then.this", "arguments": [7]}},
		{"title": "not possible", "disabled": {"reason": "x"}},
		{"title": "to be completed", "kind": "refactor.extract", "data": 5},
		{"title": "only a command", "command": "do.it"},
	])
}

#[test]
fn code_actions_are_listed_picked_and_completed() {
	use serde_json::json;
	use crate::editor::Event;
	let wake = Wake::default();
	let (mut j, dir, out, input) = with_server("jot_actions");
	let a = uri(&dir.join("a.rs"));
	let key = |j: &mut Jot, k: &str| {
		j.ed.handle_event(&Event::Key(k.to_owned(), Modifiers::default()), &mut None);
		if let Some(i) = j.ed.picked.take() {
			j.act(i);
		}
	};
	// the problem at the caret goes back to the server as it came, the one on another line does not
	let near = json!({"range": range(1, 12, 13), "severity": 1, "code": "E1", "data": {"x": 1}, "message": "bad"});
	input.send(json!({"method": "textDocument/publishDiagnostics", "params": {"uri": a, "diagnostics": [near, {"range": range(0, 0, 3), "message": "far"}]}})).unwrap();
	j.poll_lsp(&wake);
	j.run(":action");
	let m = asked(&out, "textDocument/codeAction");
	assert_eq!(m["params"]["context"]["diagnostics"], json!([near]));
	assert_eq!(m["params"]["range"], range(1, 17, 17));
	let list = actions(&a);
	input.send(json!({"id": m["id"], "result": list})).unwrap();
	j.poll_lsp(&wake);
	assert!(j.cmd.starts_with("code actions:"), "{}", j.cmd);
	key(&mut j, "enter");
	j.poll_lsp(&wake);
	assert!(text(&j).starts_with("// 1\nmod b;"));
	let sent: Vec<serde_json::Value> = out.try_iter().filter_map(|o| serde_json::from_str(&o.body()?).ok()).collect();
	let methods: Vec<&str> = sent.iter().filter_map(|m| m["method"].as_str()).collect();
	assert_eq!(methods, ["textDocument/didChange", "workspace/executeCommand"], "the command comes after the edit");
	assert_eq!(sent[1]["params"], json!({"command": "then.this", "arguments": [7]}));

	let offer = |j: &mut Jot, cmd: &str| {
		j.run(cmd);
		let m = asked(&out, "textDocument/codeAction");
		input.send(json!({"id": m["id"], "result": list})).unwrap();
		j.poll_lsp(&wake);
	};
	// the second one of the list: the server is asked for its edit
	offer(&mut j, ":ca");
	key(&mut j, "down");
	key(&mut j, "enter");
	let m = asked(&out, "codeAction/resolve");
	assert_eq!(m["params"]["data"], 5);
	input.send(json!({"id": m["id"], "result": {"title": "to be completed", "edit": {"documentChanges": [
		{"kind": "create", "uri": uri(&dir.join("new/n.rs"))},
		{"textDocument": {"uri": uri(&dir.join("new/n.rs")), "version": null}, "edits": [{"range": range(0, 0, 0), "newText": "fn n() {}\n"}]},
	]}}})).unwrap();
	j.poll_lsp(&wake);
	assert_eq!(j.cmd, "to be completed: 1 change in 1 file, :wa saves it");
	j.run(":wa");
	assert_eq!(fs::read_to_string(dir.join("new/n.rs")).unwrap(), "fn n() {}\n");
	let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_code_action_can_be_only_a_command() {
	use serde_json::json;
	use crate::editor::Event;
	let wake = Wake::default();
	let (mut j, dir, out, input) = with_server("jot_actions_command");
	let a = uri(&dir.join("a.rs"));
	let key = |j: &mut Jot, k: &str| {
		j.ed.handle_event(&Event::Key(k.to_owned(), Modifiers::default()), &mut None);
		if let Some(i) = j.ed.picked.take() {
			j.act(i);
		}
	};
	// the change comes as a request of the server, which hears that it was made
	j.run(":action");
	let m = asked(&out, "textDocument/codeAction");
	input.send(json!({"id": m["id"], "result": actions(&a)})).unwrap();
	j.poll_lsp(&wake);
	key(&mut j, "up");
	key(&mut j, "enter");
	j.poll_lsp(&wake);
	assert_eq!(asked(&out, "workspace/executeCommand")["params"]["command"], "do.it");
	input.send(json!({"id": "s1", "method": "workspace/applyEdit", "params": {"edit": {"changes": {a: [{"range": range(0, 3, 4), "newText": "2"}]}}}})).unwrap();
	j.poll_lsp(&wake);
	assert!(text(&j).starts_with("mod2b;"));
	let answers: Vec<serde_json::Value> = out.try_iter().filter_map(|o| serde_json::from_str(&o.body()?).ok()).collect();
	assert!(answers.iter().any(|m| m["id"] == "s1" && m["result"]["applied"] == true));
	let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_list_of_code_actions_is_closed_by_any_other_key() {
	use serde_json::json;
	use crate::editor::Event;
	let wake = Wake::default();
	let (mut j, dir, out, input) = with_server("jot_actions_closed");
	// any other key closes the list and does what it always does; none at all says so
	j.run(":action");
	let m = asked(&out, "textDocument/codeAction");
	input.send(json!({"id": m["id"], "result": actions(&uri(&dir.join("a.rs")))})).unwrap();
	j.poll_lsp(&wake);
	j.ed.handle_event(&Event::Text("x".to_owned()), &mut None);
	assert!(!j.ed.close_completion());
	j.run(":action");
	let m = asked(&out, "textDocument/codeAction");
	input.send(json!({"id": m["id"], "result": null})).unwrap();
	j.poll_lsp(&wake);
	assert_eq!(j.cmd, "no code actions here");
	let _ = fs::remove_dir_all(dir);
}

#[test]
fn files_keep_their_encoding_until_it_is_set() {
	let dir = std::env::temp_dir().join("jot_encoding_test");
	let _ = fs::remove_dir_all(&dir);
	fs::create_dir_all(&dir).unwrap();
	let path = dir.join("a.txt");
	fs::write(&path, b"S\xe3o\r\n").unwrap();
	let mut j = new_jot();
	j.swap = Some(SWAP_DEFAULT);
	j.config_dir = dir.join("cfg");
	j.work_dir = slash_path(&dir);
	let asks = |j: &mut Jot, what: &str| { j.run(&format!(":set {what}?")); j.cmd.clone() };
	let types = |j: &mut Jot, s: &str| { j.ed.buf.edit(0, 0, s, 0, 0, buffer::EditKind::Other); j.text_changed(); };
	j.run(":e a.txt");
	assert!(j.cmd.ends_with("1L, 5B [cp1252 (ANSI)]"), "{}", j.cmd);
	assert_eq!((asks(&mut j, "fenc"), asks(&mut j, "ff"), asks(&mut j, "bomb")), ("fileencoding cp1252 (ANSI)".to_owned(), "fileformat dos".to_owned(), "nobomb".to_owned()));
	types(&mut j, "€");
	j.run(":w");
	assert!(j.cmd.ends_with("1L, 6B written"), "{}", j.cmd);
	assert_eq!(fs::read(&path).unwrap(), b"\x80S\xe3o\r\n");

	// what the encoding does not have is not lost: neither the file nor the text changes
	types(&mut j, "日");
	j.run(":w");
	assert!(j.cmd.starts_with("E: ") && j.cmd.contains("fenc=utf-8") && j.dirty, "{}", j.cmd);
	assert_eq!(fs::read(&path).unwrap(), b"\x80S\xe3o\r\n");
	assert_eq!(fs::read_dir(&dir).unwrap().count(), 1 + dir.join("cfg").exists() as usize);
	j.run(":set fenc=utf-16le ff=unix");
	assert!(j.dirty && !j.cmd.starts_with("E: "), "{}", j.cmd);

	// a recovery file says what the encoding is
	j.write_swap(); j.disk.wait();
	let mut k = new_jot();
	k.config_dir = dir.join("cfg");
	k.work_dir = slash_path(&dir);
	k.run(":recover");
	assert_eq!((asks(&mut k, "fenc"), asks(&mut k, "bomb"), k.ed.buf.slice_string(0, 99)), ("fileencoding utf-16le".to_owned(), "bomb".to_owned(), "日€São\n".to_owned()));

	j.run(":w");
	let utf16: Vec<u8> = "\u{feff}日€São\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
	assert_eq!((fs::read(&path).unwrap(), j.dirty), (utf16, false), "{}", j.cmd);
	j.run(":e!");
	assert_eq!((asks(&mut j, "fenc"), j.ed.buf.slice_string(0, 99)), ("fileencoding utf-16le".to_owned(), "日€São\n".to_owned()));
	j.run(":set fenc=utf-8");
	assert_eq!((asks(&mut j, "bomb"), j.dirty), ("nobomb".to_owned(), true));
	j.run(":set bomb");
	j.run(":w");
	assert_eq!(fs::read_to_string(&path).unwrap(), "\u{feff}日€São\n");

	// an encoding that is set while autosave writes the file is not saved yet
	j.run(":set autosave 5");
	types(&mut j, "x");
	j.autosave_now();
	j.run(":set nobomb");
	j.poll_save(true);
	assert!(j.dirty);
}

#[test]
fn a_wrong_encoding_or_line_ending_is_refused() {
	let mut j = new_jot();
	for wrong in ["fenc=latin9", "ff=mac", "ff="] {
		j.run(&format!(":set {wrong}"));
		assert!(j.cmd.starts_with("E: "), "{wrong}: {}", j.cmd);
	}
	j.run(":help");
	j.run(":set ff=dos");
	assert!(j.cmd.starts_with("E: "), "{}", j.cmd);
}

#[test]
fn fileformat_changes_every_line_ending_in_one_step() {
	let mut j = new_jot();
	j.ed.load(Buffer::from_text("one\ntwo\r\nthree"));
	j.ed.show_at(j.ed.buf.idx_at(2, 3));
	j.run(":set ff=dos");
	let state = |j: &Jot| (j.ed.buf.slice_string(0, 99), j.file_format(), j.ed.buf.line_col(j.ed.caret));
	let dos = ("one\r\ntwo\r\nthree".to_owned(), "dos", (2, 3));
	assert_eq!((state(&j), j.dirty), (dos.clone(), true));
	j.ed.buf.undo();
	assert_eq!((state(&j).0.as_str(), j.file_format()), ("one\ntwo\r\nthree", "unix"));
	j.ed.buf.redo();
	assert_eq!((state(&j).0, j.file_format()), (dos.0, "dos"));
	j.run(":set ff=unix");
	assert_eq!(state(&j).0, "one\ntwo\nthree");
	// without a line ending nothing changes but what Enter makes
	let mut j = new_jot();
	j.run(":set ff=dos fenc=ANSI");
	assert_eq!(j.option("fenc"), Some("scp1252".to_owned()));
	assert_eq!((j.ed.buf.newline(), j.dirty, j.option("ff")), ("\r\n", false, Some("sdos".to_owned())));
}
