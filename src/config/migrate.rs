// Before Lua, the configuration files were lists of commands (settings.jot, ...). The first time a .lua file is missing
// and the .jot file of that name is there, the .lua file is written from it. The .jot file is left as it was.

use std::path::{Path, PathBuf};
use std::{fs, io};

use super::{FLAGS, TAKES_VALUE};
use crate::lsp;

const RESERVED: &[&str] = &["and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in", "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while"];

// The file to run for `path`: the .lua file, also when the .jot file is named, written from the .jot file if need be.
// Other names are left alone.
pub fn lua_path(path: &Path) -> io::Result<PathBuf> {
	if !path.extension().is_some_and(|e| e == "jot" || e == "lua") {
		return Ok(path.to_path_buf());
	}
	let lua = path.with_extension("lua");
	if !lua.exists() {
		if let Some(text) = old_text(&lua)? {
			fs::write(&lua, commands(&text))?;
		}
	}
	Ok(lua)
}

// the text of the .jot file that belongs to a .lua file, if there is one
pub fn old_text(lua: &Path) -> io::Result<Option<String>> {
	match fs::read(lua.with_extension("jot")) {
		Ok(b) => Ok(Some(String::from_utf8_lossy(&b).trim_start_matches('\u{feff}').to_owned())),
		Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
		Err(e) => Err(e),
	}
}

// does it hold anything but comments?
pub fn has_commands(text: &str) -> bool {
	text.lines().any(|l| !split(l).0.is_empty())
}

// the command of a line, and its comment without the #
fn split(line: &str) -> (&str, Option<&str>) {
	let (code, comment) = line.split_once('#').map_or((line, None), |(a, b)| (a, Some(b.trim_end())));
	(code.trim(), comment)
}

fn quote(s: &str) -> String {
	format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\r', "\\r"))
}

fn list(items: impl Iterator<Item = impl AsRef<str>>) -> String {
	let items: Vec<String> = items.map(|i| quote(i.as_ref())).collect();
	if items.len() == 1 { items[0].clone() } else { format!("{{ {} }}", items.join(", ")) }
}

fn comment(text: &str) -> String {
	format!("--{}{text}", if text.starts_with('[') { " " } else { "" })     // --[[ would start a long comment
}

fn header(what: &str) -> String {
	format!("-- Written from {what}, which Jot no longer reads.\n")
}

// settings, keybindings, colors, and any other file for :source
pub fn commands(text: &str) -> String {
	let mut out = header("the .jot file of the same name");
	for l in text.lines() {
		out += &match split(l) {
			("", None) => String::new(),
			// `#map ctrl+q :q<CR>`: a command that is turned off stays one
			("", Some(c)) => match c.split_once(' ') {
				Some(("map" | "unmap" | "set" | "color" | "source", _)) => format!("--{}", command(split(c).0)),
				_ => comment(c),
			},
			(code, None) => command(code),
			(code, Some(c)) => format!("{} {}", command(code), comment(c)),
		};
		out.push('\n');
	}
	out
}

fn command(code: &str) -> String {
	let code = code.trim_start_matches(':').trim();
	let (name, arg) = code.split_once(' ').unwrap_or((code, ""));
	let arg = arg.trim();
	let (first, rest) = arg.split_once(char::is_whitespace).map_or((arg, ""), |(a, b)| (a, b.trim()));
	let lua = match name {
		"set" => option(first, rest),
		"color" if !first.is_empty() && !rest.is_empty() && !rest.contains(char::is_whitespace) => {
			let plain = first.chars().all(|c| c.is_ascii_lowercase()) && !RESERVED.contains(&first);
			let key = if plain { format!(".{first}") } else { format!("[{}]", quote(first)) };
			let hex = rest.len() == 6 && rest.chars().all(|c| c.is_ascii_hexdigit());
			Some(format!("jot.color{key} = {}", quote(&format!("{}{rest}", if hex { "#" } else { "" }))))
		}
		"map" if !rest.is_empty() => Some(format!("jot.map({}, {})", quote(first), quote(rest))),
		"unmap" if !first.is_empty() => Some(format!("jot.unmap({})", quote(first))),
		"source" if !arg.is_empty() => Some(format!("jot.source({})", quote(&arg.strip_suffix(".jot").map_or(arg.to_owned(), |a| format!("{a}.lua"))))),
		_ => None,
	};
	lua.unwrap_or_else(|| format!("jot.cmd({})", quote(code)))      // what has no Lua form of its own, mistakes included
}

fn option(name: &str, value: &str) -> Option<String> {
	if let Some(off) = name.strip_prefix("no").filter(|n| FLAGS.contains(n) || TAKES_VALUE.contains(n)) {
		return Some(format!("jot.opt.{off} = false"));
	}
	if FLAGS.contains(&name) || (TAKES_VALUE.contains(&name) && value.is_empty()) {
		return Some(format!("jot.opt.{name} = true"));
	}
	if !TAKES_VALUE.contains(&name) {
		return None;
	}
	let number = value.len() < 10 && value.starts_with(|c: char| c.is_ascii_digit()) && value.parse::<f64>().is_ok();
	Some(format!("jot.opt.{name} = {}", match name {
		_ if number => value.to_owned(),
		"syntax" => list(value.split_whitespace()),
		_ => quote(value),
	}))
}

// A data file: the comments stay where they were, inside the table. Lines that said nothing are dropped.
fn table(what: &str, text: &str, entry: impl Fn(&str) -> Option<String>) -> String {
	let mut out = header(what) + "return {\n";
	for l in text.lines() {
		let (code, c) = split(l);
		let parts: Vec<String> = entry(code).into_iter().chain(c.map(comment)).collect();
		if !parts.is_empty() {
			out += &format!("\t{}\n", parts.join(" "));
		}
	}
	out + "}\n"
}

pub fn servers(text: &str) -> String {
	table("servers.jot", text, |code| {
		let s = lsp::parse_server(code)?;
		let markers = if s.markers.is_empty() { String::new() } else { format!(", markers = {}", list(s.markers.iter())) };
		Some(format!("{{ ext = {}, cmd = {}{markers} }},", list(s.exts.iter()), quote(&s.cmd)))
	})
}

// One entry per token: a Lua table cannot hold the same key twice. The first line that names an extension won.
pub fn languages(text: &str) -> String {
	let mut tokens: Vec<(&str, Vec<&str>)> = Vec::new();
	let mut seen = Vec::new();
	for l in text.lines() {
		let mut w = l.split_whitespace();         // no comments here: # is one of the tokens
		let (Some("comment"), Some(exts), Some(token)) = (w.next(), w.next(), w.next()) else { continue };
		for e in exts.split(',').filter(|e| !e.is_empty()) {
			let key = e.trim_start_matches('.').to_lowercase();
			if seen.contains(&key) {
				continue;
			}
			seen.push(key);
			match tokens.iter_mut().find(|t| t.0 == token) {
				Some(t) => t.1.push(e),
				None => tokens.push((token, vec![e])),
			}
		}
	}
	let mut out = header("languages.jot") + "return {\n";
	for (token, exts) in tokens {
		out += &format!("\t[{}] = {},\n", quote(token), list(exts.iter()));
	}
	out + "}\n"
}
