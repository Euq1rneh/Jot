use super::*;
use std::io::Cursor;

// a server that is a pair of channels: what Jot sent comes out of the first, what it says goes into the second
fn fake(l: &mut Lsp, slot: usize) -> (Receiver<Out>, Fake) {
	let (mut s, out, input) = Server::fake();
	s.ready = true;
	s.root = "file:///tmp".to_owned();
	l.slots[slot] = Slot::Running(s);
	(out, input)
}

// the next message of a real process, as it came
fn heard(s: &Server) -> Value {
	match s.rx.recv_timeout(Duration::from_secs(5)) {
		Ok(Said::Msg(v)) => v,
		_ => panic!("no message"),
	}
}

fn sent_all(rx: &Receiver<Out>) -> Vec<Value> {
	rx.try_iter().filter_map(|o| Some(serde_json::from_str(&o.body()?).unwrap())).collect()
}

// what reached the server, without the settings it is given about loose rust files (sent_all has them)
fn sent(rx: &Receiver<Out>) -> Vec<Value> {
	let mut v = sent_all(rx);
	v.retain(|m| m["method"] != "workspace/didChangeConfiguration");
	v
}

fn lsp(text: &str) -> Lsp {
	let mut l = Lsp::default();
	l.cfgs = parse_servers(text);
	l.slots = l.cfgs.iter().map(|_| Slot::Off).collect();
	l
}

#[cfg(not(windows))]
const P: &str = "/w/a.rs";
#[cfg(windows)]
const P: &str = "C:/w/a.rs";

#[test]
fn frames_are_read_whatever_comes_between_them() {
	let a = r#"{"id":1,"x":"é日"}"#;
	let b = r#"{"id":2}"#;
	let wire = format!("banner\n\ncontent-length: {}\r\nContent-Type: x\r\n\r\n{a}{}{b}", a.len(), frame(b));
	let mut got = Vec::new();
	read_frames(Cursor::new(wire.into_bytes()), |v| { got.push(v); true });
	assert_eq!(got.len(), 2);
	assert_eq!(got[0]["x"], "é日");                 // the length counts bytes, not chars
	assert_eq!(got[1]["id"], 2);
	let mut n = 0;
	read_frames(Cursor::new(format!("{}{}", frame(a), frame(b)).into_bytes()), |_| { n += 1; false });
	assert_eq!(n, 1);                               // the callback ends the loop
	read_frames(Cursor::new(b"Content-Length: 99\r\n\r\n{".to_vec()), |_| panic!("a cut message is not a message"));
	assert_eq!(frame("é"), "Content-Length: 2\r\n\r\né");
}

#[test]
fn servers_json_is_parsed_and_matched_to_files() {
	let l = lsp("# c\nlsp rs rust-analyzer\nlsp .ts:typescript,TSX typescript-language-server --stdio  # x\nlsp bad\nnolsp rs x\nlsp Makefile make-ls\n");
	assert_eq!(l.cfgs.len(), 3);
	assert_eq!(l.cfgs[1].name(), "typescript-language-server");
	assert_eq!(l.cfg_for("/a/b/Main.RS"), Some((0, "rust".to_owned())));
	assert_eq!(l.cfg_for("/a/x.tsx"), Some((1, "typescriptreact".to_owned())));
	assert_eq!(l.cfg_for("/a/x.ts"), Some((1, "typescript".to_owned())));
	assert_eq!(l.cfg_for("/a/Makefile"), Some((2, "makefile".to_owned())));
	assert_eq!(l.cfg_for("/a/x.txt"), None);
	assert_eq!(l.cfg_for("/a/xrs"), None);
}

