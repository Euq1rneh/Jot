use super::*;
use crate::new_jot;
use std::fs;
use std::path::PathBuf;

// Jot with a config folder of its own; `files` go into the folder, `settings` is settings.lua
fn jot_with(name: &str, settings: &str, files: &[(&str, &str)]) -> Jot {
	let dir = std::env::temp_dir().join(format!("jot_plugins_{name}"));
	let _ = fs::remove_dir_all(&dir);
	for (file, text) in files {
		let path = dir.join(file);
		fs::create_dir_all(path.parent().unwrap()).unwrap();
		fs::write(path, text).unwrap();
	}
	fs::create_dir_all(&dir).unwrap();
	fs::write(dir.join(SETTINGS_FILE), settings).unwrap();
	let mut j = new_jot();
	j.work_dir = dir.to_string_lossy().replace('\\', "/");
	j.config_dir = dir;
	j.load_config();
	j
}

fn wait_until(j: &mut Jot, mut done: impl FnMut(&Jot) -> bool) {
	for _ in 0..1000 {
		j.poll_plugins();
		if done(j) {
			return;
		}
		std::thread::sleep(Duration::from_millis(5));
	}
	panic!("it did not happen, the bar says: {}", j.cmd);
}

fn text(j: &Jot) -> String {
	j.ed.buf.slice_string(0, 9999)
}

#[test]
fn built_in_names_are_the_ones_that_run_knows() {
	let source = include_str!("../main.rs").replace("\r\n", "\n");
	let arms = source.split("\t\t\t_ if self.plugins.has_command").next().unwrap().rsplit("\t\tmatch name {\n").next().unwrap();
	let mut names: Vec<&str> = vec!["mode"];
	for l in arms.lines().filter(|l| l.starts_with("\t\t\t\"")) {
		let pattern = l.split(" => ").next().unwrap().split(" if ").next().unwrap();
		names.extend(pattern.split('"').skip(1).step_by(2).filter(|n| !n.ends_with('!')));
	}
	names.sort();
	names.dedup();
	let mut list = BUILT_IN.to_vec();
	list.sort();
	assert_eq!(list, names);
}

#[test]
fn a_plugin_adds_commands_and_gets_its_options() {
	let mut j = jot_with("commands", "jot.plugin('a', { greeting = 'Hi' })\njot.map('f5', ':hello you<CR>')\njot.map('f6', function() jot.print('from a key') end)", &[
		("plugins/a/init.lua", "local opts = ...\nhelper = require('part')\njot.command('hello', function(arg) jot.print(opts.greeting, helper.wrap(arg), os.date and 'ok') end)\njot.command('oops', function() local x = nil; x.y = 1 end)"),
		("plugins/a/part.lua", "return { wrap = function(s) return '<' .. s .. '>' end }"),
		("plugins/b/init.lua", "jot.command('never', function() end)"),
	]);
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
	j.run(":hello  there ");
	assert_eq!(j.cmd, "Hi <there> ok");
	let key = |j: &Jot, k: &str| j.keymap.iter().find(|m| crate::key_label(&m.0) == k).unwrap().1.clone();
	let (f5, f6) = (key(&j, "f5"), key(&j, "f6"));
	j.apply_key(&f5);
	assert_eq!(j.cmd, "Hi <you> ok");
	j.apply_key(&f6);
	assert_eq!(j.cmd, "from a key");
	j.run(":oops");
	assert!(j.cmd.starts_with("E: a/init.lua:4: attempt to index"), "{}", j.cmd);
	j.run(":never");                                     // a folder that nobody names is not run
	assert_eq!(j.cmd, "E: Unknown command never");
	j.run(":plugin");
	assert!(text(&j).contains("a  :hello :oops\n\tlast error: a/init.lua:4:"), "{}", text(&j));
	// the names of a plugin are its own, and the libraries that are left out stay out
	let settings = j.config_dir.join(SETTINGS_FILE);
	fs::write(&settings, "assert(helper == nil and os == nil and io == nil and load == nil)").unwrap();
	j.source(&settings);
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
}

