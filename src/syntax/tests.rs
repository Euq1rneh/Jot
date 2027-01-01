use super::*;

fn rust() -> Arc<Grammar> {
	let lang: Language = tree_sitter_rust::LANGUAGE.into();
	Arc::new(Grammar::new("rust", lang, tree_sitter_rust::HIGHLIGHTS_QUERY, None).unwrap())
}

// the grammar for a file, once the thread has loaded it (None: it does not load)
fn grammar(reg: &mut Registry, path: &str) -> Option<Arc<Grammar>> {
	let wake = Wake::default();
	loop {
		reg.collect();
		let g = reg.for_path(path, &wake);
		if g.is_some() || reg.loading.is_empty() {
			return g;
		}
		std::thread::sleep(Duration::from_millis(1));
	}
}

fn kw(g: u8) -> bool { g == group_of("keyword") }

// `want` made current: the parse (inline or on a thread) is waited for
fn settle(s: &mut Syntax, r: &Rope, want: Range<usize>) {
	let wake = Wake::default();
	for _ in 0..20_000 {
		s.update(r, want.clone(), &wake);
		if !s.busy() {
			return;
		}
		std::thread::sleep(Duration::from_millis(1));
	}
	panic!("the parse never finished");
}

fn colors_of(s: &Syntax, range: Range<usize>) -> Vec<u8> {
	range.map(|b| s.hl().group_at(b)).collect()
}

// what parsing the whole text from scratch gives
fn fresh(r: &Rope) -> Vec<u8> {
	let mut s = Syntax::new(rust());
	settle(&mut s, r, 0..r.len_bytes());
	colors_of(&s, 0..r.len_bytes())
}

#[test]
fn colors_follow_the_query() {
	let r = Rope::from_str("fn main() { let x = 1; } // hi\n");
	let mut s = Syntax::new(rust());
	settle(&mut s, &r, 0..r.len_bytes());
	let c = colors_of(&s, 0..r.len_bytes());
	assert!(kw(c[0]) && kw(c[1]) && c[2] == 0);                           // "fn"
	assert_eq!(c[3], group_of("function"));                              // "main"
	assert_eq!(c[r.len_bytes() - 3], group_of("comment"));               // inside "// hi"
	assert_eq!(colors_of(&s, 3..7), vec![group_of("function"); 4]);
}

fn random_edits(r: &mut Rope, s: &mut Syntax, seed: u64, steps: usize, mut after: impl FnMut(&mut Syntax, &Rope, usize)) {
	let mut seed = seed;
	let mut next = |n: usize| { seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); ((seed >> 33) as usize) % n };
	for step in 0..steps {
		let len = r.len_chars();
		let a = next(len + 1);
		let b = (a + next(6)).min(len);
		let t = ["x", "\n", "\"", "é", "", "/*", "*/", " fn ", "{", "}"][next(10)];
		let p = pre(r, a, b);
		r.remove(a..b);
		r.insert(a, t);
		s.edited(r, p, t.len());
		after(s, r, step);
	}
}

// Edits followed one by one must give what parsing the new text from scratch gives.
#[test]
fn incremental_equals_fresh() {
	let mut r = Rope::from_str("fn a() {\n    let s = \"é\"; // x\n}\nstruct T { f: u8 }\n");
	let mut s = Syntax::new(rust());
	settle(&mut s, &r, 0..r.len_bytes());
	random_edits(&mut r, &mut s, 5, 150, |s, r, step| {
		settle(s, r, 0..r.len_bytes());
		assert_eq!(colors_of(s, 0..r.len_bytes()), fresh(r), "step {step}");
	});
}

