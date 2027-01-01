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
		j.poll_terminals();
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

// the names that a function of main.rs has a match arm for
fn names_in(function: &str) -> Vec<String> {
	let source = include_str!("../main.rs").replace("\r\n", "\n");
	let code = source.split(&format!("\tfn {function}(")).nth(1).unwrap().split("\n\t}\n").next().unwrap();
	let patterns = code.lines().filter(|l| l.starts_with("\t\t\t\"")).map(|l| l.split(" => ").next().unwrap().split(" if ").next().unwrap());
	patterns.flat_map(|p| p.split('"').skip(1).step_by(2)).map(str::to_owned).collect()
}

#[test]
fn built_in_names_are_the_ones_that_run_knows() {
	let mut names = [vec!["mode".to_owned()], names_in("run_command"), names_in("lsp_command")].concat();
	names.retain(|n| !n.ends_with('!'));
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
		("plugins/b/init.lua", "jot.command('never', function() jot.print('b runs') end)"),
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
	j.run(":never");                                     // a folder that settings.lua does not name does not run
	assert_eq!(j.cmd, "E: Unknown command never");
	j.run(":plugin b enable");
	assert!(j.cmd.starts_with("E: b needs jot.plugin(\"b\") in settings.lua"), "{}", j.cmd);
	j.run(":plugin");
	assert!(text(&j).contains("\nb  not in settings.lua"), "{}", text(&j));
	assert!(text(&j).contains("a  :hello :oops\n\tlast error: a/init.lua:4:"), "{}", text(&j));
	// the names of a plugin are its own, and the libraries that are left out stay out
	let settings = j.config_dir.join(SETTINGS_FILE);
	fs::write(&settings, "assert(helper == nil and os == nil and io == nil and load == nil)").unwrap();
	j.source(&settings);
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
}

#[test]
fn a_plugin_can_start_other_plugins() {
	let mut j = jot_with("manager", "jot.plugin('m')", &[
		("plugins/m/init.lua", "jot.source(jot.data() .. '/list.lua') jot.command('start', function(name) jot.plugin(name, { word = 'later' }) jot.print('started') end)"),
		("data/m/list.lua", "jot.plugin('a', { word = 'first' })"),
		("plugins/a/init.lua", "local opts = ... jot.command('a', function() jot.print(opts.word) end)"),
		("plugins/bad/init.lua", "error('no luck')"),
		("plugins/round/init.lua", "jot.plugin('back')"),
		("plugins/back/init.lua", "jot.plugin('round')"),
	]);
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
	let mut said = |c: &str| { j.run(c); j.cmd.clone() };
	assert_eq!(said(":a"), "first");
	assert_eq!((said(":start a"), said(":a")), ("started".to_owned(), "later".to_owned()));
	assert_eq!((said(":plugin a reload"), said(":a")), ("a is loaded again".to_owned(), "later".to_owned()));
	assert!(said(":start bad").contains("no luck"));
	assert!(said(":start nothing").contains("there is no folder "));
	assert!(said(":start round").contains("round is being loaded already"));
	said(":plugin a disable");
	assert!(said(":start a").contains("a is disabled"));
	said(":plugin a enable");
	assert_eq!((said(":plugin m reload"), said(":a")), ("m is loaded again".to_owned(), "first".to_owned()));
	// without the one that started them they stop too
	let settings = j.config_dir.join(SETTINGS_FILE);
	fs::write(&settings, "").unwrap();
	j.source(&settings);
	j.run(":a");
	assert_eq!(j.cmd, "E: Unknown command a");
}

#[test]
fn a_plugin_can_be_in_another_folder() {
	let settings = "jot.plugin('a', { word = 'Hi' }, jot.cwd() .. '/repo/one')\njot.plugin('b')";
	let mut j = jot_with("elsewhere", settings, &[
		("repo/one/init.lua", "local opts, part = ..., require('part') jot.command('a', function() jot.print(opts.word, part) end) return { x = 'from a' }"),
		("repo/one/part.lua", "return 'part'"),
		("repo/one/doc/a.txt", "HELP OF A"),
		("plugins/a/init.lua", "error('not this one')"),
		("plugins/b/init.lua", "jot.command('other', function() jot.print(require('a').x) end)"),
	]);
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
	let mut said = |c: &str| { j.run(c); j.cmd.clone() };
	assert_eq!((said(":a"), said(":other")), ("Hi part".to_owned(), "from a".to_owned()));
	assert_eq!((said(":plugin a disable"), said(":a")), ("a is disabled".to_owned(), "E: Unknown command a".to_owned()));
	assert_eq!((said(":plugin a enable"), said(":a")), ("a is enabled".to_owned(), "Hi part".to_owned()));
	let part = j.config_dir.join("repo/one/part.lua");
	fs::write(part, "return 'new'").unwrap();
	j.run(":plugin a reload");
	j.run(":a");
	assert_eq!(j.cmd, "Hi new");
	assert_eq!(j.plugins_with_help(), ["a"]);
	j.run(":help a");
	assert!(text(&j).contains("HELP OF A"));
	// without a folder it is the one in plugins again
	let settings = j.config_dir.join(SETTINGS_FILE);
	fs::write(&settings, "jot.plugin('a')").unwrap();
	j.source(&settings);
	assert!(j.cmd.contains("not this one"), "{}", j.cmd);
}

// Enter in the command bar, with this answer to a question
fn reply(j: &mut Jot, text: &str) {
	j.mode = Mode::Edit;
	j.cmd.clear();
	j.answer(Some(text.to_owned()));
	j.poll_plugins();
}

#[test]
fn settings_files_share_functions_with_require() {
	let mut j = jot_with("require", "greeting = 'Hi'\nlocal u = require('utils')\nassert(u == require('utils'))\njot.command('direct', function() u.greet('Ann') end)\njot.source('keys.lua')\njot.plugin('a')", &[
		("utils.lua", "\u{feff}local M = {}\nfunction M.greet(name) jot.print(greeting, name) end\nfunction M.asked() return jot.ask('Name: ') end\nreturn M"),
		("keys.lua", "jot.command('viaplugin', function() jot.print(require('a').name()) end)\njot.command('asks', function() jot.print('got ' .. require('utils').asked()) end)\njot.command('bad', function() require('broken') end)\njot.command('none', function() require('nothing') end)\njot.command('out', function() require('../utils') end)"),
		("broken.lua", "\nerror('no luck')"),
		("plugins/a/init.lua", "return { name = function() return jot.ask('Plugin: ') end }"),
	]);
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
	j.run(":direct");
	assert_eq!(j.cmd, "Hi Ann");
	for (command, want) in [(":viaplugin", "Eve"), (":asks", "got Eve")] {      // both wait for an answer
		j.run(command);
		reply(&mut j, "Eve");
		assert_eq!(j.cmd, want);
	}
	for _ in 0..2 {                                      // not only the first time
		j.run(":bad");
		assert!(j.cmd.starts_with("E: keys.lua:3: broken.lua:2: no luck"), "{}", j.cmd);
	}
	j.run(":none");
	assert_eq!(j.cmd, "E: keys.lua:4: there is no nothing.lua next to settings.lua, and no plugin nothing that is loaded by now");
	j.run(":out");
	assert!(j.cmd.contains("is not the name of a file"), "{}", j.cmd);
	// a changed file counts when a file that uses it is sourced
	fs::write(j.config_dir.join("utils.lua"), "return { asked = function() return 'new' end }").unwrap();
	j.run(":asks");
	reply(&mut j, "old");
	assert_eq!(j.cmd, "got old");
	let keys = j.config_dir.join("keys.lua");
	j.source(&keys);
	j.run(":asks");
	assert_eq!(j.cmd, "got new");
}

// the examples of the tutor
#[test]
fn the_require_examples_of_the_tutor_work() {
	let tutor = crate::TUTOR.replace("\r\n", "\n");
	let part = |from: &str, to: &str| tutor[tutor.find(from).unwrap()..].split(to).next().unwrap().to_owned();
	let utils = part("\tlocal M = {}", "The last line");
	let keys = part("\tlocal utils = require", "The name is") + &part("\tjot.map(\"alt+h\"", "9.5 Coming");
	let plugin = part("\treturn { name = function", "\n");
	let mut j = jot_with("require-tutor", "jot.source('keys.lua')\njot.plugin('hello')", &[("utils.lua", &utils), ("keys.lua", &keys), ("plugins/hello/init.lua", &plugin)]);
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
	let key = |j: &Jot, k: &str| j.keymap.iter().find(|m| crate::key_label(&m.0) == k).unwrap().1.clone();
	let (g, h) = (key(&j, "alt+g"), key(&j, "alt+h"));
	j.apply_key(&g);
	assert_eq!(j.cmd, "Hello Ann");
	j.apply_key(&h);
	reply(&mut j, "Eve");
	assert_eq!(j.plugins.copied.as_deref(), Some("Eve"));
}