#[test]
fn a_plugin_that_cannot_be_loaded_is_reported_and_the_rest_goes_on() {
	let mut j = jot_with("broken", "jot.plugin('bad')\njot.plugin('gone')\njot.plugin('good')\njot.opt.wrap = true", &[
		("plugins/bad/init.lua", "jot.command('half', function() end)\njot.map('f5', function() end)\nerror('no luck')"),
		("plugins/good/init.lua", "jot.command('fine', function() jot.print('yes') end)"),
	]);
	assert_eq!(j.cmd, "E: bad/init.lua:3: no luck");
	assert!(j.wrap && !j.plugins.has_command("half") && !j.keymap.iter().any(|k| function_key(&k.1).is_some()));
	j.run(":fine");
	assert_eq!(j.cmd, "yes");
	j.run(":plugin");
	assert!(text(&j).contains("bad  not loaded\n") && text(&j).contains("gone: cannot open") && text(&j).contains("good  :fine"), "{}", text(&j));

	for (settings, says) in [
		("jot.command('w', 'x')", "usage: jot.command"),
		("jot.command('w', function() end)", ":w is a command of Jot"),
		("jot.command('a b', function() end)", "'a b' cannot be a command"),
		("jot.plugin('../x')", "is not the name of a folder"),
		("jot.source('more.lua')", "more.lua:1: plugins are named in settings.lua"),
		("jot.run({ 'git' })", "settings.lua:1: jot.run has to wait"),
	] {
		let j = jot_with("refused", settings, &[("more.lua", "jot.plugin('x')")]);
		assert!(j.cmd.starts_with("E: settings.lua:1: ") && j.cmd.contains(says), "{settings}: {}", j.cmd);
	}
	let j = jot_with("taken", "jot.plugin('a') jot.plugin('b')", &[("plugins/a/init.lua", "jot.command('x', function() end)"), ("plugins/b/init.lua", "jot.command('x', function() end)")]);
	assert_eq!(j.cmd, "E: b/init.lua:1: :x is taken by a");
}

#[test]
fn settings_can_be_sourced_again() {
	let mut j = jot_with("again", "jot.plugin('a')\njot.command('mine', function() end)", &[("plugins/a/init.lua", "jot.map('f5', function() jot.print('old') end)\njot.command('x', function() jot.sleep(0.05) jot.print('old') end)")]);
	j.run(":x");                                         // it waits while its plugin is replaced
	fs::write(j.config_dir.join("plugins/a/init.lua"), "jot.command('x', function() jot.print('new') end)").unwrap();
	let settings = j.config_dir.join(SETTINGS_FILE);
	j.source(&settings);
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
	assert!(!j.keymap.iter().any(|k| function_key(&k.1).is_some()));
	std::thread::sleep(Duration::from_millis(60));
	j.poll_plugins();
	assert!(j.cmd.starts_with("Sourced"), "the old call never goes on: {}", j.cmd);
	j.run(":x");
	assert_eq!((j.cmd.as_str(), j.plugins.list.len()), ("new", 1));
}

#[test]
fn a_question_is_answered_in_the_command_bar() {
	let code = "jot.command('who', function() local a = jot.ask('Name: ', 'Jot') local b = jot.ask('Sure? ') jot.print(tostring(a), tostring(b)) end)";
	let mut j = jot_with("ask", code, &[]);
	j.run(":who");
	assert_eq!((j.question(), j.cmd.as_str()), (Some("Name: "), "Jot"));
	j.cmd = ":q!".to_owned();                            // an answer, not a command
	j.enter();
	j.poll_plugins();
	assert_eq!((j.question(), j.cmd.as_str(), j.close), (Some("Sure? "), "", false));
	j.escape();
	j.poll_plugins();
	assert!(j.question().is_none() && j.mode == Mode::Edit && j.history.is_empty());
	assert_eq!(j.cmd, ":q! nil");
}

#[test]
fn what_is_being_typed_stays() {
	let mut j = jot_with("typing", "jot.command('late', function() jot.sleep(0.02) jot.cmd('set wrap') jot.print('done') jot.ask('And? ') end)", &[]);
	j.run(":late");
	j.set_mode(Mode::Command);
	j.cmd = ":e so".to_owned();
	wait_until(&mut j, |j| j.wrap);
	assert_eq!((j.cmd.as_str(), j.question()), (":e so", None));
	assert!(j.mode == Mode::Command);
	j.set_mode(Mode::Edit);                              // now it is its turn
	j.poll_plugins();
	assert_eq!(j.question(), Some("And? "));
	j.escape();
	j.poll_plugins();
	assert_eq!(j.question(), None);
}

#[test]
fn code_that_does_not_end_is_stopped() {
	let mut j = jot_with("loops", "jot.command('go', function(arg) if arg == 'a' then while true do pcall(function() while true do end end) end elseif arg == 'b' then table.sort({ 3, 1, 2 }, function() while true do end end) else jot.print('alive') end end)\nwhile true do end", &[]);
	assert_eq!(j.cmd, format!("E: {}", config::TOO_LONG));
	for arg in ["a", "b"] {
		let start = Instant::now();
		j.run(&format!(":go {arg}"));
		assert_eq!(j.cmd, format!("E: {}", config::TOO_LONG), "{arg}");
		assert!(start.elapsed() < Duration::from_secs(4));
	}
	j.run(":go c");
	assert_eq!(j.cmd, "alive");
}