// However small the text is, the UI thread only starts the work: the colors come with a later frame, and until then
// the ones there are stay where they belong. Scrolling to the end of the colored part asks for more before it is reached.
#[test]
fn a_frame_never_waits_for_colors() {
	let wake = Wake::default();
	let mut r = Rope::from_str("fn a() {}\n");
	let mut s = Syntax::new(rust());
	s.update(&r, 0..r.len_bytes(), &wake);
	assert!(s.busy() && s.hl().groups.is_empty());
	settle(&mut s, &r, 0..r.len_bytes());
	let p = pre(&r, 0, 0);
	r.insert(0, "  ");
	s.edited(&r, p, 2);
	s.update(&r, 0..r.len_bytes(), &wake);
	assert!(s.busy() && kw(s.hl().group_at(2)) && kw(s.hl().group_at(3)));

	let r = Rope::from_str(&"fn a() {}\n".repeat(60_000));
	let mut s = Syntax::new(rust());
	settle(&mut s, &r, 0..1000);
	let end = s.hl().groups.len() / 10 * 10;                               // lines of 10 bytes
	let near = end - 1000..end - 500;                                      // still colored, but not for long
	s.update(&r, near.clone(), &wake);
	assert!(s.busy() && kw(s.hl().group_at(end - 1000)));
	settle(&mut s, &r, near);
	assert!(s.hl().base + s.hl().groups.len() > end && kw(s.hl().group_at(end + 100)));
	settle(&mut s, &r, 500_000..500_100);                                  // and a jump
	assert!(kw(s.hl().group_at(500_000)));
}

// Many edits made while a parse is running (not waited for) are replayed onto its result.
#[test]
fn edits_made_during_a_parse_are_replayed() {
	let wake = Wake::default();
	let mut r = Rope::from_str(&"fn a() { let s = \"x\"; } // c\nstruct T { f: u8 }\n".repeat(4000));
	let mut s = Syntax::new(rust());
	s.update(&r, 0..2000, &wake);                 // the first parse starts on a thread
	assert!(s.busy());
	let mut calls = 0;
	random_edits(&mut r, &mut s, 9, 80, |s, r, _| {
		if calls % 7 == 0 { s.update(r, 0..2000, &wake); }       // now and then a frame is drawn: collects, starts the next parse
		calls += 1;
	});
	settle(&mut s, &r, 0..2000);
	assert_eq!(colors_of(&s, 0..2000), fresh(&r)[0..2000]);
}

// an invalidation while a parse runs: its result is for text that is gone
#[test]
fn a_parse_that_started_before_an_invalidation_is_thrown_away() {
	let wake = Wake::default();
	let mut r = Rope::from_str(&"fn a() { let s = 1; }\n".repeat(4000));
	let mut s = Syntax::new(rust());
	s.update(&r, 0..500, &wake);
	r = Rope::from_str("struct T { f: u8 }\n");                     // undo made the text something else
	s.invalidate();
	settle(&mut s, &r, 0..r.len_bytes());
	assert_eq!(colors_of(&s, 0..r.len_bytes()), fresh(&r));
}

#[test]
fn colors_follow_edits_before_the_parse_is_done() {
	let mut hl = Hl { base: 10, groups: vec![1, 2, 3, 4, 5] };           // bytes 10..15
	let edit = |start, old_end, new_end| InputEdit { start_byte: start, old_end_byte: old_end, new_end_byte: new_end,
		start_position: Point::new(0, 0), old_end_position: Point::new(0, 0), new_end_position: Point::new(0, 0) };
	splice_hl(&mut hl, &edit(2, 4, 3));                                   // before the window: it moves back by one
	assert_eq!((hl.base, hl.groups.clone()), (9, vec![1, 2, 3, 4, 5]));
	splice_hl(&mut hl, &edit(20, 21, 25));                                // after it: nothing
	assert_eq!((hl.base, hl.groups.len()), (9, 5));
	splice_hl(&mut hl, &edit(11, 11, 13));                                // typed inside: takes the color before it
	assert_eq!(hl.groups, vec![1, 2, 2, 2, 3, 4, 5]);
	splice_hl(&mut hl, &edit(10, 12, 10));                                // deleted inside
	assert_eq!(hl.groups, vec![1, 2, 3, 4, 5]);
	let n = hl.groups.len();
	splice_hl(&mut hl, &edit(5, 12, 5));                                  // cuts across the edge: thrown away
	assert!(hl.groups.is_empty() && n > 0);
}