#[test]
fn options_are_merged_over_the_defaults() {
	let mut j = jot_go("merge", "local defaults = { on = true, name = 'a', list = { 1, 2, 3 }, none = { 1 }, color = { add = 'x', del = 'y' }, deep = { a = { b = 1, c = 2 } } }\n\
		local opts = { on = false, list = { 9 }, none = {}, color = { add = 'z' }, deep = { a = { c = 3 } }, new = 5 }\n\
		local m = jot.merge(defaults, opts)\n\
		if arg == 'bad' then jot.merge(defaults) end\n\
		jot.print(m.on, m.name, #m.list, m.list[1], #m.none, m.color.add, m.color.del, m.deep.a.b, m.deep.a.c, m.new)\n\
		if arg == 'inputs' then jot.print(defaults.on, defaults.color.add, defaults.deep.a.c, defaults.new, opts.name, opts.color.del) end", &[]);
	j.run(":go");
	assert_eq!(j.cmd, "false a 1 9 0 z y 1 3 5");
	j.run(":go inputs");
	assert_eq!(j.cmd, "true x 2 nil nil nil");
	j.run(":go bad");
	assert!(j.cmd.starts_with("E: a/init.lua:") && j.cmd.contains("usage: jot.merge("), "{}", j.cmd);
}