#[test]
fn waiting_works_where_it_can_and_says_so_where_it_cannot() {
	let mut j = jot_with("waits", "jot.command('w1', function() local ok, e = pcall(function() jot.sleep(0) error('x', 0) end) jot.print(ok, e) end)\njot.command('w2', function() table.sort({ 2, 1 }, function() jot.sleep(0) end) end)\njot.command('w3', function() coroutine.wrap(function() jot.sleep(0) end)() end)\njot.command('w4', function() coroutine.yield() end)", &[]);
	j.run(":w1");
	wait_until(&mut j, |j| j.cmd == "false x");
	for (c, says) in [(":w2", "cannot wait here"), (":w3", "a coroutine of your own"), (":w4", "coroutine.yield waits for nothing")] {
		j.run(c);
		assert!(j.cmd.starts_with("E: ") && j.cmd.contains(says), "{c}: {}", j.cmd);
	}
}

#[test]
fn a_theme_only_sets_colors() {
	let mut j = jot_with("theme", "jot.theme('t.lua')", &[
		("t.lua", "local c = { font = '#112233' }\nfor k, v in pairs(c) do jot.color[k] = string.format('%s', v) end"),
		("bad1.lua", "\njot.cmd('w! stolen.txt')"), ("bad2.lua", "jot.map('ctrl+s', ':!x<CR>')"), ("bad3.lua", "string.rep = nil\nrequire('x')"), ("bad4.lua", "x = jot.color.y.z"),
	]);
	assert!(j.cmd.starts_with("Sourced") && j.theme.font == crate::rgb(0x11, 0x22, 0x33), "{}", j.cmd);
	for (file, says) in [("bad1", "bad1.lua:2: a theme can only set colors, there is no jot.cmd"), ("bad2", "no jot.map"), ("bad3", "bad3.lua:2: a theme can only set colors, there is no require"), ("bad4", "can only be set")] {
		j.run(&format!(":theme {file}.lua"));
		assert!(j.cmd.starts_with("E: ") && j.cmd.contains(says), "{}", j.cmd);
	}
	assert!(!j.config_dir.join("stolen.txt").exists());
	assert!(config::run(&j.lua.clone(), "x", "assert(string.rep)", &mut |_, _, _| None).is_ok());
}

#[test]
#[cfg(unix)]
fn programs_run_beside_jot() {
	let mut j = jot_with("run", "jot.command('sh', function(arg) local r = jot.run({ 'sh', '-c', arg }) jot.print(r.code, r.out, r.err) end)\njot.command('no', function() jot.run({ 'no-such-program' }) end)\njot.command('cwd', function() jot.print(jot.run({ 'pwd' }, { cwd = '/' }).out) end)", &[]);
	let start = Instant::now();
	j.run(":sh sleep 0.2; echo \"a  b\"; echo oops >&2; exit 3");
	assert!(start.elapsed() < Duration::from_millis(150), "Jot does not wait");
	wait_until(&mut j, |j| !j.cmd.is_empty());
	assert_eq!(j.cmd, "3 a  b\n oops\n");
	j.run(":sh head -c 300000 /dev/zero | tr '\\0' x >&2; echo end");      // more than a pipe holds, on the one read second
	wait_until(&mut j, |j| !j.cmd.is_empty());
	assert!(j.cmd.starts_with("0 end\n xxx") && j.cmd.len() > 300_000);
	j.run(":no");
	assert!(j.cmd.starts_with("E: settings.lua:2: could not run no-such-program"), "{}", j.cmd);
	j.run(":cwd");
	wait_until(&mut j, |j| j.cmd == "/\n");
}

// the plugin that is handed out with Jot, on a repository of its own
#[test]
#[cfg(unix)]
fn the_git_plugin_commits() {
	let Ok(git) = fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins/git/init.lua")) else { return };
	let mut j = jot_with("git", "jot.plugin('git')", &[("plugins/git/init.lua", &git), ("repo/a.txt", "one\n")]);
	j.work_dir = j.config_dir.join("repo").to_string_lossy().into_owned();
	j.run(":git status");
	wait_until(&mut j, |j| j.cmd.starts_with("E: git: it failed (exit code 128)"));
	assert!(text(&j).contains("not a git repository"), "{}", text(&j));
	let sh = |c: &str| assert!(Command::new("sh").args(["-c", c]).current_dir(&j.work_dir).status().unwrap().success());
	sh("git init -q . && git config user.name T && git config user.email t@example.com");
	j.run(":git commit");
	wait_until(&mut j, |j| j.cmd == "E: git: nothing is staged yet, :git add does that");
	j.run(":git add");
	wait_until(&mut j, |j| j.cmd.contains("are staged"));
	j.run(":git commit");
	wait_until(&mut j, |j| j.question().is_some());
	j.cmd = "my \"first\" $commit; ls".to_owned();         // no shell reads it
	j.enter();
	wait_until(&mut j, |j| j.cmd.contains("1 file changed"));
	j.run(":git log");
	wait_until(&mut j, |j| text(j).contains("my \"first\" $commit; ls"));
	j.run(":git nonsense");
	assert_eq!(j.cmd, "E: git: usage: :git add, commit, status, diff or log");
}