#[test]
fn runs_and_tabs() {
	let hl = Hl { base: 10, groups: vec![0, 0, 1, 1, 0] };
	let pal = default_palette();
	let font = gpui::font("Hack");
	assert!(job("abc", 100, &hl, &font, crate::rgb(255, 255, 255), &pal).is_none());          // outside the colored bytes
	let j = job("\tkw x", 10, &hl, &font, crate::rgb(255, 255, 255), &pal).unwrap();
	assert_eq!(j.0, "\tkw x");
	assert_eq!(j.1.len(), 3);                                                    // blank+tab, "kw", " x"
	assert_eq!(j.1[1].color, pal[0].into());
}

#[test]
fn manifest_and_lookup() {
	let dir = std::env::temp_dir().join("jot_syntax_manifest");
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(dir.join("c-sharp")).unwrap();
	std::fs::write(dir.join("c-sharp").join(MANIFEST), "# a pack\next cs .csx   # two\next Makefile\n").unwrap();
	std::fs::write(dir.join("c-sharp").join(format!("x.{LIB_EXT}")), "").unwrap();
	std::fs::write(dir.join("c-sharp").join(QUERY), "").unwrap();
	std::fs::create_dir_all(dir.join("empty")).unwrap();                              // no manifest: not a pack
	let mut reg = Registry::default();
	reg.refresh_now(&dir);
	assert_eq!(reg.describe(), "c-sharp(cs csx makefile)");
	assert_eq!(reg.name_for("/a/b/Program.CS").as_deref(), Some("c-sharp"));
	assert_eq!(reg.name_for("/a/Makefile").as_deref(), Some("c-sharp"));
	assert_eq!(reg.name_for("/a/readme.txt"), None);
	assert_eq!(reg.packs["c-sharp"].symbol, "tree_sitter_c_sharp");
	assert!(grammar(&mut reg, "/a/x.cs").is_none());                                        // an empty file is no library: reported once
	assert_eq!(reg.errors.len(), 1);
	assert!(grammar(&mut reg, "/a/y.cs").is_none() && reg.errors.len() == 1);
	std::fs::remove_dir_all(dir.join("c-sharp")).unwrap();                             // taking a pack away
	reg.refresh_now(&dir);
	assert_eq!(reg.describe(), "no language packs");
}

// Manual: build tree-sitter-rust into a pack folder (see the end of the README) and
//   JOT_RUST_PACK=/path/to/pack-folder cargo test dropped_pack
// The folder holds manifest.jot, a shared library and highlights.scm.
#[test]
fn dropped_pack_is_found_loaded_colored_and_removed() {
	let Ok(src) = std::env::var("JOT_RUST_PACK") else { return };
	let cfg = std::env::temp_dir().join("jot_syntax_e2e");
	let _ = std::fs::remove_dir_all(&cfg);
	std::fs::create_dir_all(&cfg).unwrap();
	let mut reg = Registry::default();
	reg.refresh_now(&cfg);
	assert!(grammar(&mut reg, "/x/main.rs").is_none());                                      // nothing dropped in yet
	let dest = cfg.join("rust");
	std::fs::create_dir_all(&dest).unwrap();
	for f in std::fs::read_dir(&src).unwrap().flatten() {
		std::fs::copy(f.path(), dest.join(f.file_name())).unwrap();
	}
	reg.checked = None;                                                                 // what the 2 second rescan does
	reg.refresh(&cfg, &Wake::default());
	assert!(reg.packs.is_empty() && reg.scanning.is_some());                            // it does not make the frame wait
	while reg.scanning.is_some() { reg.refresh(&cfg, &Wake::default()); }
	let g = grammar(&mut reg, "/x/main.rs").expect("the pack loads");
	assert!(reg.errors.is_empty(), "{:?}", reg.errors);
	let r = Rope::from_str("fn main() { let s = \"a\"; }\n");
	let mut s = Syntax::new(g);
	settle(&mut s, &r, 0..r.len_bytes());
	let c = colors_of(&s, 0..r.len_bytes());
	assert_eq!((c[0], c[3], c[20]), (group_of("keyword"), group_of("function"), group_of("string")));
	// a worker is still parsing when everything is dropped: the library must outlive it
	let big = Rope::from_str(&"fn a() { let s = 1; }\n".repeat(50_000));
	let mut s2 = Syntax::new(grammar(&mut reg, "/x/main.rs").unwrap());
	s2.update(&big, 0..100, &Wake::default());
	assert!(s2.busy());
	drop(s2);
	std::fs::remove_dir_all(&dest).ok();                                                // taken away again
	reg.refresh_now(&cfg);
	assert!(grammar(&mut reg, "/x/main.rs").is_none());
	// a broken pack is reported once and does not stop the others
	std::fs::create_dir_all(cfg.join("broken")).unwrap();
	std::fs::write(cfg.join("broken").join(MANIFEST), "ext brk\n").unwrap();
	std::fs::write(cfg.join("broken").join(format!("b.{LIB_EXT}")), "not a library").unwrap();
	std::fs::write(cfg.join("broken").join(QUERY), "").unwrap();
	reg.refresh_now(&cfg);
	assert!(grammar(&mut reg, "/x/a.brk").is_none() && reg.errors.len() == 1);
	assert!(reg.errors[0].contains("cannot load"), "{}", reg.errors[0]);
}