// the example of the tutor, with and without options
#[test]
fn the_merge_example_of_the_tutor_works() {
	let example = crate::TUTOR.split("*jot-merge*\n").nth(1).unwrap();
	let code = &example[example.find("\tlocal config").unwrap()..example.find("Now :hello").unwrap()];
	for (opts, want) in [("", "Hello <Ann, Bob>"), (", { marks = { after = '!' }, names = { 'Eve' } }", "Hello <Eve!")] {
		let mut j = jot_with("merge-tutor", &format!("jot.plugin('hello'{opts})"), &[("plugins/hello/init.lua", code)]);
		j.run(":hello");
		assert_eq!(j.cmd, want);
	}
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
	assert!(text(&j).contains("bad  not loaded\n") && text(&j).contains("gone: there is no folder ") && text(&j).contains("good  :fine"), "{}", text(&j));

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
fn a_plugin_says_what_completes_an_answer() {
	let code = "jot.command('where', function(arg) local how = { complete = arg } if arg == 'fn' then how.complete = function(word, line) return { word .. '!', 'no', line .. '?' } end end jot.print(tostring(jot.ask('Path: ', 'projects/pro', how))) end)
jot.command('bad', function() jot.ask('A: ', '', { complete = 'x' }) end)
jot.command('oops', function() jot.ask('B: ', 'typed', { complete = function() jot.cmd('set wrap') error('broken') end }) end)
jot.command('plain', function() jot.ask('C: ', 'pro') end)";
	let mut j = jot_with("ask_complete", code, &[("projects/jot one/a.txt", ""), ("projects/b.txt", "")]);
	let mut offer = |command: &str| {
		j.run(command);
		let typed = j.cmd.clone();
		let (head, mut texts) = j.plugin_completion().unwrap();
		assert_eq!(j.cmd, typed);
		texts.sort();
		j.escape();
		j.poll_plugins();
		(head, texts.join("|"))
	};
	assert_eq!(offer(":where dir"), ("projects/".to_owned(), "jot one/".to_owned()));
	assert_eq!(offer(":where file"), ("projects/".to_owned(), "b.txt|jot one/".to_owned()));
	assert_eq!(offer(":where fn"), (String::new(), "no|projects/pro!|projects/pro?".to_owned()));
	assert_eq!(offer(":plain"), Default::default());
	j.run(":bad");
	assert!(j.cmd.contains("usage: jot.ask"), "{}", j.cmd);
	// a function that fails leaves the question and what is typed alone, and is reported afterwards
	j.run(":oops");
	assert_eq!(j.plugin_completion(), Some(Default::default()));
	assert_eq!((j.question(), j.cmd.as_str(), j.wrap), (Some("B: "), "typed", true));
	j.escape();
	j.poll_plugins();
	assert!(j.cmd.contains("broken"), "{}", j.cmd);
}

#[test]
fn a_plugin_says_what_can_come_after_its_command() {
	let code = "jot.command('warp', function() end, { complete = { 'show', 'add' } })
jot.command('go', function() end, { complete = 'dir' })
jot.command('two', function() end, { complete = function(word, line) if line:find(' ') then return { word .. 'x' } end return 5 end })
jot.command('none', function() end)";
	let mut j = jot_with("command_complete", code, &[("my folder/a.txt", ""), ("file.txt", "")]);
	j.set_mode(Mode::Command);
	let mut offer = |typed: &str| {
		j.cmd = typed.to_owned();
		j.plugin_completion().map(|(head, texts)| format!("{head}<{}", texts.join("|")))
	};
	assert_eq!(offer(":warp 1  a").as_deref(), Some(":warp 1  <show|add"));          // the last word
	assert!(offer(":go my fo").unwrap().contains("my folder/"));                    // a path is all of it
	assert_eq!(offer(":two a b").as_deref(), Some(":two a <bx"));
	assert_eq!(offer(":two a").as_deref(), Some("<"));
	assert_eq!(offer(":none a").as_deref(), Some("<"));
	assert_eq!((offer(":e a"), offer(":warp")), (None, None));
	j.set_mode(Mode::Edit);
	j.poll_plugins();
	assert!(j.cmd.contains("only texts"), "{}", j.cmd);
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

// and what is read can be set again
#[test]
fn options_and_colors_can_be_read() {
	let mut j = jot_with("read", "jot.command('get', function(k) local v = jot.opt[k] jot.print(math.type(v) or type(v), type(v) == 'table' and table.concat(v, ',') or v) end)\n\
		jot.command('same', function(k) for k in k:gmatch('%S+') do local v = jot.opt[k] jot.opt[k] = v local w = jot.opt[k] assert(type(v) == 'table' or v == w, k) end jot.print('same') end)\n\
		jot.command('getcolor', function(k) local v = jot.color[k] jot.color[k] = v assert(v == jot.color[k]) jot.print(v) end)", &[]);
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
	let mut get = |c: &str| { j.run(c); j.cmd.clone() };
	for (set, name, want) in [
		(":set nonumber", "number", "boolean false"), (":set number", "number", "boolean true"), (":set cfontsize 17", "cfontsize", "integer 17"), (":set sfontsize 12.5", "sfontsize", "float 12.5"),
		(":set rnu", "relativenumber", "boolean true"), (":set rnu 5", "rnu", "integer 5"), (":set nornu", "rnu", "boolean false"), (":set autosave 9", "autosave", "integer 9"), (":set noautosave", "autosave", "boolean false"),
		(":set syntax rust Python", "syntax", "table rust,python"), (":set syntax", "syntax", "boolean true"), (":set nosyntax", "syntax", "boolean false"), (":set hlcount 3", "hlcount", "integer 3"), (":set hlcount all", "hlcount", "string all"),
		(":set pairs ()", "pairs", "string ()"), (":set caret line", "caret", "string line"), (":set winborder bold", "winborder", "string bold"), (":set so 4", "scrolloff", "integer 4"), (":set lsp", "font", "nil nil"),
	] {
		get(set);
		assert_eq!(get(&format!(":get {name}")), want, "{set}");
	}
	// every name that :set knows
	let mut names = [names_in("flag"), names_in("set_option")].concat();
	names.retain(|n| !n.starts_with("no") || n == "number");
	names.retain(|n| n != "font");
	assert!(names.len() > 30);
	assert_eq!(get(&format!(":same {}", names.join(" "))), "same");
	assert_eq!(get(":get nope"), "E: settings.lua:1: there is no option 'nope'");
	assert_eq!(get(":getcolor keyword"), "#ff79c6");
	get(":color keyword 010203");
	assert_eq!(get(":getcolor keyword"), "#010203");
	get(":color background 000000");
	get(":color font c8c8c8");
	assert_eq!((get(":getcolor tabselected"), get(":getcolor windowborder")), ("#000000".to_owned(), "#505050".to_owned()));      // as it is seen
	assert_eq!(get(":getcolor #112233"), "E: settings.lua:3: there is no color '#112233'");
}

#[test]
fn a_theme_only_sets_colors() {
	let mut j = jot_with("theme", "jot.theme('t.lua')", &[
		("t.lua", "local c = { font = '#112233' }\nfor k, v in pairs(c) do jot.color[k] = string.format('%s', v) end"),
		("bad1.lua", "\njot.cmd('w! stolen.txt')"), ("bad2.lua", "jot.map('ctrl+s', ':!x<CR>')"), ("bad3.lua", "string.rep = nil\nrequire('x')"), ("bad4.lua", "x = jot.color.y.z"),
	]);
	assert!(j.cmd.starts_with("Sourced") && j.theme.font == crate::rgb(0x11, 0x22, 0x33), "{}", j.cmd);
	for (file, says) in [("bad1", "bad1.lua:2: a theme can only set colors, there is no jot.cmd"), ("bad2", "no jot.map"), ("bad3", "bad3.lua:2: a theme can only set colors, there is no require"), ("bad4", "bad4.lua:1: there is no color 'y'")] {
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
	for c in [":git add", ":git commit"] {
		j.run(c);
		wait_until(&mut j, |j| j.cmd.starts_with("E: git: fatal: not a git repository"));
	}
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
	fs::write(j.config_dir.join("repo/a.txt"), "two\n").unwrap();
	for (c, says) in [(":git log", "my \"first\" $commit; ls"), (":git status", "modified:   a.txt"), (":git diff", "+two")] {
		j.run(c);
		wait_until(&mut j, |j| j.term().is_some_and(|t| t.exit().is_some()));
		assert!(j.term().unwrap().text().contains(says) && j.term().unwrap().exit().unwrap().ok(), "{c}: {}", j.term().unwrap().text());
	}
	j.run(":git commit");                                  // changed, but not staged
	wait_until(&mut j, |j| j.cmd == "E: git: nothing is staged yet, :git add does that");
	assert!(j.docs.len() == 1 && j.output_index().is_none(), "nothing goes to the output buffer");
	j.run(":git nonsense");
	assert_eq!(j.cmd, "E: git: usage: :git add, commit, status, diff or log");
}

// `code` is the body of the command :go of a plugin
fn jot_go(name: &str, code: &str, files: &[(&str, &str)]) -> Jot {
	let init = format!("jot.command('go', function(arg)\n{code}\nend)");
	let mut all = vec![("plugins/a/init.lua", init.as_str())];
	all.extend(files);
	let j = jot_with(name, "jot.plugin('a')", &all);
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
	j
}

fn undo(j: &mut Jot) {
	j.ed.undo();
	j.ed.changed = false;
}

const BUF_COMMANDS: &[(&str, &str)] = &[
	("read", "assert(b.path == nil and b:count() == 4)
		assert(b:line(2) == 'Čaj a' and b:line(4) == '' and b:line(5) == nil)
		assert(table.concat(b:lines(), '|') == 'c|Čaj a|b|' and table.concat(b:lines(2, 99), '|') == 'Čaj a|b|' and #b:lines(3, 2) == 0)
		assert(b:text() == 'c\\nČaj a\\nb\\n' and b:text(1, 2, 2, 3) == '\\nČ' and b:text(2, 1, 2, 2) == '')      -- column 2 is inside of the Č
		b:go(2, 3) local l, c = b:caret() assert(l == 2 and c == 3 and b:selection() == nil)
		b:go(99, 99) l, c = b:caret() assert(l == 4 and c == 1)"),
	("insert", "b:go(2, 3) b:insert('X\\nY')"),
	("replace", "b:replace(1, 1, 2, 3, 'Z')"),
	("sort", "local l1, c1, l2, c2 = b:selection() if c2 == 1 then l2 = l2 - 1 end
		local lines = b:lines(l1, l2) table.sort(lines) b:set_lines(l1, l2, lines)"),
	("add", "b:set_lines(1, 0, { 'top' }) b:set_lines(6, 5, { 'end', 'x' })"),
	("del", "b:set_lines(1, 1, {}) b:set_lines(2, 3, {})"),
	("all", "b:set_lines(1, b:count(), {})"),
	("bad1", "b:replace(9, 1, 9, 1, 'x')"),
	("bad2", "b:line(0)"),
	("bad3", "b.line(1)"),
	("bad4", "b:replace(2, 1, 1, 1, 'x')"),
];

#[test]
fn a_plugin_reads_and_edits_the_text() {
	let mut j = jot_go("text", "", &[]);
	let code: String = BUF_COMMANDS.iter().map(|(n, c)| format!("jot.command('{n}', function() local b = jot.buf() {} end)\n", c.replace('\n', " ").replace("-- column 2 is inside of the Č", ""))).collect();
	fs::write(j.config_dir.join("plugins/a/init.lua"), code).unwrap();
	j.run(":plugin reload a");
	assert_eq!(j.cmd, "a is loaded again");

	// a large file counts its positions in bytes
	for (eol, large) in [("\n", true), ("\r\n", true), ("\n", false), ("\r\n", false)] {
		let start = "c\nČaj a\nb\n".replace('\n', eol);
		let mut check = |cmd: &str, want: &str| {
			let file = j.config_dir.join("large.txt");
			fs::write(&file, &start).unwrap();
			j.ed.load(if large { Buffer::open_mapped(&file).unwrap() } else { Buffer::from_text(&start) });
			while j.ed.buf.scanning() {
				std::thread::sleep(Duration::from_millis(1));
			}
			j.dirty = false;
			j.cmd.clear();
			let n = j.ed.buf.len_chars();
			(j.ed.anchor, j.ed.caret) = (0, n);
			j.run(&format!(":{cmd}"));
			assert_eq!((j.cmd.as_str(), text(&j)), ("", want.replace('\n', eol)), "{cmd}");
			assert_eq!(j.dirty, text(&j) != start, "{cmd}");
			j.ed.caret
		};
		check("read", "c\nČaj a\nb\n");
		let caret = check("insert", "c\nČX\nYaj a\nb\n");
		assert_eq!(caret, 4 + 2 * eol.len() + large as usize);
		check("replace", "Zaj a\nb\n");
		check("sort", "b\nc\nČaj a\n");
		check("add", "top\nc\nČaj a\nb\n\nend\nx");
		check("all", "");
		check("del", "Čaj a");
	}
	// "del" was two edits, "insert" one
	undo(&mut j);
	assert_eq!(text(&j), "Čaj a\r\nb\r\n");
	undo(&mut j);
	assert_eq!(text(&j), "c\r\nČaj a\r\nb\r\n");
	for (cmd, want) in [("bad1", "E: a/init.lua:8: the buffer has only 4 lines"), ("bad2", "E: a/init.lua:9: usage: buf:line(n), lines and columns are whole numbers from 1"),
		("bad3", "E: a/init.lua:10: usage: buf:line(n), lines"), ("bad4", "E: a/init.lua:11: the end is in front of the start")] {
		j.run(&format!(":{cmd}"));
		assert!(j.cmd.starts_with(want), "{}", j.cmd);
	}
	assert!(!j.ed.changed);
	j.run(":ls");
	j.run(":plugin");                                    // the list is read-only
	j.run(":insert");
	assert_eq!(j.cmd, "E: a/init.lua:2: this buffer cannot be changed");
}

#[test]
fn a_buffer_can_be_edited_from_elsewhere_and_not_after_it_is_closed() {
	let mut j = jot_go("elsewhere", "local b = jot.buf() jot.sleep(0) jot.sleep(0) b:insert('new ') jot.print('ok')", &[("one.txt", "one"), ("two.txt", "two")]);
	j.run(":e one.txt");
	j.run(":go");
	j.run(":e two.txt");
	let two = j.edit_id;
	wait_until(&mut j, |j| j.cmd == "ok");
	assert!(j.edit_id == two && text(&j) == "two" && !j.dirty && j.any_dirty());
	let swap = j.swap_path(&j.doc_path(0), j.doc_id(0));
	assert!(j.swap.is_none() || swap.is_file());         // a crash does not lose it
	j.run(":b one.txt");
	assert!(j.dirty && text(&j) == "new one");
	undo(&mut j);
	assert_eq!(text(&j), "one");
	j.run(":go");
	j.run(":bd!");
	wait_until(&mut j, |j| j.cmd.starts_with("E:"));
	assert_eq!(j.cmd, "E: a/init.lua:2: this buffer is closed");
	assert_eq!(text(&j), "two");
}

#[test]
fn events_reach_the_plugins_and_do_not_go_round_in_circles() {
	let mut j = jot_with("events", "jot.plugin('a')\njot.source('own.lua')", &[
		("plugins/a/init.lua", "seen = {}\nfor _, e in ipairs({ 'open', 'save', 'enter', 'close' }) do\n\tjot.on(e, function(b) seen[#seen + 1] = e .. ' ' .. b.path:match('[^/]*$') end)\nend\n\
			jot.command('seen', function() jot.print(table.concat(seen, ', ')) seen = {} end)\n\
			jot.on('save', function(b) if b:line(1) == 'stamp' then b:insert('x') jot.sleep(0) jot.cmd('w') end end)"),
		("own.lua", "jot.on('save', function(b) n = (n or 0) + 1 jot.cmd('w') end)\njot.command('n', function() jot.print(n) n = 0 end)"),
		("one.txt", "one"),
		("two.txt", "stamp"),
	]);
	let seen = |j: &mut Jot, cmds: &[&str], want: &str| {
		for c in cmds {
			j.run(c);
			j.poll_plugins();
		}
		for _ in 0..30 {
			j.poll_plugins();
			std::thread::sleep(Duration::from_millis(1));
		}
		j.run(":seen");
		assert_eq!(j.cmd, want, "{cmds:?}");
	};
	seen(&mut j, &[":e one.txt", ":e two.txt"], "open one.txt, enter one.txt, open two.txt, enter two.txt");
	// :w, the save that own.lua makes of it, the one of the plugin, and the one own.lua makes of that: there it ends
	seen(&mut j, &[":w"], "save two.txt, save two.txt, save two.txt, save two.txt");
	assert_eq!((text(&j).as_str(), j.dirty), ("xstamp", false));
	j.run(":source own.lua");                            // again: not twice as many functions
	j.run(":n");
	seen(&mut j, &[":b one.txt", ":w"], "enter one.txt, save one.txt, save one.txt");
	j.run(":n");
	assert_eq!(j.cmd, "1");
	seen(&mut j, &[":bd", ":tutor", ":w other.txt"], "close one.txt, enter two.txt");
	let _ = fs::remove_file(j.config_dir.join("other.txt"));
	// a buffer that gets its name by :w
	seen(&mut j, &[":plugin", ":w named.txt"], "save named.txt, enter named.txt, save named.txt");
}

#[test]
fn files_folders_and_opening_at_a_place() {
	let mut j = jot_go("files", "local text = assert(jot.read('sub/a.txt'))\n\
		jot.write('sub/new.txt', text:upper())\n\
		assert(table.concat(jot.list('sub'), ' ') == 'a.txt deep/ new.txt' and #jot.list() > 1)\n\
		local none, why = jot.read('nothing') assert(none == nil and why:find('cannot read'))\n\
		none, why = jot.list('nothing') assert(none == nil and why:find('cannot list'))\n\
		local b = jot.open('sub/new.txt', 2, 3)\n\
		local l, c = b:caret()\n\
		jot.print(b.path:match('[^/]*$'), l, c, b:line(2))\n\
		if arg == 'x' then jot.write('no/folder/x', '') end",
		&[("sub/a.txt", "one\ntwo\n"), ("sub/deep/x", "")]);
	j.run(":go");
	assert_eq!(j.cmd, "new.txt 2 3 TWO");
	j.run(":go x");
	assert!(j.cmd.starts_with("E: a/init.lua:10: cannot write "), "{}", j.cmd);
}

#[test]
fn file_exists_is_true_for_files_only() {
	let mut j = jot_go("file_exists", "local e = jot.file_exists\n\
		jot.print(e('sub/a.txt'), e(jot.cwd() .. '/sub/a.txt'), e('image.png'), e('sub'), e('nothing'), e(''), pcall(e))",
		&[("sub/a.txt", "one")]);
	fs::write(j.config_dir.join("image.png"), [0x89, 0xff, 0x00]).unwrap();
	j.run(":go");
	assert!(j.cmd.starts_with("true true true false false false false "), "{}", j.cmd);
	assert!(j.cmd.contains("usage: jot.file_exists"), "{}", j.cmd);
}

#[test]
fn json_goes_both_ways() {
	let mut j = jot_go("json", r#"local J = jot.json
		local function same(value, text) assert(J.encode(value) == text, J.encode(value)) end
		same({ b = { 1, 4 / 2, 0.5 }, a = 'é"\n', c = false }, '{"a":"é\\"\\n","b":[1,2,0.5],"c":false}')
		same({ {}, J.empty_dict(), J.null }, '[[],{},null]')
		same({ 'x', nil, 'y' }, '["x",null,"y"]')
		same({ [10] = 1 }, '[null,null,null,null,null,null,null,null,null,1]')
		same({ 'x', [3] = 'y', n = 1 }, '{"1":"x","3":"y","n":1}')
		same({ [0] = 'x' }, '{"0":"x"}')
		for _, text in ipairs({ '[]', '{}', 'null', '"x"', '[1,null,{"a":{},"b":[]}]', '-9223372036854775808', ('['):rep(127) .. (']'):rep(127) }) do
			same(J.decode(text), text)
		end
		local d = J.decode('{ "list": [5, 6], "none": null, "big": 1e300 }')
		assert(#d.list == 2 and d.list[1] == 5 and math.type(d.list[1]) == 'integer' and d.none == J.null and d.big == 1e300)
		d = J.decode('{}')
		d.x = 1
		same(d, '{"x":1}')
		local loop = {}
		loop[1] = loop
		for _, bad in ipairs({ loop, { [11] = 1 }, { [math.maxinteger] = 1 }, print or type, 0 / 0, 1 / 0, '\xff', { ['\xff'] = 1 }, { [true] = 1 } }) do assert(not pcall(J.encode, bad)) end
		for _, bad in ipairs({ '', '{', '[1,]', '1 2', '"\xff"', ('['):rep(200) }) do assert(not pcall(J.decode, bad)) end
		if arg == 'none' then J.encode() end
		if arg == 'bad' then J.decode('[1,') end
		jot.print('fine')"#, &[]);
	j.run(":go");
	assert_eq!(j.cmd, "fine");
	j.run(":go none");
	assert!(j.cmd.starts_with("E: a/init.lua:") && j.cmd.contains("usage: jot.json.encode("), "{}", j.cmd);
	j.run(":go bad");
	assert!(j.cmd.starts_with("E: a/init.lua:") && j.cmd.contains("jot.json.decode: EOF") && j.cmd.contains("line 1 column 3"), "{}", j.cmd);
}

#[test]
fn the_json_examples_of_the_tutor_work() {
	let code = |tag: &str| crate::TUTOR.split(&format!("*{tag}*\n")).nth(1).unwrap().split("\nIn Neovim").next().unwrap().lines().filter(|l| l.starts_with('\t')).collect::<Vec<_>>().join("\n");
	let mut j = jot_with("json-tutor", "jot.plugin('a')", &[("plugins/a/init.lua", &format!("{}\n{}", code("jot-json-encode"), code("jot-json-decode")))]);
	for (cmd, want) in [("remember Ann", "I know Ann"), ("remember Bob", "I know Ann, Bob"), (r#"age {"name": "Ann", "age": 30}"#, "Ann is 30")] {
		j.run(&format!(":{cmd}"));
		assert_eq!(j.cmd, want);
	}
	j.run(":age Ann");
	assert!(j.cmd.contains("that is not JSON: jot.json.decode: expected value at line 1 column 1"), "{}", j.cmd);
}

#[test]
fn a_plugin_is_loaded_again_on_request() {
	let mut j = jot_with("reload", "jot.plugin('a', { word = 'hi' })", &[
		("plugins/a/init.lua", "local o = ...\njot.on('save', function() jot.print('old') end)\njot.map('f5', function() end)\njot.command('old', function() jot.sleep(0.05) jot.print('late') end)"),
		("one.txt", "one"),
	]);
	j.run(":old");
	j.cmd = ":plugin a r".to_owned();
	j.build_hits();
	assert!(j.complete(true) && j.cmd == ":plugin a reload", "{}", j.cmd);
	let init = j.config_dir.join("plugins/a/init.lua");
	fs::write(&init, "local o = ...\njot.command('new', function() jot.print(o.word) end)").unwrap();
	j.run(":plugin reload a");
	j.run(":new");
	assert_eq!(j.cmd, "hi");
	j.run(":old");
	assert_eq!(j.cmd, "E: Unknown command old");
	assert!(j.plugins.handlers.is_empty() && j.plugins.sleeping.is_empty() && !j.keymap.iter().any(|k| function_key(&k.1).is_some()));
	fs::write(&init, "error('typo')").unwrap();
	j.run(":plugin reload a");
	assert_eq!(j.cmd, "E: a/init.lua:1: typo");
	fs::write(&init, "jot.command('new', function() end)").unwrap();
	j.run(":plugin reload a");                           // also after it failed
	assert_eq!(j.cmd, "a is loaded again");
	j.run(":plugin reload b");
	assert_eq!(j.cmd, "E: there is no plugin 'b' in the plugins folder");
	#[cfg(unix)]
	{
		fs::write(&init, "jot.command('long', function() jot.run({ 'sleep', '60' }) jot.print('late') end)").unwrap();
		j.run(":plugin reload a");
		j.run(":long");
		let start = Instant::now();
		j.run(":plugin reload a");
		wait_until(&mut j, |j| j.plugins.running.is_empty());
		assert!(start.elapsed().as_secs() < 10 && j.cmd == "a is loaded again");
	}
}

// the example of the tutor, with `sort` as the formatter
#[test]
#[cfg(unix)]
fn a_formatter_runs_before_each_save() {
	let tutor = include_str!("../tutor.txt").replace("\r\n", "\n");
	let start = tutor.find("\tjot.on(\"presave\", function(buf)").unwrap();
	let example = tutor[start..start + tutor[start..].find("\n\tend)\n").unwrap() + 6].replace("rustfmt", "sort");
	let mut j = jot_with("format", "jot.plugin('a')", &[("plugins/a/init.lua", &example), ("one.rs", "b\nc\na\n")]);
	j.run(":e one.rs");
	j.ed.goto_line(3);
	j.ed.insert("x");
	(j.dirty, j.ed.changed) = (true, false);
	j.run(":w");
	wait_until(&mut j, |j| !j.dirty);
	assert_eq!((text(&j).as_str(), j.ed.line_col_1based()), ("b\nc\nxa\n", (3, 2)));
	assert_eq!(fs::read_to_string(j.config_dir.join("one.rs")).unwrap(), "b\nc\nxa\n");
}

#[test]
fn the_text_plugin_works() {
	let Ok(code) = fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins/text/init.lua")) else { return };
	let mut j = jot_with("text_plugin", "jot.plugin('text')", &[("plugins/text/init.lua", &code), ("one.txt", "c\nb\na\nd\n")]);
	j.run(":e one.txt");
	j.run(":sort");
	assert_eq!(j.cmd, "E: text: select some lines first");
	(j.ed.anchor, j.ed.caret) = (0, 6);                  // three whole lines
	j.run(":sort");
	assert_eq!(text(&j), "a\nb\nc\nd\n");
	j.ed.jump_to(0);
	j.run(":today");
	assert!(text(&j).starts_with("20") && text(&j)[10..].starts_with("a\nb"));
	j.run(":w");
	j.poll_plugins();
	assert!(j.cmd.starts_with("saved ") && !j.dirty, "{}", j.cmd);
}

#[test]
#[cfg(unix)]
fn a_plugin_can_ask_jot_to_wait_for_a_program() {
	let mut j = jot_with("wait", "jot.plugin('a')\nloaded = jot.run({ 'echo', 'x' }, { wait = true })\nassert(loaded.code == 0 and loaded.out == 'x\\n')\nassert(jot.run({ 'sh', '-c', 'echo a; sleep 60' }, { wait = 0.2 }).code == 124)", &[
		("plugins/a/init.lua", "local function sh(code, wait) return jot.run({ 'sh', '-c', code }, { wait = wait }) end\n\
			jot.command('out', function() local r = sh('sleep 0.1; echo out; echo err >&2; exit 3', true) jot.print(r.code, r.out, r.err) end)\n\
			jot.command('slow', function() local r = sh('echo a; sleep 60', 0.2) jot.print(r.code, r.out) end)\n\
			jot.command('sorted', function() table.sort({ 1, 2 }, function() sh('true', 1) return false end) jot.print('ok') end)\n\
			jot.command('bad', function() jot.run({ 'true' }, { wait = 0 }) end)\n\
			jot.command('none', function() jot.run({ 'no-such-program' }, { wait = 1 }) end)\n\
			jot.command('stuck', function() local ok, why = pcall(sh, 'sleep 60', true) jot.print(ok, why) sh('sleep 60', true) end)\n\
			local said = ''\n\
			jot.command('inner', function() sh('sleep 0.1', true) said = said .. '1' sh('sleep 0.1', true) said = said .. '2' end)\n\
			jot.command('outer', function() jot.cmd('inner') said = said .. '3' jot.print(said) end)\n\
			jot.command('beside', function() jot.sleep(0.01) said = said .. 'x' end)"),
	]);
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
	let start = Instant::now();
	for (cmd, want) in [("out", "3 out\n err\n"), ("slow", "124 a\n"), ("sorted", "ok"), ("bad", "E: a/init.lua:5: usage: jot.run"), ("none", "E: a/init.lua:6: could not run no-such-program")] {
		j.run(&format!(":{cmd}"));
		assert_eq!(j.frozen(), matches!(cmd, "out" | "slow"));
		wait_until(&mut j, |j| !j.frozen());
		assert!(j.cmd.starts_with(want), "{}", j.cmd);
	}
	// a command inside of another comes to its end first, and nothing runs beside it
	j.run(":beside");
	j.run(":outer");
	wait_until(&mut j, |j| j.cmd == "123");
	// Ctrl+C
	j.run(":stuck");
	std::thread::sleep(Duration::from_millis(350));
	assert_eq!(j.frozen_label().as_deref(), Some("waiting for sh, Ctrl+C stops it"));
	j.interrupt();
	assert_eq!((j.cmd.as_str(), j.frozen()), ("false interrupted", true));
	j.interrupt();
	assert_eq!((j.cmd.as_str(), j.frozen(), j.plugins.running.len()), ("E: a: interrupted", false, 0));
	assert!(start.elapsed().as_secs() < 20);
}

#[test]
fn a_plugin_stays_disabled_until_it_is_enabled() {
	let files = [
		("plugins/a/init.lua", "local o = ...\njot.command('aa', function() jot.print('a', o.x) end)\njot.map('f5', function() end)"),
		("plugins/b/init.lua", "jot.command('bb', function() jot.print('b') end)"),
		("plugins/.git/init.lua", "error('no')"),
		("plugins/notes/readme.txt", ""),
	];
	let mut j = jot_with("disable", "jot.plugin('a', { x = 'opt' }) jot.plugin('b')", &files);
	let run = |j: &mut Jot, c: &str| { j.run(c); j.cmd.clone() };
	assert_eq!((run(&mut j, ":aa"), run(&mut j, ":bb")), ("a opt".to_owned(), "b".to_owned()));
	assert_eq!(j.plugin_hits(), ["a disable", "a reload", "b disable", "b reload"]);
	assert_eq!(run(&mut j, ":plugin a disable"), "a is disabled");
	assert_eq!(run(&mut j, ":plugin b disable"), "b is disabled");
	assert_eq!(run(&mut j, ":plugin b disable"), "b is disabled already");
	assert_eq!(run(&mut j, ":plugin nope disable"), "E: there is no plugin 'nope' in the plugins folder");
	assert!(run(&mut j, ":plugin a").starts_with("E: usage"));
	assert_eq!(run(&mut j, ":plugin a reload"), "E: a is disabled (:plugin a enable)");
	assert_eq!(run(&mut j, ":aa"), "E: Unknown command aa");
	assert!(!j.keymap.iter().any(|m| crate::key_label(&m.0) == "f5"));

	// the next start, also for the one that settings.lua names
	let mut k = new_jot();
	(k.work_dir, k.config_dir) = (j.work_dir.clone(), j.config_dir.clone());
	k.load_config();
	assert!(k.cmd.starts_with("Sourced"), "{}", k.cmd);
	assert_eq!((run(&mut k, ":aa"), run(&mut k, ":bb")), ("E: Unknown command aa".to_owned(), "E: Unknown command bb".to_owned()));
	k.run(":plugin");
	assert!(text(&k).contains("a  disabled\nb  disabled"), "{}", text(&k));
	assert_eq!(run(&mut k, ":plugin a enable"), "a is enabled");
	assert_eq!(run(&mut k, ":aa"), "a opt");
	assert_eq!(run(&mut k, ":plugin a enable"), "a is enabled already");
	assert_eq!(k.disabled_plugins(), ["b"]);

	// settings.lua again: options that are not there any more are gone, and so is a folder
	fs::write(k.config_dir.join(SETTINGS_FILE), "jot.plugin('a')").unwrap();
	fs::remove_dir_all(k.config_dir.join("plugins/b")).unwrap();
	let settings = k.config_dir.join(SETTINGS_FILE).display().to_string();
	k.run(&format!(":source {settings}"));
	assert_eq!((run(&mut k, ":aa"), k.plugins.names().count()), ("a nil".to_owned(), 1));

	// it names what is not there, and the others run
	fs::write(k.config_dir.join(SETTINGS_FILE), "jot.plugin('gone') jot.plugin('notes') jot.plugin('a')").unwrap();
	let said = run(&mut k, &format!(":source {settings}"));
	assert!(said.starts_with("E: ") && said.contains("there is no folder ") && said.contains("gone"), "{said}");
	assert_eq!(run(&mut k, ":aa"), "a nil");
	k.run(":plugin");
	assert!(text(&k).contains("gone  not loaded") && text(&k).contains("there is no init.lua in "), "{}", text(&k));
	// and one that it does not name any more stops
	fs::write(k.config_dir.join(SETTINGS_FILE), "").unwrap();
	k.run(&format!(":source {settings}"));
	assert_eq!(run(&mut k, ":aa"), "E: Unknown command aa");
}

// as with BufUnload in Neovim: the text is still there, for as long as the function does not let Jot go on
#[test]
#[cfg(unix)]
fn a_buffer_that_closes_can_be_read() {
	let mut j = jot_with("closed", "jot.plugin('a')", &[
		("plugins/a/init.lua", "local function log(s) jot.write('log.txt', (jot.read('log.txt') or '') .. s .. ' ') end\n\
			jot.on('close', function(b)\n\
				jot.run({ 'sleep', '0.1' }, { wait = true })\n\
				log(b:text() .. b:count() .. tostring(pcall(b.insert, b, 'x')))\n\
				jot.sleep(1)\n\
				log(tostring(pcall(b.text, b)))\n\
			end)"),
		("one.txt", "one"),
		("two.txt", "two"),
	]);
	j.run(":e one.txt");
	j.run(":e two.txt");
	for (command, n) in [(":bd", 2), (":bd!", 4)] {        // the second one is the last buffer, with a change
		j.ed.insert("+");
		j.dirty = command == ":bd!";
		j.run(command);
		wait_until(&mut j, |j| fs::read_to_string(j.config_dir.join("log.txt")).is_ok_and(|t| t.split_whitespace().count() == n));
	}
	assert_eq!(fs::read_to_string(j.config_dir.join("log.txt")).unwrap(), "+two1false false +one1false false ");
	assert!(j.plugins.closed.is_empty());
}

#[test]
fn another_buffer_that_closes_can_be_read() {
	let mut j = jot_with("closed_other", "jot.on('close', function(b) jot.print(b:text()) end)", &[("one.txt", "one"), ("two.txt", "two")]);
	j.run(":e one.txt");
	j.run(":e two.txt");
	j.run(":bd one.txt");
	wait_until(&mut j, |j| j.cmd == "one");
	assert_eq!(text(&j), "two");
}

// the code of a save and of "quit" is done before the window goes
#[test]
#[cfg(unix)]
fn closing_waits_for_the_plugins_that_ask_for_it() {
	let mut j = jot_with("quit", "jot.plugin('a')", &[
		("plugins/a/init.lua", "local function log(s) jot.write('log.txt', (jot.read('log.txt') or '') .. s .. ' ') end\n\
			jot.on('save', function() jot.run({ 'sleep', '0.1' }, { wait = true }) log('save') end)\n\
			jot.on('save', function() log('second') end)\n\
			jot.on('close', function(b) log(b.path:match('[^/]*$')) end)\n\
			jot.on('quit', function(b) log('quit:' .. b.path:match('[^/]*$')) jot.run({ 'sleep', '0.1' }, { wait = true }) log('done') jot.run({ 'true' }) log('never') end)"),
		("one.txt", "one"),
		("two.txt", "two"),
		("three.txt", "three"),
	]);
	j.run(":e three.txt");
	j.run(":e two.txt");
	j.run(":e one.txt");
	j.dirty = true;
	j.run(":qa");                                         // refused: no event
	j.poll_plugins();
	j.run(":b three.txt");
	j.run(":bd");                                        // told now, and not again
	j.run(":b one.txt");
	j.run(":wqa");
	assert!(j.close && !j.may_close());
	for _ in 0..500 {
		if j.may_close() {
			break;
		}
		std::thread::sleep(Duration::from_millis(2));
	}
	assert!(j.may_close());                              // and it is told once
	assert_eq!(fs::read_to_string(j.config_dir.join("log.txt")).unwrap(), "three.txt save second two.txt one.txt quit:one.txt done ");
}

// the bar names the line that Lua itself does, which is where it noticed: `lua` says the same about these
#[test]
fn a_mistake_is_reported_with_its_line() {
	let mut j = jot_with("lines", "jot.plugin('a')", &[("plugins/a/init.lua", "")]);
	for (code, want) in [
		("-- one\njot.command('a', function()\n\tjot.print('x)\nend)", "a/init.lua:3: unfinished string near ''x)'"),
		("-- one\njot.command('a', function()\n\tjot.print(('x')\nend)", "a/init.lua:4: ')' expected (to close '(' at line 3) near 'end'"),
		("-- one\njot.command('a', function()\n\tif x then\nend)\n\n", "a/init.lua:4: unexpected symbol near ')'"),
		("-- one\n\njot.comand('a')", "a/init.lua:3: attempt to call a nil value (field 'comand')"),
	] {
		for eol in ["\n", "\r\n"] {
			fs::write(j.config_dir.join("plugins/a/init.lua"), code.replace('\n', eol)).unwrap();
			j.run(":plugin reload a");
			assert_eq!(j.cmd, format!("E: {want}"));
		}
	}
}

#[test]
fn a_plugin_has_a_help_page() {
	let mut j = jot_with("help", "jot.plugin('a')", &[
		("plugins/a/init.lua", ""),
		("plugins/a/doc/a.txt", "\u{feff}A\nsee [Options](*opts*)\nOPTIONS *opts*\n"),
		("plugins/b/init.lua", ""),
		("one.txt", "one"),
	]);
	j.run(":e one.txt");
	j.run(":plugin a disable");
	j.run(":help a");
	assert_eq!((j.filename.as_str(), text(&j).starts_with("A\nsee"), j.docs.len()), ("[Help a]", true, 2), "{}", j.cmd);
	j.ed.jump_to(8);
	j.ed.conceal = true;                                  // the view does that
	j.run(":follow");
	assert_eq!(j.ed.line_col_1based().0, 3);
	j.run(":help");                                       // another page has its own way back
	j.run(":back");
	assert!(j.cmd.starts_with("E: "), "{}", j.cmd);
	j.run(":help a");
	j.run(":back");
	assert_eq!((j.ed.caret, j.docs.len()), (8, 3));
	j.run(":w");
	assert!(j.cmd.starts_with("E: a help page"), "{}", j.cmd);
	fs::write(j.config_dir.join("plugins/a/doc/a.txt"), "new").unwrap();
	j.run(":e");
	assert_eq!(text(&j), "new");
	for (name, says) in [("b", "E: the plugin b has no help page (doc/b.txt"), ("../a", "E: there is no plugin ../a"), ("x", "E: there is no plugin x")] {
		j.run(&format!(":help {name}"));
		assert!(j.cmd.starts_with(says), "{}", j.cmd);
	}
	j.run(":plugin");
	assert!(text(&j).contains("\t:help a\n") && !text(&j).contains(":help b"), "{}", text(&j));
	j.cmd = ":help ".to_owned();
	j.build_hits();
	assert_eq!(j.hits, ["a"]);
}

// the help pages that are in this repository: every link has its place
#[test]
fn the_links_of_the_help_pages_work() {
	for page in ["plugins/finder/doc/finder.txt", "plugins/git/doc/git.txt"] {
		let Ok(text) = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(page)) else { continue };
		let lines: Vec<&str> = text.lines().collect();
		for link in lines.iter().flat_map(|l| crate::links::scan(l).links) {
			if let crate::links::Target::Anchor(name) = crate::links::parse_target(&link.target) {
				assert!(crate::links::find_anchor(&lines, 0, &name).is_some(), "{page}: {name}");
			}
		}
	}
}

// `sort` stands for a formatter
const PRESAVE: &str = "local function format(wait, program) return function(buf)\n\
	if not buf.path:find('%.srt$') then return end\n\
	local r = jot.run(program or { 'sort' }, { stdin = buf:text(), wait = wait })\n\
	if r.code ~= 0 then error('no: ' .. r.err, 0) end\n\
	buf:replace(1, 1, buf:count(), #buf:line(buf:count()) + 1, r.out)\n\
	end end\n\
	jot.on('presave', format(true))\n\
	jot.on('presave', function(buf) if buf.path:find('bad') then format(true, { 'sh', '-c', 'echo broken >&2; exit 1' })(buf) end if buf.path:find('slow') then jot.run({ 'sleep', '60' }, { wait = true }) end end)\n\
	jot.on('presave', function(buf) jot.sleep(0) said = (said or '') .. 'late' end)\n\
	jot.on('save', function(buf) said = (said or '') .. buf:line(1) .. ' ' end)\n\
	jot.command('said', function() jot.print(said) said = nil end)\n\
	jot.command('both', function() jot.cmd('w') jot.print(jot.read(jot.buf().path)) end)";

#[test]
fn a_plugin_changes_the_text_before_a_save() {
	let mut j = jot_with("presave", "jot.plugin('a')", &[
		("plugins/a/init.lua", PRESAVE),
		("one.srt", "b\na\n"), ("two.srt", "d\nc\n"), ("bad.srt", "f\ne\n"), ("slow.srt", "h\ng\n"), ("plain.txt", "z\ny\n"),
	]);
	let read = |j: &Jot, name: &str| fs::read_to_string(j.config_dir.join(name)).unwrap();
	let edit = |j: &mut Jot| { j.ed.jump_to(0); j.ed.insert("x"); (j.dirty, j.ed.changed) = (true, false); };
	j.run(":e one.srt");
	edit(&mut j);
	j.run(":w");
	assert!(j.frozen() && read(&j, "one.srt") == "b\na\n");
	wait_until(&mut j, |j| !j.dirty);
	assert_eq!((read(&j, "one.srt").as_str(), j.cmd.contains("one.srt")), ("a\nxb\n", true), "{}", j.cmd);
	wait_until(&mut j, |j| j.plugins.sleeping.is_empty() && j.plugins.events.is_empty());
	j.run(":said");
	assert!(j.cmd.contains("a ") && j.cmd.contains("late"), "{}", j.cmd);

	// jot.cmd("w") is done when the next line runs
	edit(&mut j);
	j.run(":both");
	wait_until(&mut j, |j| j.cmd == "xa\nxb\n");

	// it fails: saved as it is
	j.run(":e bad.srt");
	edit(&mut j);
	j.run(":w");
	wait_until(&mut j, |j| !j.dirty);
	assert_eq!(read(&j, "bad.srt"), "e\nxf\n");               // the first function did its work
	assert!(j.cmd.contains("bad.srt") && j.cmd.contains("no: broken") && !j.cmd.starts_with("E:"), "{}", j.cmd);
	j.run(":e slow.srt");
	edit(&mut j);
	j.run(":w");
	wait_until(&mut j, |j| j.frozen_label().is_some_and(|l| l.contains("sleep")));
	assert!(j.dirty);
	j.interrupt();
	wait_until(&mut j, |j| !j.dirty);
	assert_eq!(read(&j, "slow.srt"), "g\nxh\n");

	// all of them, and then it closes
	fs::remove_file(j.config_dir.join("slow.srt")).unwrap();
	j.run(":bd!");
	j.run(":e two.srt");
	edit(&mut j);
	j.run(":b one.srt");
	edit(&mut j);
	j.run(":e plain.txt");
	edit(&mut j);
	j.run(":w copy.srt");                                  // a copy under another name is no save of the buffer
	assert_eq!(read(&j, "copy.srt"), "xz\ny\n");
	j.run(":wqa");
	assert!(j.frozen() && !j.close);
	wait_until(&mut j, |j| j.close);
	assert_eq!((read(&j, "two.srt"), read(&j, "one.srt"), read(&j, "plain.txt")), ("c\nxd\n".into(), "xb\nxxa\n".into(), "xz\ny\n".into()));
}

#[test]
fn leaving_a_buffer_and_changing_the_folder() {
	let mut j = jot_with("leave", "jot.plugin('a')", &[
		("plugins/a/init.lua", "said = ''\n\
			local function log(s) said = said .. s .. ' ' end\n\
			jot.on('leave', function(buf) log('leave:' .. buf.path:match('[^/]*$') .. tostring(jot.buf().id == buf.id)) if buf:changed() then jot.cmd('w') end end)\n\
			jot.on('enter', function(buf) log('enter:' .. buf.path:match('[^/]*$') .. tostring(buf:changed())) end)\n\
			jot.on('dirchanged', function(dir) log(dir:match('[^/]*$')) end)\n\
			jot.command('said', function() jot.print(said) said = '' end)"),
		("one.txt", "one"), ("two.txt", "two"), ("sub/x", ""),
	]);
	let seen = |j: &mut Jot, cmds: &[&str]| {
		for c in cmds { j.run(c); }
		for _ in 0..3 { j.poll_plugins(); }
		j.run(":said");
		j.cmd.trim().to_owned()
	};
	assert_eq!(seen(&mut j, &[":e one.txt"]), "enter:one.txtfalse");
	j.ed.insert("x");
	(j.dirty, j.ed.changed) = (true, false);
	assert_eq!(seen(&mut j, &[":e two.txt"]), "leave:one.txttrue enter:two.txtfalse");
	assert_eq!((fs::read_to_string(j.config_dir.join("one.txt")).unwrap().as_str(), text(&j).as_str(), j.dirty, j.any_dirty()), ("xone", "two", false, false));
	assert_eq!(seen(&mut j, &[":help"]), "leave:two.txttrue");
	assert_eq!(seen(&mut j, &[":b one.txt"]), "enter:one.txtfalse");
	assert_eq!(seen(&mut j, &[":bd"]), "enter:two.txtfalse");      // closed, not left
	assert_eq!(seen(&mut j, &[":cd sub", ":cd ."]), "sub");
	assert_eq!(seen(&mut j, &[":cd nowhere"]), "");
}

#[test]
fn a_plugin_hears_of_changes_in_a_folder() {
	let mut j = jot_with("watch", "jot.plugin('a')", &[
		("plugins/a/init.lua", "said = ''\n\
			local function log(what) return function(path) said = said .. what .. ':' .. path .. ' ' jot.print(said) end end\n\
			one = jot.watch('one', log('one'))\n\
			jot.watch('two', log('two'))\n\
			jot.watch('file.txt', log('file'))\n\
			jot.command('stop', function() one:stop() one:stop() end)\n\
			jot.command('said', function() jot.print(said) said = '' end)\n\
			jot.command('hold', function()\n\
				local _ <close> = setmetatable({}, { __close = function() said = said .. 'closed ' end })\n\
				local w = jot.window({ cols = 5, rows = 1 })\n\
				jot.wait(w)\n\
			end)\n\
			jot.command('fail', function() local _ <close> = setmetatable({}, { __close = function() said = said .. 'failed ' end }) error('x') end)"),
		("one/x", ""), ("one/in/y", ""), ("two/x", ""), ("file.txt", "1"),
	]);
	let said = |j: &mut Jot| { j.run(":said"); j.cmd.trim().to_owned() };
	std::thread::sleep(Duration::from_millis(20));           // the clock of the disk is not so fine
	for i in 0..20 { fs::write(j.config_dir.join(format!("one/new{i}")), "").unwrap(); }
	fs::write(j.config_dir.join("one/in/z"), "").unwrap();
	fs::write(j.config_dir.join("two/x"), "other").unwrap();       // what is in a file does not count for its folder
	wait_until(&mut j, |j| j.cmd.contains("one"));
	assert_eq!(said(&mut j), "one:one");
	fs::write(j.config_dir.join("file.txt"), "12").unwrap();
	wait_until(&mut j, |j| j.cmd.contains("file"));
	j.run(":stop");
	// it can be deleted, and that is a change
	fs::remove_dir_all(j.config_dir.join("one")).unwrap();
	fs::remove_dir_all(j.config_dir.join("two")).unwrap();
	wait_until(&mut j, |j| j.cmd.contains("two"));
	assert_eq!(said(&mut j), "file:file.txt two:two");

	// a call that is stopped or that fails closes its variables
	j.run(":hold");
	j.close_windows();
	assert_eq!(said(&mut j), "closed");
	j.run(":fail");
	assert_eq!(said(&mut j), "failed");
	assert_eq!(j.plugins.watches.len(), 2);
	j.run(":plugin a disable");
	assert_eq!(j.plugins.watches.len(), 0);
}

// code of a configuration file
fn jot_lua(j: &mut Jot, code: &str) {
	config::run(&j.lua.clone(), "t.lua", code, &mut |what, a, b| j.host(what, a, b)).unwrap();
}

#[test]
fn shortcuts_can_be_read() {
	let mut j = jot_go("keymap", "if arg == 'all' then\n\
			local all = {}\n\
			for _, m in ipairs(jot.keymap()) do all[#all + 1] = m.key .. (m.fn and ' fn' or ' ' .. m.text) end\n\
			return jot.show('keys', table.concat(all, '\\n'))\n\
		end\n\
		local m = jot.keymap(arg)\n\
		if m and m.fn then m.fn() else jot.print(m and m.key .. ' ' .. m.text) end", &[]);
	j.run(":map ctrl+k a :wa<CR>");
	jot_lua(&mut j, "jot.map('f6', function() jot.print('from f6') end)");
	for (arg, want) in [("Ctrl+S", "ctrl+s :w<CR>"), ("ctrl+k  a", "ctrl+k a :wa<CR>"), ("f6", "from f6"), ("f7", "nil")] {
		j.run(&format!(":go {arg}"));
		assert_eq!(j.cmd, want);
	}
	for bad in ["nokey", ""] {                          // "" is no key either, and not all of them
		j.run(&format!(":go {bad}"));
		assert!(j.cmd.starts_with(&format!("E: a/init.lua:7: '{bad}' is not a key")), "{}", j.cmd);
	}
	j.run(":unmap ctrl+s");
	j.run(":go ctrl+s");
	assert_eq!(j.cmd, "nil");
	let count = j.keymap.len();
	j.run(":go all");
	let all = text(&j);
	assert!(all.contains("\nf6 fn\n") && all.contains("\nctrl+k a :wa<CR>\n") && !all.contains("ctrl+s "), "{all}");
	assert_eq!(all.trim_end().lines().count(), count + 1);
}

#[test]
fn a_plugin_lists_the_buffers_and_goes_to_one() {
	let mut j = jot_go("bufs", "local all = jot.bufs()\n\
		if arg ~= '' then all[tonumber(arg)]:switch() return jot.print('now ' .. jot.buf():name()) end\n\
		local names = {}\n\
		for _, b in ipairs(all) do names[#names + 1] = b:name() .. (b.path and '' or '-') .. (b:changed() and '+' or '') .. (b.id == jot.buf().id and '*' or '') end\n\
		jot.print(table.concat(names, ' '))", &[("one.txt", "one"), ("two.txt", "two")]);
	jot_lua(&mut j, "jot.on('leave', function(b) left = b:name() end)\njot.on('close', function(b) closed = b:name() end)\n\
		jot.command('seen', function() jot.print(left, closed) end)\n\
		jot.command('stale', function() local b = jot.buf() jot.cmd('bd!') b:switch() end)");
	for c in [":e one.txt", ":e two.txt", ":tutor"] {
		j.run(c);
	}
	j.run(":b two.txt");
	j.ed.insert("x");
	(j.dirty, j.ed.changed) = (true, false);
	j.run(":go");
	let before = j.cmd.clone();
	assert!(before.starts_with("one.txt two.txt+* ") && before.ends_with('-'), "{before}");
	j.poll_plugins();
	j.run(":go 1");
	assert_eq!((j.cmd.as_str(), text(&j).as_str(), j.any_dirty()), ("now one.txt", "one", true));
	j.poll_plugins();
	j.run(":go 3");                                      // one without a file
	assert!(j.cmd.starts_with("now ") && is_page(&j.filename), "{}", j.cmd);
	j.run(":go 2");
	assert_eq!(text(&j), "xtwo");                        // with its changes
	j.run(":go 1");
	j.run(":stale");
	assert!(j.cmd.ends_with("this buffer is closed"), "{}", j.cmd);
	for _ in 0..5 {
		j.poll_plugins();
	}
	j.run(":seen");
	assert!(j.cmd.ends_with(" one.txt"), "{}", j.cmd);
}

// the example of the tutor, and a terminal that is a buffer
#[test]
fn the_unsaved_command_of_the_tutor_works() {
	let tutor = include_str!("../tutor.txt").replace("\r\n", "\n");
	let start = tutor.find("\tjot.command(\"unsaved\"").unwrap();
	let end = start + tutor[start..].find("\n\tend)\n").unwrap() + 6;
	let mut j = jot_go("unsaved", "jot.bufs()[1]:switch() jot.print(#jot.bufs(), jot.buf():name())", &[("one.txt", "one"), ("two.txt", "two")]);
	jot_lua(&mut j, &tutor[start..end]);
	j.run(":e one.txt");
	j.run(":unsaved");
	assert_eq!(j.cmd, "everything is saved");
	j.ed.insert("x");
	(j.dirty, j.ed.changed) = (true, false);
	j.run(":e two.txt");
	j.run(":unsaved");
	assert_eq!(text(&j), "xone");
	j.run(":bd!");
	j.run(":term full");
	j.run(":go");
	assert_eq!((j.cmd.as_str(), text(&j).as_str()), ("2 two.txt", "two"));
}

#[test]
fn a_plugin_knows_the_working_folder_and_has_one_for_its_data() {
	let example = include_str!("../tutor.txt").replace("\r\n", "\n");
	let example = &example[example.find("\tjot.command(\"count\"").unwrap()..];
	let example = &example[..example.find("\n\tend)").unwrap() + 6];
	let mut j = jot_with("data", "jot.plugin('a')\njot.command('mine', function() jot.print(jot.data()) end)", &[
		("plugins/a/init.lua", &format!("at_start = jot.data()\n{example}\njot.command('where', function() jot.print(jot.cwd(), jot.data() == at_start, at_start) end)")),
		("sub/x", ""),
	]);
	assert!(j.cmd.starts_with("Sourced"), "{}", j.cmd);
	let dir = j.config_dir.to_string_lossy().replace('\\', "/");
	j.run(":where");
	assert_eq!(j.cmd, format!("{dir} true {dir}/data/a"));
	j.run(":cd sub");
	j.run(":where");
	assert_eq!(j.cmd, format!("{dir}/sub true {dir}/data/a"));
	j.run(":mine");
	assert_eq!(j.cmd, format!("{dir}/data"));
	// what is kept is there after the plugin was loaded again, and a folder that is gone is made again
	j.run(":count");
	j.run(":plugin a reload");
	j.run(":count");
	assert_eq!(j.cmd, format!("run 2 times, now in {dir}/sub"));
	fs::remove_dir_all(j.config_dir.join("data")).unwrap();
	j.run(":count");
	assert_eq!(j.cmd, format!("run 1 times, now in {dir}/sub"));
	// where no folder can be made, the error says so
	fs::remove_dir_all(j.config_dir.join("data")).unwrap();
	fs::write(j.config_dir.join("data"), "").unwrap();
	j.run(":count");
	assert!(j.cmd.starts_with("E: a/init.lua:3: cannot create "), "{}", j.cmd);
}

#[test]
fn a_window_shows_a_buffer_with_what_is_not_saved() {
	let mut j = jot_with("window_buf", "jot.plugin('a')", &[
		("plugins/a/init.lua", "jot.command('peek', function(arg)\n\
				local buf = jot.buf()\n\
				local w = jot.window({ cols = 9, rows = 2 })\n\
				w:buf(buf, 2)\n\
				if arg == 'edit' then buf:insert('new ') end\n\
				if arg == 'again' then buf:insert('new ') w:buf(buf, 99) end\n\
				if arg == 'file' then w:file(buf.path, 1) end\n\
				jot.wait(w)\n\
			end)\n\
			jot.command('wrong', function() jot.window({}):buf('one.txt') end)"),
		("one.txt", "one\ntwo"),
	]);
	let shown = |j: &mut Jot, arg: &str| {
		j.run(&format!(":peek {arg}"));
		let w = &j.plugins.windows.list[0];
		let r = (w.text(), w.selected);
		j.close_windows();
		r
	};
	j.ed.insert("a\nb");
	assert_eq!(shown(&mut j, ""), ("a\nb".to_owned(), Some(1)));                       // without a file
	(j.dirty, j.ed.changed) = (true, false);
	j.run(":e one.txt");
	j.ed.insert("x");
	assert_eq!(shown(&mut j, ""), ("xone\ntwo".to_owned(), Some(1)));
	assert_eq!(shown(&mut j, "edit"), ("xone\ntwo".to_owned(), Some(1)));              // as it was at that moment
	assert_eq!(shown(&mut j, "again"), ("xnew new one\ntwo".to_owned(), Some(1)));     // no further than the last line
	j.run(":peek file");                                                             // that is still the one on the disk
	wait_until(&mut j, |j| j.plugins.windows.list[0].text() == "one\ntwo");
	j.close_windows();
	j.run(":wrong");
	assert!(j.cmd.contains("usage: w:buf(jot.buf(), line)"), "{}", j.cmd);
}