#[test]
fn open_edit_and_close_reach_the_server_in_order() {
	let mut l = lsp("lsp rs fakels\n");
	let (out, _in) = fake(&mut l, 0);
	let mut a = Buffer::from_text("fn a() {}\n😀 x\n");
	let mut b = Buffer::from_text("other");
	l.sync(true, &mut [(P.to_owned(), &mut a), ("/w/notes.txt".to_owned(), &mut b)]);
	let all = sent_all(&out);
	assert_eq!(all.len(), 2);                       // notes.txt has no server; a rust file with no Cargo.toml is named to the server first
	assert_eq!(all[0]["method"], "workspace/didChangeConfiguration");
	assert_eq!(all[0]["params"]["settings"]["rust-analyzer"]["detachedFiles"][0], P);
	let m = &all[1..];
	assert_eq!(m.len(), 1);
	assert_eq!(m[0]["method"], "textDocument/didOpen");
	assert_eq!(m[0]["params"]["textDocument"]["languageId"], "rust");
	assert_eq!(m[0]["params"]["textDocument"]["version"], 1);
	assert_eq!(m[0]["params"]["textDocument"]["text"], "fn a() {}\n😀 x\n");
	assert!(a.tracking() && !b.tracking());
	assert_eq!(l.doc_version(P), Some(1));

	l.sync(true, &mut [(P.to_owned(), &mut a)]);
	assert!(sent(&out).is_empty());                  // notes.txt left, but it was never followed: no didClose for it
	let mut a = Buffer::from_text("fn a() {}\n😀 x\n");
	l.sync(true, &mut [(P.to_owned(), &mut a)]);
	let m = sent(&out);                              // a new Buffer under the same name: closed and opened again
	assert_eq!(m.iter().map(|m| m["method"].as_str().unwrap()).collect::<Vec<_>>(), ["textDocument/didClose", "textDocument/didOpen"]);
	assert_eq!(l.doc_version(P), Some(2));

	// typing after the emoji: UTF-16 column 3 on line 1, in the text as it was
	let at = a.idx_at(1, 1);
	a.edit(at, 0, "ab", at, at + 2, crate::buffer::EditKind::Typing);
	a.edit(0, 2, "", 0, 0, crate::buffer::EditKind::Other);
	l.sync(true, &mut [(P.to_owned(), &mut a)]);
	let m = sent(&out);
	assert_eq!(m.len(), 1);
	assert_eq!(m[0]["method"], "textDocument/didChange");
	assert_eq!(m[0]["params"]["textDocument"]["version"], 3);
	let ch = &m[0]["params"]["contentChanges"];
	assert_eq!(ch.as_array().unwrap().len(), 2);
	assert_eq!(ch[0], json!({"range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 2}}, "text": "ab"}));
	assert_eq!(ch[1], json!({"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}, "text": ""}));

	l.sync(true, &mut [(P.to_owned(), &mut a)]);
	assert!(sent(&out).is_empty());                  // nothing changed: nothing sent
	l.saved(P, &a);
	assert!(sent(&out).is_empty());                  // this server did not ask for didSave
	if let Slot::Running(s) = &mut l.slots[0] { s.save = true; }
	l.saved(P, &a);
	assert_eq!(sent(&out)[0]["method"], "textDocument/didSave");

	l.sync(true, &mut []);                           // the buffer is gone
	assert_eq!(sent(&out)[0]["method"], "textDocument/didClose");
	assert_eq!(l.doc_version(P), None);
}

#[test]
fn a_server_that_wants_the_whole_text_gets_it_and_a_large_file_is_left_alone() {
	let mut l = lsp("lsp rs fakels\n");
	let (out, _in) = fake(&mut l, 0);
	if let Slot::Running(s) = &mut l.slots[0] { s.sync = 1; }
	let mut a = Buffer::from_text("abc");
	l.sync(true, &mut [(P.to_owned(), &mut a)]);
	a.edit(1, 0, "X", 1, 2, crate::buffer::EditKind::Typing);
	l.sync(true, &mut [(P.to_owned(), &mut a)]);
	let m = sent(&out);
	assert_eq!(m[1]["params"]["contentChanges"], json!([{"text": "aXbc"}]));
	// a large file: nothing, however it is named
	let dir = std::env::temp_dir().join("jot_lsp_test");
	std::fs::create_dir_all(&dir).unwrap();
	std::fs::write(dir.join("big.rs"), "fn x() {}\n").unwrap();
	let mut big = Buffer::open_mapped(&dir.join("big.rs")).unwrap();
	let p = format!("{}/big.rs", dir.to_string_lossy().replace('\\', "/"));
	l.sync(true, &mut [(P.to_owned(), &mut a), (p, &mut big)]);
	assert!(sent(&out).is_empty() && !big.tracking());
	// switched off: everything stops, and the buffers stop recording
	l.sync(false, &mut [(P.to_owned(), &mut a)]);
	assert!(!a.tracking() && l.doc_version(P).is_none());
	assert!(matches!(l.slots[0], Slot::Off));
}

fn range(l0: u64, c0: u64, l1: u64, c1: u64) -> Value {
	json!({"start": {"line": l0, "character": c0}, "end": {"line": l1, "character": c1}})
}

#[test]
fn what_a_server_says_becomes_events() {
	let mut l = lsp("lsp rs fakels\n");
	let (out, input) = fake(&mut l, 0);
	let mut a = Buffer::from_text("let x = 1;\n");
	l.sync(true, &mut [(P.to_owned(), &mut a)]);
	let uri = uri_of(P);
	// diagnostics: for the current version, and one for a text that is gone
	input.send(json!({"method": "textDocument/publishDiagnostics", "params": {"uri": uri, "version": 1, "diagnostics": [
		{"range": range(0, 4, 0, 5), "severity": 2, "message": "unused"}, {"range": range(0, 0, 1, 0), "message": "bad"}]}})).unwrap();
	input.send(json!({"method": "textDocument/publishDiagnostics", "params": {"uri": uri, "version": 7, "diagnostics": []}})).unwrap();
	// the server asks Jot things: Jot must answer
	input.send(json!({"id": 40, "method": "workspace/configuration", "params": {"items": [{}, {}]}})).unwrap();
	input.send(json!({"id": "x", "method": "client/registerCapability", "params": {}})).unwrap();
	input.send(json!({"method": "window/showMessage", "params": {"type": 1, "message": "it\nbroke"}})).unwrap();
	input.send(json!({"method": "window/showMessage", "params": {"type": 3, "message": "chatter"}})).unwrap();
	let ev = l.poll();
	assert_eq!(ev.len(), 2);
	let Event::Diagnostics { path, list } = &ev[0] else { panic!("diagnostics first") };
	assert_eq!(path, &P.replace('\\', "/"));
	assert_eq!((list.len(), list[0].severity, list[0].col0, list[1].severity, list[1].end_line), (2, 1, 0, 2, 0));
	assert!(matches!(&ev[1], Event::Message(m) if m == "fake: it broke"));
	let m = sent(&out);
	let answers: Vec<&Value> = m.iter().filter(|m| m.get("result").is_some()).collect();
	assert_eq!(answers[0], &json!({"jsonrpc": "2.0", "id": 40, "result": [null, null]}));
	assert_eq!(answers[1]["id"], "x");
}

#[test]
fn requests_are_answered_with_events() {
	let mut l = lsp("lsp rs fakels\n");
	let (out, input) = fake(&mut l, 0);
	let mut a = Buffer::from_text("let x = 1;\n");
	l.sync(true, &mut [(P.to_owned(), &mut a)]);
	sent(&out);
	assert!(l.request(Req::Definition, "/w/none.rs", (0, 0)).is_err());
	l.request(Req::Definition, P, (0, 4)).unwrap();
	l.request(Req::Hover { full: false }, P, (0, 4)).unwrap();
	l.request(Req::Format { size: 2, spaces: false }, P, (0, 0)).unwrap();
	let m = sent(&out);
	assert_eq!(m.iter().map(|m| m["method"].as_str().unwrap()).collect::<Vec<_>>(), ["textDocument/definition", "textDocument/hover", "textDocument/formatting"]);
	assert_eq!(m[0]["params"]["position"], json!({"line": 0, "character": 4}));
	assert_eq!(m[2]["params"]["options"], json!({"tabSize": 2, "insertSpaces": false}));
	let (d, h, f) = (m[0]["id"].clone(), m[1]["id"].clone(), m[2]["id"].clone());
	input.send(json!({"id": d, "result": [{"targetUri": "file:///w/b.rs", "targetRange": range(3, 0, 9, 0), "targetSelectionRange": range(4, 7, 4, 9)}]})).unwrap();
	input.send(json!({"id": h, "result": {"contents": [{"language": "rust", "value": "fn x()"}, "docs"]}})).unwrap();
	input.send(json!({"id": f, "result": [{"range": range(0, 0, 0, 3), "newText": "LET"}]})).unwrap();
	let ev = l.poll();
	let Event::Definition(locs) = &ev[0] else { panic!("definition") };
	assert_eq!((locs[0].line, locs[0].col), (4, 7));
	assert!(locs[0].path.ends_with("/w/b.rs"));
	assert!(matches!(&ev[1], Event::Hover { text, full: false } if text == "fn x()\n\ndocs"));
	let Event::Format { version, edits, .. } = &ev[2] else { panic!("format") };
	assert_eq!((*version, edits.len(), edits[0].text.as_str()), (1, 1, "LET"));
	// an error, an empty answer, and a server that is gone
	l.request(Req::Hover { full: true }, P, (0, 0)).unwrap();
	l.request(Req::Definition, P, (0, 0)).unwrap();
	let m = sent(&out);
	input.send(json!({"id": m[0]["id"], "error": {"code": -32601, "message": "no such\nmethod"}})).unwrap();
	input.send(json!({"id": m[1]["id"], "result": null})).unwrap();
	let ev = l.poll();
	assert!(matches!(&ev[0], Event::Message(m) if m == "E: fake: no such method"));
	assert!(matches!(&ev[1], Event::Message(m) if m == "no definition found"));
	drop(input);
	let ev = l.poll();
	assert!(matches!(&ev[0], Event::Died(m) if m == "fake stopped, :lsp restart starts it again"));
	assert!(l.status(P).contains("stopped"));
	assert!(l.request(Req::Hover { full: false }, P, (0, 0)).is_err());
	l.sync(true, &mut [(P.to_owned(), &mut a)]);
	assert!(!a.tracking(), "nobody reads the edits of a dead server's files");
}

#[test]
fn initialize_decides_how_edits_are_sent() {
	let mut l = lsp("lsp rs fakels\n");
	let (mut s, out, input) = Server::fake();
	s.init(Path::new("/w"));
	l.slots[0] = Slot::Running(s);
	let mut a = Buffer::from_text("abc");
	l.sync(true, &mut [(P.to_owned(), &mut a)]);
	let m = sent(&out);
	assert_eq!(m.len(), 1);                          // only initialize: the file waits until it is answered
	assert_eq!(m[0]["method"], "initialize");
	assert_eq!(m[0]["params"]["capabilities"]["general"]["positionEncodings"], json!(["utf-16"]));
	assert!(!a.tracking() && l.status(P).contains("starting"));
	assert!(l.request(Req::Hover { full: false }, P, (0, 0)).is_err());
	input.send(json!({"id": m[0]["id"], "result": {"capabilities": {"textDocumentSync": {"change": 2, "save": {"includeText": true}}}}})).unwrap();
	l.poll();
	let m = sent(&out);
	assert_eq!(m[0]["method"], "initialized");
	l.sync(true, &mut [(P.to_owned(), &mut a)]);
	assert_eq!(sent(&out)[0]["method"], "textDocument/didOpen");
	l.saved(P, &a);
	assert_eq!(sent(&out)[0]["params"]["text"], "abc");
	assert!(l.status(P).contains("ready, this file is followed"));
	// a number instead of an object, and nothing at all
	let mut s = Server::new(None, mpsc::channel().0, mpsc::channel().1, "x".to_owned());
	for (caps, want) in [(json!({"textDocumentSync": 1}), 1), (json!({"textDocumentSync": 0}), 0), (json!({}), 1)] {
		let id = s.next_id;
		locked(&s.pending).insert(id, Pending::Init);
		handle(&mut s, 0, json!({"id": id, "result": {"capabilities": caps}}), &mut Vec::new());
		assert_eq!(s.sync, want);
	}
}

#[test]
fn a_real_process_speaks_the_protocol() {
	// `cat` echoes what it is sent, which is a request: Jot must see it as a request of the server and answer it
	if cfg!(windows) { return; }
	let mut s = Server::spawn("cat", Path::new("/"), &[], None).unwrap();
	s.notify("x", json!({}));
	s.send(json!({"jsonrpc": "2.0", "id": 5, "method": "workspace/configuration", "params": {"items": [{}]}}));
	let got = heard(&s);
	assert_eq!(got["method"], "x");
	let got = heard(&s);
	assert_eq!(got["id"], 5);
	let t = Instant::now();
	s.stop();
	assert!(t.elapsed() < Duration::from_secs(2));   // cat leaves when its input ends
	// a command that does not exist ends at once: the UI hears of it
	let mut dead = Server::spawn("jot-no-such-server-xyz", Path::new("/"), &[], None).unwrap();
	assert!(matches!(dead.rx.recv_timeout(Duration::from_secs(5)), Ok(Said::Ended(_))));
	let t = Instant::now();      // the shell may be a moment slower than the closed pipe when the machine is busy
	while !dead.exit_note().contains("127") && t.elapsed() < Duration::from_secs(5) { std::thread::sleep(Duration::from_millis(20)); }
	assert!(dead.exit_note().contains("127"), "{}", dead.exit_note());
}

#[test]
fn the_log_keeps_what_went_back_and_forth() {
	if cfg!(windows) { return; }
	let mut s = Server::spawn("cat", Path::new("/"), &[], None).unwrap();
	s.notify("textDocument/didOpen", json!({"textDocument": {"uri": "file:///p/a.gd", "text": "x".repeat(3000)}}));
	let list: Vec<Value> = (0..9).map(|i| json!({"label": format!("l{i}")})).collect();
	s.send(json!({"id": 3, "result": list}));
	for _ in 0..2 { heard(&s); }
	let log = s.log.lines.lock().unwrap().join("\n");
	assert!(log.contains("-> textDocument/didOpen file:///p/a.gd (") && !log.contains("xxxx"), "{log}");   // named, not dumped
	assert!(log.contains("<- {\"id\": 3, \"result\": a list of 9 items, the first: {\"label\":\"l0\"}}"), "{log}");
	s.stop();
	assert_eq!(Lsp::default().log("/x.rs"), None);
}

#[test]
fn lsplog_writes_the_messages_to_a_file_only_when_asked() {
	if cfg!(windows) { return; }
	let path = std::env::temp_dir().join("jot_lsplog_test.log");
	let _ = std::fs::remove_file(&path);
	let mut s = Server::spawn("cat", Path::new("/"), &[], None).unwrap();
	s.notify("before", json!({}));
	heard(&s);
	assert!(!path.exists(), "nothing is written unless it was asked for");
	let mut l = Lsp::default();
	l.set_log_file(Some(path.clone()));                          // starts the file empty
	assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
	s.log.set_file(Some((path.clone(), "cat".to_owned())));
	s.notify("after", json!({}));
	heard(&s);
	s.stop();
	let text = std::fs::read_to_string(&path).unwrap();
	let rows: Vec<&str> = text.lines().collect();
	assert!(rows.iter().any(|r| r.contains(" cat -> ") && r.contains("\"method\":\"after\"")), "{text}");
	assert!(rows.iter().any(|r| r.contains(" cat <- ")), "{text}");
	assert!(!text.contains("before"));
	assert!(rows[0].as_bytes()[2] == b':' && rows[0].as_bytes()[8] == b'.', "a time of day first: {}", rows[0]);
	l.set_log_file(None);
	let _ = std::fs::remove_file(&path);
}

#[test]
#[cfg(unix)]
fn a_server_in_the_lsp_folder_is_found_by_its_name() {
	if cfg!(windows) { return; }
	use std::os::unix::fs::PermissionsExt;
	let cfg = std::env::temp_dir().join("jot_lsp_dir_test");
	let _ = std::fs::remove_dir_all(&cfg);
	let sub = cfg.join(LSP_DIR).join("fakepack");
	std::fs::create_dir_all(&sub).unwrap();
	let exe = sub.join("jot-test-server");
	std::fs::write(&exe, "#!/bin/sh\nexec cat\n").unwrap();
	std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
	let mut l = Lsp::default();
	assert_eq!(l.load(&cfg, vec![parse_server("lsp rs jot-test-server").unwrap()]), 1);
	let dirs = path_dirs(&l.dir);
	assert_eq!(dirs, vec![cfg.join(LSP_DIR), sub]);
	let mut s = Server::spawn(&l.cfgs[0].cmd, Path::new("/"), &dirs, None).unwrap();
	s.notify("x", json!({}));
	assert_eq!(heard(&s)["method"], "x");   // it ran: cat echoed what it was sent
	s.stop();
	assert!(path_dirs(Path::new("")).is_empty());
}

#[test]
fn starting_a_server_does_not_make_the_caller_wait() {
	if cfg!(windows) { return; }
	let dir = std::env::temp_dir().join("jot_start_test");
	std::fs::create_dir_all(&dir).unwrap();
	let p = format!("{}/a.rs", dir.to_string_lossy().replace('\\', "/"));
	let mut l = lsp("lsp rs sh -c 'sleep 0.3; exec cat'\n");         // takes a moment before it is a server
	let mut a = Buffer::from_text("abc");
	let t = Instant::now();
	l.sync(true, &mut [(p.clone(), &mut a)]);
	assert!(matches!(l.slots[0], Slot::Starting(_)) && l.status(&p).contains("starting"));
	assert!(!a.tracking());
	l.sync(true, &mut [(p.clone(), &mut a)]);           // frames go on meanwhile
	assert!(t.elapsed() < Duration::from_millis(250), "{:?}", t.elapsed());
	while matches!(l.slots[0], Slot::Starting(_)) && t.elapsed() < Duration::from_secs(10) {
		l.poll();
		std::thread::sleep(Duration::from_millis(10));
	}
	assert!(matches!(l.slots[0], Slot::Running(_)), "{}", l.status(&p));
	let mut l = lsp("lsp rs\n");
	assert!(l.cfgs.is_empty());
	l.cfgs = parse_servers("lsp rs exit 3\n");
	l.slots = vec![Slot::Off];
	l.sync(true, &mut [(p.clone(), &mut a)]);
	let t = Instant::now();
	let mut ev = Vec::new();
	while ev.is_empty() && t.elapsed() < Duration::from_secs(10) {
		ev = l.poll();
		std::thread::sleep(Duration::from_millis(10));
	}
	assert!(matches!(&ev[0], Event::Died(m) if m.starts_with("exit stopped")) || matches!(&ev[0], Event::Message(_)), "a server that ends at once is reported");
}

#[test]
fn a_big_completion_answer_is_not_cut_at_a_few_hundred() {
	let list: Vec<Value> = (0..3000).map(|i| json!({"label": format!("item{i:04}")})).collect();
	assert_eq!(completions(&json!({"isIncomplete": false, "items": list}), (0, 0)).len(), 3000);
}

#[test]
fn completion_answers_are_sorted_and_late_ones_are_told_apart() {
	let mut l = lsp("lsp rs fakels\n");
	let (out, input) = fake(&mut l, 0);
	let mut a = Buffer::from_text("fo");
	l.sync(true, &mut [(P.to_owned(), &mut a)]);
	sent(&out);
	l.request(Req::Completion { seq: 7 }, P, (0, 2)).unwrap();
	let m = sent(&out);
	assert_eq!(m[0]["method"], "textDocument/completion");
	assert_eq!(m[0]["params"]["position"], json!({"line": 0, "character": 2}));
	assert_eq!(m[0]["params"]["context"]["triggerKind"], 1);
	input.send(json!({"id": m[0]["id"], "result": {"isIncomplete": false, "items": [
		{"label": "zed()", "kind": 3, "sortText": "2"},
		{"label": "foo(…)", "kind": 3, "sortText": "1", "filterText": "foo", "textEdit": {"newText": "foo()", "range": {}}},
		{"label": "fob", "insertText": "fobbed", "kind": 6},
		{"nolabel": true}]}})).unwrap();
	let ev = l.poll();
	let Event::Completion { seq, items } = &ev[0] else { panic!("completion") };
	assert_eq!(*seq, 7);
	let got: Vec<(&str, &str, &str, char)> = items.iter().map(|i| (i.label.as_str(), i.insert.as_str(), i.filter.as_str(), i.kind)).collect();
	assert_eq!(got, [("foo(…)", "foo()", "foo", 'f'), ("zed()", "zed()", "zed()", 'f'), ("fob", "fobbed", "fob", 'v')]);   // by sortText, which defaults to the label
	// a bare array works too, and a server that says "content modified" is not an error to show
	l.request(Req::Completion { seq: 8 }, P, (0, 2)).unwrap();
	l.request(Req::Completion { seq: 9 }, P, (0, 2)).unwrap();
	let m = sent(&out);
	input.send(json!({"id": m[0]["id"], "error": {"code": -32801, "message": "content modified"}})).unwrap();
	input.send(json!({"id": m[1]["id"], "result": [{"label": "x"}]})).unwrap();
	let ev = l.poll();
	assert_eq!(ev.len(), 1);
	assert!(matches!(&ev[0], Event::Completion { seq: 9, items } if items.len() == 1));
}

#[test]
fn a_server_that_stops_says_why_and_windows_lines_are_fixed() {
	assert_eq!(windows_line("C:/tools/jdtls/bin/jdtls.bat --x /y"), "\"C:\\tools\\jdtls\\bin\\jdtls.bat --x /y\"");
	assert_eq!(windows_line("python C:/a/b"), "\"python C:/a/b\"");
	assert_eq!(windows_line("\"C:/Program Files/x.bat\" -a"), "\"\"C:/Program Files/x.bat\" -a\"");
	if cfg!(windows) { return; }
	let dir = std::env::temp_dir().join("jot_stop_test");
	std::fs::create_dir_all(&dir).unwrap();
	let p = format!("{}/a.rs", dir.to_string_lossy().replace('\\', "/"));
	let mut l = lsp("lsp rs sh -c 'echo first >&2; echo Error: no JDK found >&2; exit 3'\n");
	let mut a = Buffer::from_text("abc");
	l.sync(true, &mut [(p.clone(), &mut a)]);
	let t = Instant::now();
	let mut ev = Vec::new();
	while !ev.iter().any(|e| matches!(e, Event::Died(_))) && t.elapsed() < Duration::from_secs(10) {
		ev.extend(l.poll());
		std::thread::sleep(Duration::from_millis(10));
	}
	let Some(Event::Died(m)) = ev.iter().find(|e| matches!(e, Event::Died(_))) else { panic!("it should be reported") };
	assert!(m.contains("exit status: 3") && m.ends_with(": Error: no JDK found"), "{m}");
}

#[test]
fn a_relative_path_is_looked_for_in_the_lsp_folder() {
	let dir = std::env::temp_dir().join("jot_rel_test").join(LSP_DIR);
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(dir.join("c")).unwrap();
	std::fs::write(dir.join("c").join("srv"), "x").unwrap();
	let got = in_lsp_dir("c/srv --flag  x", &dir);
	assert_eq!(got, format!("\"{}\" --flag  x", dir.join("c").join("srv").to_string_lossy().replace('/', if cfg!(windows) { "\\" } else { "/" })));
	assert_eq!(in_lsp_dir("c/missing -a", &dir), "c/missing -a");          // not there: as it is
	assert_eq!(in_lsp_dir("srv -a", &dir), "srv -a");                      // no slash: the PATH does it
	assert_eq!(in_lsp_dir("\"c/srv\" -a", &dir), "\"c/srv\" -a");           // quoted: the user's own business
	assert_eq!(program_name("\"C:/Program Files/x/clangd.exe\" -a"), "clangd.exe");
	assert_eq!(program_name("c/clangd.exe --x"), "clangd.exe");
	assert_eq!(parse_servers("lsp c c/clangd.exe -a\n")[0].name(), "clangd.exe");
}

// a server that listens on the port it is given (argument 1) and sends back what it is sent
const ECHO_PY: &str = "import socket,sys\ns=socket.socket();s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)\ns.bind(('127.0.0.1',int(sys.argv[1])));s.listen(1)\nc,_=s.accept()\nwhile True:\n d=c.recv(4096)\n if not d: break\n c.sendall(d)\n";

fn python() -> bool {
	Command::new("python3").arg("-V").output().is_ok()
}

#[test]
fn a_server_that_listens_on_a_socket_is_started_and_connected() {
	if cfg!(windows) || !python() { return; }
	let dir = std::env::temp_dir().join("jot_socket_test");
	std::fs::create_dir_all(&dir).unwrap();
	let py = dir.join("echo.py");
	std::fs::write(&py, ECHO_PY).unwrap();
	let mut s = Server::spawn(&format!("python3 {} {{port}}", py.display()), Path::new("/"), &[], None).unwrap();
	s.notify("x", json!({}));
	assert_eq!(heard(&s)["method"], "x");   // it went there and back over the socket
	let t = Instant::now();
	s.stop();
	assert!(t.elapsed() < Duration::from_secs(2));      // the socket is closed, the server leaves
	assert!(s.child.is_none());
}

#[test]
fn a_socket_server_that_dies_before_it_listens_is_reported() {
	if cfg!(windows) { return; }
	let e = Server::spawn("sh -c 'echo no way >&2; exit 3' {port}", Path::new("/"), &[], None).err().unwrap().to_string();
	assert!(e.contains("stopped") && e.contains("no way"), "{e}");
}

#[test]
fn tcp_connects_to_a_server_that_is_already_running() {
	let l = TcpListener::bind("127.0.0.1:0").unwrap();
	let addr = l.local_addr().unwrap();
	let echo = std::thread::spawn(move || {
		let (mut c, _) = l.accept().unwrap();
		let mut b = [0u8; 4096];
		while let Ok(n @ 1..) = c.read(&mut b) {
			c.write_all(&b[..n]).unwrap();
		}
	});
	let mut s = Server::spawn(&format!("tcp://{addr}"), Path::new("/"), &[], None).unwrap();
	s.notify("y", json!({}));
	assert_eq!(heard(&s)["method"], "y");
	s.stop();
	echo.join().unwrap();                               // it saw the connection end
	// nobody there: an error, not a wait
	let e = Server::spawn(&format!("tcp://{addr}"), Path::new("/"), &[], None).err().unwrap().to_string();
	assert!(e.contains("nothing is listening"), "{e}");
}

#[test]
fn a_server_can_name_what_marks_its_projects_root() {
	let l = lsp("lsp gd markers=project.godot,.git tcp://127.0.0.1:6005\nlsp rs markers=a markers=b,c rust-analyzer\nlsp py pyright\n");
	assert_eq!(l.cfgs[0].markers, ["project.godot", ".git"]);
	assert_eq!(l.cfgs[0].cmd, "tcp://127.0.0.1:6005");
	assert_eq!((l.cfgs[1].markers.len(), l.cfgs[1].cmd.as_str()), (3, "rust-analyzer"));
	assert!(l.cfgs[2].markers.is_empty());
	// a Godot project inside a git repository: the project is the root, not the repository
	let top = std::env::temp_dir().join("jot_root_test");
	let _ = std::fs::remove_dir_all(&top);
	let game = top.join("games/mine");
	std::fs::create_dir_all(game.join("scripts")).unwrap();
	std::fs::create_dir_all(top.join(".git")).unwrap();
	std::fs::write(game.join("project.godot"), "").unwrap();
	let f = game.join("scripts/a.gd").to_string_lossy().into_owned();
	assert_eq!(root_of(&f, &l.cfgs[0].markers), game);
	assert_eq!(root_of(&f, &["x.nothing".to_owned()]), game);    // no marker of its own found: the usual ones decide
	assert_eq!(root_of(&f, &[]), game);                          // project.godot is one of them
	let g = top.join("loose/b.txt").to_string_lossy().into_owned();
	assert_eq!(root_of(&g, &["project.godot".to_owned()]), top); // the repository above
	assert_eq!(root_of("/nowhere/at/all/c.txt", &[]), Path::new("/nowhere/at/all"));
}

// The long answers are taken apart by the thread that reads them: `poll`, on the UI thread, only passes them on.
#[test]
fn long_answers_are_ready_before_the_ui_sees_them() {
	let asked = Asked::default();
	locked(&asked).extend([(1, Pending::Completion { seq: 5, at: (0, 0) }), (2, Pending::Init), (3, Pending::Format { path: P.to_owned(), version: 1 })]);
	let Said::Event(Event::Completion { seq: 5, items }) = digest(json!({"id": 1, "result": [{"label": "Foo", "kind": 3}]}), &asked) else { panic!("completion") };
	assert_eq!((items[0].lower.as_str(), items[0].kind), ("foo", 'f'));
	let many: Vec<Value> = (0..MAX_DIAGNOSTICS as u64 + 10).rev().map(|l| json!({"range": {"start": {"line": l, "character": 0}, "end": {"line": l, "character": 1}}, "message": "m"})).collect();
	let Said::Diagnostics { version: Some(3), list, .. } = digest(json!({"method": "textDocument/publishDiagnostics", "params": {"uri": uri_of(P), "version": 3, "diagnostics": many}}), &asked) else { panic!("diagnostics") };
	assert_eq!((list.len(), list[0].line, list[1].line), (MAX_DIAGNOSTICS, 0, 1));     // the first ones of the file
	// what changes the server's state, or names it in a message, is left to `poll`
	assert!(matches!(digest(json!({"id": 2, "result": {}}), &asked), Said::Msg(_)));
	assert!(matches!(digest(json!({"id": 3, "error": {"code": 1}}), &asked), Said::Msg(_)));
	assert!(matches!(digest(json!({"id": 3, "method": "workspace/configuration"}), &asked), Said::Msg(_)));
	assert_eq!(locked(&asked).len(), 2);
}

#[test]
fn a_completion_says_what_it_replaces() {
	let range = |a: usize, b: usize| json!({"start": {"line": 2, "character": a}, "end": {"line": 2, "character": b}});
	let got = completions(&json!([
		{"label": "a", "textEdit": {"newText": "aa", "range": range(3, 6)}, "additionalTextEdits": [{"newText": "", "range": range(0, 1)}]},
		{"label": "b", "textEdit": {"newText": "bb", "range": range(6, 9)}},
		{"label": "c"}]), (2, 5));
	let edit = got[0].edit.as_ref().unwrap();
	assert_eq!((edit.at, edit.range, edit.extra.len()), ((2, 5), Some((3, 6)), 1));
	assert!(got[1].edit.is_none() && got[1].insert == "bb", "a range that is not around the caret is not used");
	assert!(got[2].edit.is_none());
}