// Manual: cargo test --release syntax_speed -- --ignored --nocapture
// What typing costs on the UI thread (edited + update) and how long until the colors are right again.
#[test]
#[ignore]
fn syntax_speed() {
	let src = "fn f(a: u32) -> String { let s = \"text\"; // comment\n    if a > 1 { return s.to_string(); } s }\n".repeat(std::env::var("N").ok().and_then(|n| n.parse().ok()).unwrap_or(120_000));
	let mut r = Rope::from_str(&src);
	println!("{} MB, {} lines", r.len_bytes() >> 20, r.len_lines());
	let wake = Wake::default();
	let mut s = Syntax::new(rust());
	let mid = r.line_to_byte(r.len_lines() / 2);
	let want = mid..mid + 4000;
	let t = Instant::now();
	s.update(&r, want.clone(), &wake);
	println!("first frame (starts the parse): {:?}", t.elapsed());
	settle(&mut s, &r, want.clone());
	println!("first colors ready after: {:?}", t.elapsed());
	let mut worst = Duration::ZERO;
	let t = Instant::now();
	for i in 0..50 {
		let at = r.byte_to_char(mid + 100 + i);
		let f = Instant::now();
		let p = pre(&r, at, at);
		r.insert(at, "x");
		s.edited(&r, p, 1);
		s.update(&r, want.clone(), &wake);
		if f.elapsed() > worst { worst = f.elapsed(); println!("key {i}: {worst:?} (busy {})", s.busy()); }
		std::thread::sleep(Duration::from_millis(30));       // typing speed
	}
	println!("50 keystrokes: worst frame on the UI thread {worst:?}");
	settle(&mut s, &r, want.clone());
	println!("colors right again {:?} after the last key", t.elapsed() - Duration::from_millis(30 * 50));
	let t = Instant::now();
	s.invalidate();
	settle(&mut s, &r, want);
	println!("after undo (parse again, background): {:?}", t.elapsed());
}

