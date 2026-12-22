use super::*;

// runs a file and returns what it asked the host for; the host refuses anything with "bad" in it
fn asked(text: &str) -> (Vec<String>, Result<(), String>) {
	let mut got = Vec::new();
	let r = run(&new_lua(), "t.lua", text, &mut |what, a, b| {
		got.push(format!("{what} {a} {b}").trim_end().to_owned());
		a.contains("bad").then(|| "refused".to_owned())
	});
	(got, r)
}

fn error(text: &str) -> String {
	asked(text).1.unwrap_err()
}

#[test]
fn the_jot_table_asks_the_host() {
	let (got, r) = asked("\u{feff}jot.opt.number = true\njot.opt.wrap = false\njot.opt.ligatures = false\njot.opt.cfontsize = 8 * 2\njot.opt.syntax = { 'python', 'rust' }\nlocal c = jot.color\nc['function'] = '#112233'\njot.map('ctrl+o', ':e ')\njot.unmap('f5')\njot.source('x.lua')\njot.cmd('cd ~')");
	assert_eq!(r, Ok(()));
	assert_eq!(got, ["set number", "set nowrap", "set noligatures", "set cfontsize 16", "set syntax python rust", "color function #112233", "map ctrl+o :e", "unmap f5", "source x.lua", "cmd cd ~"]);
}

#[test]
fn errors_name_the_line_and_stop_the_file() {
	let (got, r) = asked("jot.opt.number = true\n\njot.opt.bad = true\njot.opt.wrap = true");
	assert_eq!((got.len(), r), (2, Err("t.lua:3: refused".to_owned())));
	assert_eq!(error("\njot.map('bad', 'x')"), "t.lua:2: refused");
	assert_eq!(error("\njot.cmd('bad')"), "t.lua:2: refused");
	assert_eq!(error("\njot.color.bad = '#000000'"), "t.lua:2: refused");
	assert!(error("\n\nlocal x = = 1").starts_with("t.lua:3: "));
	assert!(error("jot.opt.number = 'off'").starts_with("t.lua:1: number is not an option that takes a value"));
	assert!(error("jot.opt.font = nil").starts_with("t.lua:1: font cannot be a nil"));
	assert!(error("local x = jot.opt.number").starts_with("t.lua:1: jot.opt.number can only be set"));
	assert!(error("jot.map('f5', function() end)").starts_with("t.lua:1: usage: jot.map"));
	assert_eq!(asked("pcall(jot.cmd, 'bad') jot.cmd('x')").1, Ok(()));
}

#[test]
fn a_file_has_no_way_to_files_or_programs() {
	for name in ["os", "io", "package", "require", "debug", "load", "loadfile", "dofile"] {
		assert_eq!(asked(&format!("assert({name} == nil)")).1, Ok(()), "{name}");
	}
	assert!(run(&new_lua(), "t.lua", "\x1bLua", &mut |_, _, _| None).is_err(), "compiled Lua is refused");
}

#[test]
fn functions_of_jot_that_a_file_kept_work_in_the_next_one() {
	let lua = new_lua();
	run(&lua, "a.lua", "local cmd = jot.cmd; function later() cmd('hello') end", &mut |_, _, _| None).unwrap();
	let mut got = String::new();
	run(&lua, "b.lua", "later()", &mut |_, a, _| { got = a.to_owned(); None }).unwrap();
	assert_eq!(got, "hello");
	assert!(servers(&lua, "s.lua", "later()").unwrap_err().contains("cannot be used here"));
}

#[test]
fn data_files_return_tables() {
	let lua = new_lua();
	let s = servers(&lua, "s.lua", r#"return { { ext = "rs", cmd = "rust-analyzer" }, { ext = { "ts:typescript", "js" }, cmd = "x --stdio", markers = { ".git" } } }"#).unwrap();
	assert_eq!((s.len(), s[1].exts.len(), s[1].cmd.as_str(), s[1].markers[0].as_str()), (2, 2, "x --stdio", ".git"));
	assert!(servers(&lua, "s.lua", "").unwrap().is_empty());
	assert!(servers(&lua, "s.lua", "return { { ext = 'rs', cmd = 'a' }, { ext = 'c' } }").err().unwrap().starts_with("s.lua: server 2"));
	assert!(servers(&lua, "s.lua", "return 5").err().unwrap().contains("must return a table"));
	let c = comments(&lua, "l.lua", r##"return { ["//"] = { "rs", ".C" }, ["#"] = "Makefile" }"##).unwrap();
	assert_eq!(c, [("c", "//"), ("makefile", "#"), ("rs", "//")].map(|(a, b)| (a.to_owned(), b.to_owned())));
	assert!(comments(&lua, "l.lua", "return { 'rs' }").is_err());
}

#[test]
fn old_files_become_lua_that_asks_for_the_same() {
	let old = "# Mine\n#map f5 :w<CR>\n#[[ not a long comment\nsource colors.jot\n:set number\nset nowrap # no wrapping\nset rnu 5\nset syntax python rust\nset syntax c\nset pairs ()\"\"\nset pairs+=<>\nset swap\nset font C:\\a.ttf\nset end\ncolor function 112233\ncolor tab default\nmap ctrl+q :q<CR>\nunmap ctrl+h\ncd ~/x\n";
	let new = migrate::commands(old);
	assert!(new.contains("-- Mine\n--jot.map(\"f5\", \":w<CR>\")\n-- [[ not a long") && new.contains("jot.opt.wrap = false -- no wrapping"), "{new}");
	let (got, r) = asked(&new);
	assert_eq!(r, Ok(()), "{new}");
	assert_eq!(got, ["source colors.lua", "set number", "set nowrap", "set rnu 5", "set syntax python rust", "set syntax c", "set pairs ()\"\"", "cmd set pairs+=<>", "set swap",
		"set font C:\\a.ttf", "cmd set end", "color function #112233", "color tab default", "map ctrl+q :q<CR>", "unmap ctrl+h", "cmd cd ~/x"]);
	assert!(!migrate::has_commands("# only\n\n#lsp rs x\n") && migrate::has_commands(old));

	let lua = new_lua();
	let new = migrate::servers("# my servers\nlsp rs rust-analyzer # good\n#lsp go gopls\nlsp gd,tscn markers=project.godot,.git tcp://127.0.0.1:6005\nnonsense\n");
	let s = servers(&lua, "s.lua", &new).unwrap_or_else(|e| panic!("{e}\n{new}"));
	assert_eq!((s.len(), s[0].cmd.as_str(), s[1].exts.join(","), s[1].markers.join(",")), (2, "rust-analyzer", "gd,tscn".to_owned(), "project.godot,.git".to_owned()));
	let new = migrate::languages("comment rs,c //\ncomment py #\ncomment vim \"\ncomment go,rs //\ncomment c #\n");
	let c = comments(&lua, "l.lua", &new).unwrap_or_else(|e| panic!("{e}\n{new}"));
	assert_eq!(c, [("c", "//"), ("go", "//"), ("py", "#"), ("rs", "//"), ("vim", "\"")].map(|(a, b)| (a.to_owned(), b.to_owned())));
}