// Manual: JOT_PACKS=/path/to/packs cargo test packs_color_their_language -- --nocapture
#[test]
fn packs_color_their_language() {
	let Ok(dir) = std::env::var("JOT_PACKS") else { return };
	let samples: &[(&str, &str, &str)] = &[
		("agda", "agda", "module Test where\n\ndata Nat : Set where\n  zero : Nat\n  suc : Nat -> Nat\n"),
		("bash", "sh", "#!/bin/bash\n# hi\nif [ -f x ]; then echo \"hi $USER\"; fi\n"),
		("c", "c", "#include <stdio.h>\nint main(void) { return 0; } // x\n"),
		("c-sharp", "cs", "using System;\nclass A { static void Main() { var s = \"x\"; } }\n"),
		("cpp", "cpp", "#include <vector>\nclass A { public: int f() const { return 1; } };\n"),
		("css", "css", "a { color: #fff; margin: 0 }\n"),
		("embedded-template", "erb", "<% if x %>hi<% end %>\n"),
		("go", "go", "package main\nfunc main() { x := 1 }\n"),
		("haskell", "hs", "module Main where\nmain :: IO ()\nmain = putStrLn \"hi\"\n"),
		("html", "html", "<html><body class=\"a\">hi</body></html>\n"),
		("java", "java", "class A { public static void main(String[] a) { int x = 1; } }\n"),
		("javascript", "js", "const f = (a) => { return `x${a}`; }; // c\nconst e = <div className=\"a\"/>;\n"),
		("json", "json", "{\"a\": [1, true, null]}\n"),
		("julia", "jl", "function f(x)\n  return x + 1\nend\n"),
		("ocaml", "ml", "let f x = x + 1 (* c *)\nlet () = print_string \"hi\"\n"),
		("php", "php", "<?php function f($a) { return $a; } ?>\n"),
		("python", "py", "def f(x):\n    return x  # c\n"),
		("ql", "ql", "from int i where i = 1 select i\n"),
		("ruby", "rb", "def f(x)\n  puts \"hi\"\nend\n"),
		("rust", "rs", "fn main() { let x = 1; }\n"),
		("scala", "scala", "object A { def f(x: Int) = x + 1 }\n"),
		("typescript", "ts", "interface A { x: number }\nconst a: A = { x: 1 };\n"),
		("tsx", "tsx", "const a = <div className=\"x\">{1}</div>;\n"),
	];
	let mut reg = Registry::default();
	reg.refresh_now(Path::new(&dir));
	let mut bad = Vec::new();
	for (name, ext, code) in samples {
		let Some(g) = grammar(&mut reg, &format!("/x/a.{ext}")) else { bad.push(format!("{name}: {:?}", reg.errors)); continue };
		let r = Rope::from_str(code);
		let mut s = Syntax::new(g);
		settle(&mut s, &r, 0..r.len_bytes());
		let c = colors_of(&s, 0..r.len_bytes());
		let mut seen: Vec<&str> = (1..=GROUPS.len() as u8).filter(|g| c.contains(g)).map(|g| GROUPS[g as usize - 1]).collect();
		seen.dedup();
		println!("{name:18} {:3} of {:3} bytes colored: {}", c.iter().filter(|g| **g != 0).count(), c.len(), seen.join(" "));
		if c.iter().all(|g| *g == 0) { bad.push(format!("{name}: nothing colored")); }
	}
	assert!(bad.is_empty() && reg.errors.is_empty(), "{bad:?} {:?}", reg.errors);
}

#[test]
fn an_indents_file_that_does_not_fit_leaves_the_colors() {
	let lang: Language = tree_sitter_rust::LANGUAGE.into();
	let new = || Grammar::new("rust", lang.clone(), tree_sitter_rust::HIGHLIGHTS_QUERY, None).unwrap();
	let g = new().with_indents("rust", "(no_such_node) @indent.begin");
	assert!(g.indents.is_none() && g.warning.unwrap().starts_with("rust: indents.scm: "));
	// a condition that Jot does not know turns its pattern off, and the others work
	let g = new().with_indents("rust", r#"((block) @indent.begin (#odd? @indent.begin)) ((arguments) @indent.begin (#not-kind-eq? @indent.begin "block"))"#);
	let r = Rope::from_str("fn a() {\nb(\n1);\n}\n");
	let mut p = Parser::new();
	p.set_language(&lang).unwrap();
	let t = parse(&mut p, &r, None, None).unwrap();
	let at = |row| g.indents.as_ref().unwrap().column(&t, &r, row, Indent::default());
	assert_eq!((at(1), at(2)), (Some(0), Some(4)));
}
