#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod instance;
mod lsp;
mod buffer;
mod editor;
mod mapped;
mod syntax;

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::process::{Child, Command, Stdio};
use std::io::Read;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};
use std::{fs, io};

use buffer::Buffer;
use editor::{Editor, EditorStyle};

const NO_NAME: &str = "[No Name]";
const TUTOR: &str = include_str!("tutor.txt");       // :tutor / :help
// Whole chars out of the bytes read so far; an incomplete char (or a "\r" that may be half a "\r\n") stays in
// `pending` for the next read, unless `last`. Invalid bytes become U+FFFD. Line endings come out as "\n".

fn take_text(pending: &mut Vec<u8>, last: bool) -> String {
	let mut out = String::new();
	loop {
		match std::str::from_utf8(pending) {
			Ok(s) => {
				out += s;
				pending.clear();
				break;
			}
			Err(e) => {
				let ok = e.valid_up_to();
				out += std::str::from_utf8(&pending[..ok]).expect("valid up to here");
				match e.error_len() {
					Some(bad) => {
						out.push('\u{FFFD}');
						pending.drain(..ok + bad);
					}
					None if last => {
						out.push('\u{FFFD}');
						pending.clear();
						break;
					}
					None => {
						pending.drain(..ok);
						break;
					}
				}
			}
		}
	}
	let held = !last && out.ends_with('\r');
	if held {
		out.pop();
		pending.insert(0, b'\r');          //  only if the char after it is not complete too; "\r" first, the rest follows
	}
	out.replace("\r\n", "\n")
}

const SPLASH_FILE: &str = "splash.txt";    // in the config folder: replaces the start screen text
const DEFAULT_SPLASH: &str = r"     _       _
    | | ___ | |_
 _  | |/ _ \| __|
| |_| | (_) | |_
 \___/ \___/ \__|

{version}

~: {home}

:help         the manual, and a place to try things
:e <file>     open a file
:q            quit
";
const SHELL_MAX: u64 = 10 << 20;                        // bytes of output kept from a command
const TUTOR_NAME: &str = "[Tutor]";                    // its buffer's file name: it can be edited but never saved

// Ctrl + wheel changes the font size smoothly: the size is multiplied by the wheel's zoom factor raised to
// this power. Smaller = slower and finer, 1.0 = what the wheel asks for. (The keys still move 1 px at a time.)
const WHEEL_GAIN: f32 = 0.1;
const APP_DIR_NAME: &str = "Jot";
const SETTINGS_FILE: &str = "settings.jot";
const KEYBINDINGS_FILE: &str = "keybindings.jot";
const COLORS_FILE: &str = "colors.jot";
const FONTS_DIR_NAME: &str = "fonts";
const LANGUAGES_DIR_NAME: &str = "grammars";
const MAX_SOURCE_DEPTH: usize = 16;
const DEFAULT_PAIRS: &str = "()[]{}\"\"''``";   // what `set pairs` starts out as: two chars per pair
const AUTOSAVE_DEFAULT: u64 = 30;                       // :set autosave without a number
const AUTOSAVE_RANGE: (u64, u64) = (5, 3600);           // seconds between autosaves
const SWAP_DEFAULT: u64 = 10;                           // :set swap without a number
const MAX_DIAGNOSTICS: usize = 5000;                       // more than this many of a file are not kept
const SWAP_RANGE: (u64, u64) = (2, 300);                // seconds between swap file writes
const SWAP_MAGIC: &str = "JOTSWAP1";                    // first line of a swap file, then the file's path, then the text
const SWAP_EXT: &str = "jot-swap";
const SWAP_SYNC_MAX: usize = 1 << 20;                   // bigger texts are written on another thread

const GRAMMARS_README: &str = "Language packs for syntax highlighting. One folder per language, dropped in while Jot runs:

  grammars/rust/manifest.jot     ext rs                       (extensions or whole file names, e.g. ext Makefile)
  grammars/rust/rust.dll         the compiled grammar         (.so on Linux, .dylib on macOS; any name)
  grammars/rust/highlights.scm   the highlight query          (in the grammar's queries/ folder)

manifest.jot may also say:  lib parser.dll   symbol tree_sitter_rust
:syntax lists what was found and what is used for the current file. set nosyntax turns it all off.
set syntax python rust uses only those packs (pack folder names); plain set syntax uses every pack.
";

const DEFAULT_SERVERS: &str = "# Jot Language servers
# One line per server: lsp <extensions> <command>. The server starts when the first file it handles is opened, with
# the nearest folder above that file that holds .git, Cargo.toml, package.json, ... as its root.
# `ext:languageId` when the id is not the usual one (ts:typescript). Remove the # to use a line, then :lsp reload.
# Ctrl+Space (or two letters, a dot) opens the completion list: Up and Down choose, Enter or Tab insert, Esc closes.
# :def goes to the definition, :hover shows what the server knows (:hover! in a buffer), :fmt formats the file,
# :diag lists the problems, :dn / :dp jump to the next / previous one, :lsp shows what the server is doing.
# A server is found in the lsp folder next to this file (or a folder inside it) before the system's PATH.
# Large files (memory-mapped) are never followed. set nolsp turns it all off.

#lsp rs rust-analyzer
#lsp py,pyi pyright-langserver --stdio
#lsp c,h,cpp,hpp clangd
#lsp ts,tsx,js,jsx typescript-language-server --stdio
#lsp go gopls
";

const LSP_README: &str = "Language servers. servers.jot (in Jot's folder) says which server handles which files:
  lsp rs rust-analyzer
A server is found by its name here first, then in the system's PATH. Put the program in this folder, or in a folder of
its own inside it (one per server, like the language packs):
  lsp/rust-analyzer.exe                    (no .exe on Linux and macOS)
  lsp/clangd/clangd.exe                    only lsp and the folders directly in it are searched
A server that needs its own files (clangd, jdtls) can keep them next to it in its folder.
:lsp reload reads servers.jot again, :lsp says what the server of the current file is doing.
A server is a program that Jot runs, so only drop in ones from a source you trust.
";

const DEFAULT_KEYBINDINGS: &str = "# Jot Keybindings
# One map line per shortcut. <CR> at the end runs the command, without it the text waits in the command bar.
# Jot starts with these already (ctrl+s, ctrl+w, ctrl+f, ctrl+g, ctrl+h, ctrl+o, ctrl+pageup, ctrl+pagedown).
# Remove the # to use a line. :help has the rest.

#map ctrl+q :q<CR>
#map f5 :w<CR>
#unmap ctrl+h
";

const DEFAULT_COLORS: &str = "# Jot Colors

color border 2E2F36
color background 282a36
color cbackground 585C7A
color cborder 46495E
color sbackground 585C7A
color sborder 46495E
color font FFFFFF #D5C1E3
color caret FFFFFF
color selection 8A7C96
color search FFC850
color cursorline 303347
color matchbracket 4E5276

# syntax highlighting (set nosyntax turns it off; set syntax python rust uses only those packs)
color keyword FF79C6
color string F1FA8C
color comment 6272A4
color function 50FA7B
color type 8BE9FD
color number BD93F9
color constant BD93F9
color operator FF79C6
color punctuation D5C1E3
color variable D5C1E3
color property FFB86C

# language server: the line under a problem (set nolsp turns the language servers off)
color error FF5555
color warning FFB86C
color info 8BE9FD
color hint 6272A4

# the completion list of a language server
color popup 44475A
color popupselected 6272A4
color popupfont F8F8F2
";

const DEFAULT_SETTINGS: &str = "# Jot Settings

source keybindings.jot
source colors.jot

set number
set syntax
set caret block
set ignorecase
set smartcase
set cfontsize 16
set sfontsize 16
";


#[derive(Clone, Copy, PartialEq)]
enum Mode {
	Edit,
	Command,
}

enum TriBool {
	Yes,
	No,
	Unknown,
}

enum Error {
	NotACommand,
	UnknownCommand(String),
	UnknownSetArg(String),                          
	UnknownCaretType(String),
	ColorUsage,
	BadHexColor(String),
	UnknownColorElement(String),
	BadFontSize(String),
	CannotOpen(String),
	SourceUsage,
	CircularSource { filepath: String, chain: String },
	SourceTooDeep(usize),
	CouldNotCreateConfig(String),
	NoSuchFile(String),
	NoFontFile(String),
	UnknownFilesystemEntry,
	FileSystemError(String),
	WrongArgument {arg: String, cmd: String},
	NoFileName,
	BadPattern(String),
	PatternNotFound(String),
	NoPreviousPattern,
	BadPairs(String),
	SubstituteUsage,
	BadKey(String),
	TutorNotSaved,
	ShellInSource,
	Lsp(String),
	ShellBusy,
	ShellUsage,
	ShellFailed(String),
	ShellBufferChanged,
	ReplaceLarge,
	NotEditable,
	NoMatch,
	NoSuchBuffer(String),
	BadInterval { name: String, lo: u64, hi: u64 },
	AmbiguousBuffer(String),
}

enum Message {
	CaretType,
	NumberLines,
	WrapState,
	AutopairState,
	AutoindentState,
	CursorlineState,
	MatchbracketState,
	TabsState,
	SplashState,
	SyntaxState,
	LspState,
	AutosaveState,
	SwapState,
	Autosaved(String),
	Recoverable(usize),
	RecoveryDiscarded(usize),
	Buffer { name: String, index: usize, total: usize },
	RelativeState,
	Substituted(usize),
	Pairs,
	WrapLarge,
	UnsavedProgress,
	Sourced(String),
	Written { path: String, lines: usize, bytes: usize },
	Opened { path: String, lines: usize, bytes: usize },
	NewFile(String),
	OpenedLarge { path: String, bytes: usize },
	LoadedLarge { path: String, lines: usize, bytes: usize },   // the line count of a large file is done
	SearchWrapped(bool),   // true = went past the bottom, false = past the top
	SearchCancelled,
	WorkDir,
}

// a command of `:!` / `:r !` running on another thread
struct ShellJob {
	rx: mpsc::Receiver<ShellMsg>,
	child: Arc<Mutex<Child>>,
	cmd: String,
	insert_into: Option<egui::Id>,   // `:r !`: the buffer the output goes to, once the command ends (None: it streams into [Output])
	collected: String,               // `:r !`: the output so far
}

enum ShellMsg {
	Out(String),                     // output that arrived (whole chars, line endings already \n)
	Done { code: Option<i32>, cut: bool },   // cut: more than SHELL_MAX bytes, the rest was dropped
}

// a search of a large file running on another thread
struct SearchJob {
	rx: mpsc::Receiver<Option<(usize, usize, bool)>>,
	stop: Arc<AtomicBool>,
	forward: bool,
}

struct Theme {
	border: egui::Color32,		// border of the main text box
	background: egui::Color32,	// background color of the main text box
	cborder: egui::Color32,		// border of the command bar
	cbackground: egui::Color32,	// background color of the command bar
	sbackground: egui::Color32,	// background color of the status bar
	sborder: egui::Color32,		// border of the status bar
	font: egui::Color32,			// font color
	caret: egui::Color32,		// caret color always at 0.5 alpha
	search: egui::Color32,		// highlight color of search matches
	selection: egui::Color32,	// selection color
	cursorline: egui::Color32,	// background of the caret's line (set cursorline)
	matchbracket: egui::Color32,	// background of a bracket and its partner (set matchbracket)
	tab: Option<egui::Color32>,		// background of the tabs that are not selected (None: the command bar's border color)
	tabselected: Option<egui::Color32>,	// background of the selected tab (None: the text box background, so it flows into it)
	modeedit: egui::Color32,		// background of the mode label in the status bar while editing
	modecommand: egui::Color32,	// the same while typing a command
	modefont: egui::Color32,		// color of the text in the mode label
	splash: egui::Color32,		// color of the start screen text
	syntax: syntax::Palette,	// colors of syntax highlighting, in the order of syntax::GROUPS
	popup: [egui::Color32; 3],	// the completion list: background, selected row, text
	diag: [egui::Color32; 4],	// the line under an error, warning, information and hint of a language server
}

// A buffer that is not the current one. The current buffer lives in the Jot fields (ed, edit_id, filename,
// dirty, loading); `docs[cur]` is None while it does.
struct Doc {
	ed: Editor,
	id: egui::Id,            // its own id, so egui keeps its scroll position
	filename: String,
	dirty: bool,
	loading: Option<String>,
}

struct Jot {
	ed: Editor,				// the main text box: document, caret, selection, undo
	edit_id: egui::Id,			// id of the main text box
	cmd: String, 				// TextEdit text (command box)
	filename: String, 			// path to the file that is currently being edited
	home_dir: String, 			// path to the home dir
	work_dir: String, 			// path to the work dir
	dirty : bool,				// save state flag
	mode_changed : bool, 		// flag to indicate if the application mode should change
	block_caret : bool,			// flag to indicate the type of caret block/line
	line_numbers : bool,			// flag to indicate if line numbers should be drawn
	wrap : bool,					// break long lines into rows (never for large files)
	relative_range : Option<usize>,	// :set rnu N: relative numbers only N lines from the caret
	matchbracket : bool,		// highlight the bracket at the caret and its partner
	cursorline : bool,			// highlight the caret's line
	relative : bool,				// line numbers show the distance from the caret line
	autoindent : bool,			// Enter keeps the indentation of the line above
	autopair : bool,				// typing an opening bracket or quote also types the closing one
	pairs : Vec<(char, char)>,	// which chars pair up
	close : bool,				// flag to indicate if the app should try to close
	theme : Theme,				// theme struct, contains all the colors for the whole app
	mode : Mode,					// current mode Edit/Command
	font_px : f32,				// size of the font (main box)
	cmd_font_px : f32,			// size of the font (command box)
	status_font_px : f32, 		// size of the font (status box)
	config_dir: PathBuf,			// path to the configuration dir 
	source_stack: Vec<PathBuf>,  // the files currently being sourced, outermost first
	source_error: String,
	source_trace: Vec<String>, 	// used to trace the source recursion
	hits: Vec<String>,    		// the candidates for the command line text
	hit_i: Option<usize>, 		// which candidate Tab last picked (None = none yet)
	head: String,         		// the text before the candidate, e.g. ":source Jot/",
	fontfile: String,			// path to the font file to be used
	update_font: bool,			// flag to indicate if the font should be updated
	show_hits: bool,        	// true after Tab, false as soon as the user edits the command text
	search_pat: String,		// last committed search pattern
	search_re: Option<regex::Regex>,	// compiled search_pat
	preview_re: Option<regex::Regex>,	// pattern being typed after / or ? (live highlight)
	search_fwd: bool,		// direction of the last search
	hl_search: bool,			// highlight matches at all (set hlsearch)
	hl_off: bool,			// :noh was used, no highlight until the next search
	ignore_case: bool,		// set ignorecase
	smart_case: bool,		// set smartcase
	wild_start: usize,      	// first candidate shown in the wildmenu (for scrolling)
	shell_job: Option<ShellJob>,
	output_id: Option<egui::Id>,		// the buffer that shows the output of the last `:!` (while it is still unnamed)
	last_shell: String,		// for :!! and :e in the output buffer
	search_job: Option<SearchJob>,	// Some while a large file is being searched
	loading: Option<String>,		// the "lines are still being counted" message, until it is replaced
	docs: Vec<Option<Doc>>,		// one slot per buffer; the current one's slot is None
	cur: usize,				// index of the current buffer in docs
	showtabs: bool,			// draw a tab bar (set showtabs)
	splash_on: bool,			// show the start screen when Jot starts with nothing to open (set splash)
	splash: bool,			// the start screen is showing now: until the first thing is typed or opened
	splash_text: String,		// what it says: <config>/splash.txt, or DEFAULT_SPLASH
	syntax_on: bool,			// color the text with the language packs in <config>/grammars (set syntax)
	syntax_only: Vec<String>,	// set syntax python rust: only these packs are used; empty = every pack
	registry: syntax::Registry,	// the language packs found there
	show_ls: bool,			// :ls: the buffer list is shown where the status bar is
	autosave: Option<u64>,		// :set autosave N: write the file every N seconds while it has changes
	swap: Option<u64>,			// :set swap N: copy unsaved text to a recovery file every N seconds (None: off)
	swap_stale: bool,			// the text changed since the last swap file write
	keymap: Vec<(egui::KeyboardShortcut, String)>,	// the keyboard shortcuts (:map), the most specific first
	caret_end: bool,		// put the command bar's caret at the end of its text next frame
	inbox: Option<std::sync::mpsc::Receiver<Vec<String>>>,	// files that later Jots hand over (instance.rs)
	history: Vec<String>,		// the commands that were run, oldest first (Up / Down in the command bar)
	hist_pos: Option<usize>,	// which of them the command bar shows (None = what the user typed)
	hist_draft: String,		// what was typed before Up was pressed
	last_swap: Instant,
	last_auto: Instant,
	lsp: lsp::Lsp,			// the language servers (servers.jot)
	lsp_on: bool,			// follow the files with them (set lsp)
	comp_seq: u64,			// the number of the last completion request: older answers are dropped
	comp_for: Option<(egui::Id, usize, bool)>,	// the buffer, the start of the word and whether it was asked for with Ctrl+Space
}

impl Default for Theme {
	fn default() -> Self {
		let rgb = egui::Color32::from_rgb;
		Self {
			border: rgb(46, 47, 54),
			background: rgb(40, 42, 54),
			cborder: rgb(70, 73, 94),
			cbackground: rgb(88, 92, 122),
			sbackground: rgb(88, 92, 122),
			sborder: rgb(70, 73, 94),
			font: rgb(213, 193, 227),
			caret: rgb(255, 255, 255),
			selection: rgb(138, 124, 150),
			search: rgb(255, 200, 80),
			cursorline: rgb(48, 51, 71),
			matchbracket: rgb(78, 82, 118),
			tab: None,
			tabselected: None,
			modeedit: rgb(158, 206, 106),
			modecommand: rgb(224, 175, 104),
			modefont: rgb(26, 27, 38),
			splash: rgb(120, 124, 160),
			syntax: syntax::default_palette(),
			popup: [rgb(68, 71, 90), rgb(98, 114, 164), rgb(248, 248, 242)],
			diag: [rgb(255, 85, 85), rgb(255, 184, 108), rgb(139, 233, 253), rgb(98, 114, 164)],
		}
	}
}
//////////////////////////////////////////////////////////////////////////////////
/////////////////////////////////// UTILS ////////////////////////////////////////
//////////////////////////////////////////////////////////////////////////////////

// checks if the final element of the given path is a folder if not is file, shows error when doesnt exist
fn is_folder(path: &Path) -> Result<TriBool, io::Error> {
	let metadata = fs::metadata(path)?;
	if metadata.is_file() {
		Ok(TriBool::No)
	} else if metadata.is_dir() {
		Ok(TriBool::Yes)
	} else {
		Ok(TriBool::Unknown)
	}
}

// the letter the completion list shows before an entry
fn comp_kind(kind: u8) -> char {
	match kind {
		2 | 3 | 4 => 'f',      // method, function, constructor
		5 | 10 => 'p',         // field, property
		6 => 'v',
		7 | 8 | 22 | 25 => 't',   // class, interface, struct, type parameter
		9 => 'm',
		13 | 20 => 'e',        // enum, enum member
		14 => 'k',
		15 => 's',
		21 => 'c',
		_ => '-',
	}
}

fn path_key(path: &Path) -> String {
	let key = path.to_string_lossy().replace('\\', "/");
	if cfg!(windows) { key.to_lowercase() } else { key }
}

fn file_name_of(path: &Path) -> String {
	path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn simplify(path: &Path) -> PathBuf {
	let mut out = PathBuf::new();
	for comp in path.components() {
		match comp {
			Component::CurDir => {}                  // "." means here: skip it
			Component::ParentDir => { out.pop(); }   // ".." means up one folder
			other => out.push(other.as_os_str()),
		}
	}
	out
}

fn default_config_dir() -> PathBuf {
	let portable = std::env::current_exe().ok()
		.and_then(|exe| exe.parent().map(|dir| dir.join(APP_DIR_NAME)));

	if let Some(dir) = portable {
		if dir.is_dir() || std::fs::create_dir_all(&dir).is_ok() {
			return dir;                                              // portable: the folder next to the executable
		}
	}
	dirs::config_dir().unwrap_or_default().join(APP_DIR_NAME)        // fallback: the OS config folder
}

fn default_work_dir() -> String {
	std::env::current_exe().ok()
		.and_then(|exe| exe.parent().map(|dir| dir.to_string_lossy().replace('\\', "/")))
		.unwrap_or_default()
}

fn default_home_dir() -> String {
	let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };   // cfg!(windows) is true when compiled for Windows
	std::env::var(var).unwrap_or_default().replace('\\', "/")       // unwrap_or_default: empty text if the variable isn't set
}

// "()[]{}" -> [('(', ')'), ('[', ']'), ('{', '}')]: two chars per pair, none of them blank
fn parse_pairs(s: &str) -> Option<Vec<(char, char)>> {
	let cs: Vec<char> = s.chars().collect();
	if cs.is_empty() || cs.len() % 2 != 0 || cs.iter().any(|c| c.is_whitespace() || c.is_control()) {
		return None;
	}
	Some(cs.chunks(2).map(|p| (p[0], p[1])).collect())
}

enum Jump {
	Line(usize),   // :42
	By(isize),     // :+3, :-3
}

// A sign means relative. Check it first: "+2".parse::<usize>() succeeds in Rust, and would be taken as line 2.
fn parse_jump(name: &str) -> Option<Jump> {
	if name.starts_with(['+', '-']) {
		name.parse().ok().map(Jump::By)
	} else {
		name.parse().ok().map(Jump::Line)
	}
}

// "/a/b/gi" -> ("a", "b", "gi"): the first char is the delimiter, \<delimiter> is that char itself,
// the closing delimiter and the flags may be left out
fn parse_substitute(s: &str) -> Option<(String, String, String)> {
	let mut cs = s.chars();
	let d = cs.next()?;
	let mut parts = vec![String::new()];
	while let Some(c) = cs.next() {
		if c == '\\' {
			match cs.next() {
				Some(n) if n == d => parts.last_mut()?.push(d),
				Some(n) => parts.last_mut()?.extend(['\\', n]),
				None => parts.last_mut()?.push('\\'),
			}
		} else if c == d && parts.len() < 3 {
			parts.push(String::new());
		} else {
			parts.last_mut()?.push(c);
		}
	}
	if parts.len() < 2 {
		return None;
	}
	parts.resize(3, String::new());
	let flags = parts.pop()?;
	let rep = parts.pop()?;
	Some((parts.pop()?, rep, flags))
}

// Substitute in every line of `text` (the first match only, all of them with `global`); returns the new text
// and how many substitutions were made. A \r before a line break is left alone.
fn substitute(text: &str, re: &regex::Regex, rep: &str, global: bool) -> (String, usize) {
	let limit = if global { usize::MAX } else { 1 };
	let mut n = 0;
	let mut out = String::with_capacity(text.len());
	for (i, line) in text.split('\n').enumerate() {
		if i > 0 {
			out.push('\n');
		}
		let (body, cr) = line.strip_suffix('\r').map_or((line, ""), |b| (b, "\r"));
		let hits = re.find_iter(body).take(limit).count();
		if hits == 0 {
			out.push_str(line);
			continue;
		}
		n += hits;
		out.push_str(&re.replacen(body, if global { 0 } else { 1 }, rep));
		out.push_str(cr);
	}
	(out, n)
}

fn bad_pattern(e: &regex::Error) -> Error {
	let text = e.to_string();
	Error::BadPattern(text.lines().last().unwrap_or("").trim_start_matches("error: ").to_owned())
}

fn parse_hex(hex: &str) -> Option<egui::Color32> {
	if hex.len() != 6 || !hex.is_ascii() {            // is_ascii guards the slicing below
		return None;
	}

	let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
	let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
	let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
	Some(egui::Color32::from_rgb(r, g, b))
}

fn paint_block_caret(ui: &egui::Ui,galley: &egui::Galley,galley_pos: egui::Pos2,cursor: egui::text::CCursor,width: f32,	color: egui::Color32) {
	let r = galley.pos_from_cursor(cursor);            // where the caret sits inside the text layout
	let block = egui::Rect::from_min_size(
		galley_pos + r.min.to_vec2(),                  // layout origin + caret offset = screen position
		egui::vec2(width, r.height()),
	);
	ui.painter().rect_filled(block, 0.0, color);
}

// Width of the character under the caret = distance to the next caret position.
fn caret_width(galley: &egui::Galley, cursor: egui::text::CCursor, fallback: f32) -> f32 {
	let here = galley.pos_from_cursor(cursor).min.x;
	let next = galley.pos_from_cursor(egui::text::CCursor::new(cursor.index + 1)).min.x;
	// at the end of a line or the text there is no next character on this row
	if next > here { next - here } else { fallback }
}
//////////////////////////////////////////////////////////////////////////////////
//////////////////////////////////////////////////////////////////////////////////
//////////////////////////////////////////////////////////////////////////////////

impl Jot {

	fn error_log(&mut self, error: Error) {	
		self.cmd = match error {
			Error::NotACommand => "E: To run a command prefix it with :".to_owned(),
			Error::UnknownCommand(command) => format!("E: Unknown command {command}"),
			Error::UnknownSetArg(arg) => format!("E: Unknown set argument {arg}"),
			Error::UnknownCaretType(caret_type) => format!("E: Unknown caret type {caret_type}. Available types: block, line"),
			Error::ColorUsage => "E: color <border|background|cborder|cbackground|sbackground|sborder|font|caret|selection|search|cursorline|matchbracket|tab|tabselected|modeedit|modecommand|modefont|splash|error|warning|info|hint|popup|popupselected|popupfont|keyword|string|comment|function|type|number|constant|operator|punctuation|variable|property> <hex> (tab and tabselected also take 'default')".to_owned(),
			Error::BadHexColor(hex) => format!("E: Invalid hex color {hex}"),
			Error::UnknownColorElement(name) => format!("E: Unknown color element {name}"),
			Error::BadFontSize(v) => format!("E: Invalid font size '{v}' (use a number from 1 to 72)"),
			Error::CannotOpen(path) => format!("E: Cannot open {path}"),
			Error::SourceUsage => "E: source <file>".to_owned(),
			Error::CircularSource { filepath, chain } => format!("E: Circular source of {filepath} ({chain})"),
			Error::SourceTooDeep(depth) => format!("E: Source nesting deeper than {depth}"),
			Error::CouldNotCreateConfig(err) => format!("E: Could not create default config: {err}"),
			Error::NoSuchFile(path) => format!("E: Could not find file at {path}"),
			Error::NoFontFile(path) => format!("E: Could not find font {path} in the fonts directory"),
			Error::WrongArgument {arg, cmd} => format!("E: Wrong argument {arg}  for command {cmd}"),
			Error::UnknownFilesystemEntry => "E: Unknown filesystem entry type".to_owned(),
			Error::FileSystemError(e) => format!("E: Filesystem error: {e}"),
			Error::Lsp(e) => format!("E: lsp: {e}"),
			Error::ShellInSource => "E: a sourced file cannot run commands (type it, or :map it to a key)".to_owned(),
			Error::ShellBusy => "E: a command is still running (Esc stops it)".to_owned(),
			Error::ShellUsage => "E: :!command runs it, :!! runs the last one again, :r !command inserts its output".to_owned(),
			Error::ShellFailed(e) => format!("E: could not run it: {e}"),
			Error::ShellBufferChanged => "E: the buffer changed while the command ran, its output was dropped".to_owned(),
			Error::TutorNotSaved => "E: the tutor cannot be saved (:e puts it back as it was, :q closes it)".to_owned(),
			Error::NoFileName => "E: No file name".to_owned(),
			Error::BadPattern(e) => format!("E: Invalid pattern: {e}"),
			Error::PatternNotFound(p) => format!("E: Pattern not found: {p}"),
			Error::BadPairs(p) => format!("E: pairs needs two characters per pair, no blanks, like ()[]{{}} (got '{p}')"),
			Error::BadKey(k) => format!("E: bad key {k}: write it like ctrl+s, alt+shift+f or f5 (needs ctrl or alt, unless it is an F key)"),
			Error::SubstituteUsage => "E: usage :s/pattern/replacement/[gi] (:%s for the whole file)".to_owned(),
			Error::ReplaceLarge => "E: :%s is not available on large files, use :s on a line".to_owned(),
			Error::NotEditable => "E: the file is still being indexed, try again in a moment".to_owned(),
			Error::NoMatch => "E: no bracket at the caret, or its partner is too far away".to_owned(),
			Error::NoSuchBuffer(a) => format!("E: No buffer matching {a}"),
			Error::BadInterval { name, lo, hi } => format!("E: {name} needs a number of seconds from {lo} to {hi}"),
			Error::AmbiguousBuffer(a) => format!("E: More than one buffer matches {a}"),
			Error::NoPreviousPattern => "E: No previous search pattern".to_owned(),
		}
	}
	
	fn message_log(&mut self, message: Message){
		self.cmd = match message {
			Message::CaretType => if self.block_caret {"block".to_owned()} else {"line".to_owned()},
			Message::WrapState => match (self.wrap, self.ed.buf.large()) {
				(true, true) => "wrap (off for this large file)".to_owned(),
				(true, false) => "wrap".to_owned(),
				(false, _) => "nowrap".to_owned(),
			},
			Message::AutopairState => if self.autopair {"autopair".to_owned()} else {"noautopair".to_owned()},
			Message::AutoindentState => if self.autoindent {"autoindent".to_owned()} else {"noautoindent".to_owned()},
			Message::Substituted(n) => format!("{n} substitution{}", if n == 1 {""} else {"s"}),
			Message::RelativeState => match (self.relative, self.relative_range) {
				(true, Some(r)) => format!("relativenumber {r}"),
				(true, None) => "relativenumber".to_owned(),
				(false, _) => "norelativenumber".to_owned(),
			},
			Message::CursorlineState => if self.cursorline {"cursorline".to_owned()} else {"nocursorline".to_owned()},
			Message::MatchbracketState => if self.matchbracket {"matchbracket".to_owned()} else {"nomatchbracket".to_owned()},
			Message::SyntaxState => if !self.syntax_on {"nosyntax".to_owned()} else { format!("syntax {}", self.syntax_only.join(" ")).trim_end().to_owned() },
			Message::LspState => if self.lsp_on {"lsp".to_owned()} else {"nolsp".to_owned()},
			Message::SplashState => if self.splash_on {"splash".to_owned()} else {"nosplash".to_owned()},
			Message::TabsState => if self.showtabs {"showtabs".to_owned()} else {"noshowtabs".to_owned()},
			Message::AutosaveState => match self.autosave { Some(s) => format!("autosave {s}"), None => "noautosave".to_owned() },
			Message::SwapState => match self.swap { Some(s) => format!("swap {s}"), None => "noswap".to_owned() },
			Message::Autosaved(name) => format!("\"{name}\" autosaved"),
			Message::Recoverable(n) => format!("{n} recovery file{} from a crash: :recover opens {}, :recover! deletes {}", if n == 1 {""} else {"s"}, if n == 1 {"it"} else {"them"}, if n == 1 {"it"} else {"them"}),
			Message::RecoveryDiscarded(n) => format!("{n} recovery file{} deleted", if n == 1 {""} else {"s"}),
			Message::Buffer { name, index, total } => format!("\"{name}\" buffer {index}/{total}"),
			Message::Pairs => format!("pairs {}", self.pairs.iter().flat_map(|&(a, b)| [a, b]).collect::<String>()),
			Message::WrapLarge => "wrap is on, but it stays off for large files".to_owned(),
			Message::NumberLines => if self.line_numbers {"number".to_owned()} else {"nonumber".to_owned()},
			Message::UnsavedProgress => "No write since last change".to_owned(),
			Message::Sourced(path) => format!("Sourced {path} successfully"),
			Message::Written { path, lines, bytes } => format!("\"{path}\" {lines}L, {bytes}B written"),
			Message::Opened { path, lines, bytes } => format!("\"{path}\" {lines}L, {bytes}B"),
			Message::NewFile(path) => format!("\"{path}\" [New File]"),
			Message::LoadedLarge { path, lines, bytes } => format!("\"{path}\" {lines}L, {bytes}B (large file: ready)"),
			Message::OpenedLarge { path, bytes } => format!("\"{path}\" {bytes}B (large file: lines are still being counted, editing starts when that is done)"),
			Message::SearchCancelled => "search cancelled".to_owned(),
			Message::SearchWrapped(forward) => if forward {"search hit BOTTOM, continuing at TOP".to_owned()} else {"search hit TOP, continuing at BOTTOM".to_owned()},
			Message::WorkDir => self.work_dir.clone(),
		}
	}
	
	fn resolve_dir(&mut self, path: &str, cmd: &str) -> Option<String> {
		let path = path.trim();
		let full = simplify(&self.resolve(path));
		match is_folder(&full) {
			Ok(TriBool::Yes) => Some(full.to_string_lossy().replace('\\', "/")),
			Ok(TriBool::No) => {
				self.error_log(Error::WrongArgument { arg: path.to_owned(), cmd: cmd.to_owned() });
				None
			}
			Ok(TriBool::Unknown) => {
				self.error_log(Error::UnknownFilesystemEntry);
				None
			}
			Err(e) if e.kind() == io::ErrorKind::NotFound => {
				self.error_log(Error::NoSuchFile(full.display().to_string()));
				None
			}
			Err(e) => {
				self.error_log(Error::FileSystemError(e.to_string()));
				None
			}
		}
	}
	
	fn set_home_dir(&mut self, path : &str) {		
		if let Some(dir) = self.resolve_dir(path, "set home") {
			self.home_dir = dir;
		}
	}
		
	fn build_hits(&mut self) {
		self.hits.clear();
		self.hit_i = None;
		self.wild_start = 0;

		let cmd = self.cmd.clone();                     // a copy, so we don't fight the borrow checker
		let Some(sp) = cmd.find(' ') else { return; };  // no space yet: still typing the command name
		let command = cmd[..sp].trim_start_matches(':');
		if command == "b" || command == "buffer" {
			let prefix = cmd[sp + 1..].to_lowercase();
			let names: Vec<String> = (0..self.docs.len()).map(|i| self.doc_name(i)).filter(|n| n.to_lowercase().starts_with(&prefix)).collect();
			self.hits = names;
			self.head = cmd[..=sp].to_owned();
			return;
		}
		if !["e", "e!", "w", "wq", "cd", "source"].contains(&command) {
			return;                                      // this command takes no path
		}

		let arg = &cmd[sp + 1..];
		// Split the argument at the last slash: "Jot/col" -> folder "Jot/", prefix "col".
		let slash = arg.rfind(['/', '\\']).map(|i| i + 1).unwrap_or(0);
		let (dir, prefix) = arg.split_at(slash);
		let head = format!("{}{}", &cmd[..=sp], dir);   // everything before the prefix, kept when completing

		let Ok(entries) = std::fs::read_dir(self.resolve(dir)) else { return; };

		let mut folders = Vec::new();
		let mut files = Vec::new();
		for entry in entries.flatten() {                 // flatten() skips entries that failed to read
			let name = entry.file_name().to_string_lossy().into_owned();
			if !name.starts_with(prefix) {
				continue;
			}
			if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
				folders.push(format!("{name}/"));
			} else if command != "cd" {                  // cd only lists folders
				files.push(name);
			}
		}
		folders.sort_by_key(|n| n.to_lowercase());
		files.sort_by_key(|n| n.to_lowercase());
		folders.extend(files);                           // folders first, then files

		self.hits = folders;
		self.head = head;
	}

	// :syntax lists the language packs and the one this file uses; :syntax reload looks at the folder at once;
	// :syntax on / off is `set syntax` / `set nosyntax`
	fn syntax_cmd(&mut self, arg: &str) {
		match arg.trim() {
			"" => {}
			"on" => self.syntax_on = true,
			"off" => self.syntax_on = false,
			"reload" => {}
			other => return self.error_log(Error::WrongArgument { arg: other.to_owned(), cmd: "syntax".to_owned() }),
		}
		let dir = self.config_dir.join(LANGUAGES_DIR_NAME);
		self.registry.refresh(&dir, true);
		let this = match self.registry.name_for(&self.filename) {
			Some(n) => self.registry.failure(&n).map_or(n.clone(), |e| format!("{n} FAILED: {e}")),
			None => "no pack for it".to_owned(),
		};
		let state = if !self.syntax_on { "nosyntax".to_owned() } else { format!("syntax {}", self.syntax_only.join(" ")).trim_end().to_owned() };
		self.cmd = format!("{state} | {} | this file: {this}", self.registry.describe());
	}

	// :map                 lists the shortcuts       :map ctrl+s          shows one
	// :map ctrl+s :w<CR>   sets one (with <CR> the command runs, without it the text waits in the command bar)
	fn map_cmd(&mut self, arg: &str) {
		let arg = arg.trim();
		let (spec, text) = arg.split_once(char::is_whitespace).map_or((arg, ""), |(a, b)| (a, b.trim()));
		let show = |k: &(egui::KeyboardShortcut, String)| format!("{} {}", key_label(&k.0), k.1);
		if spec.is_empty() {
			self.cmd = self.keymap.iter().map(show).collect::<Vec<_>>().join(" | ");
			return;
		}
		let Some(key) = parse_key(spec) else { return self.error_log(Error::BadKey(spec.to_owned())) };
		if text.is_empty() {
			self.cmd = self.keymap.iter().find(|k| k.0 == key).map_or_else(|| format!("{} is not mapped", key_label(&key)), show);
			return;
		}
		self.keymap.retain(|k| k.0 != key);
		self.keymap.push((key, text.to_owned()));
		// Shift and Alt that are not asked for are ignored when matching, so the shortcuts that ask for more go first
		self.keymap.sort_by_key(|k| std::cmp::Reverse(k.0.modifiers.shift as u8 + k.0.modifiers.alt as u8));
	}

	// what a shortcut does: run the command (text ends in <CR>), or leave the text in the command bar to finish
	fn apply_key(&mut self, text: &str) {
		if let Some(cmd) = text.strip_suffix("<CR>") {
			self.run(cmd);
		} else {
			self.set_mode(Mode::Command);
			self.cmd = text.to_owned();
			self.caret_end = true;
		}
	}

	// Up (older) / Down (newer, and finally back to what was typed). Returns true if the text changed.
	fn recall(&mut self, up: bool) -> bool {
		let pos = match (self.hist_pos, up) {
			(None, true) if !self.history.is_empty() => {
				self.hist_draft = self.cmd.clone();
				Some(self.history.len() - 1)
			}
			(Some(i), true) => Some(i.saturating_sub(1)),
			(Some(i), false) if i + 1 < self.history.len() => Some(i + 1),
			(Some(_), false) => None,
			_ => return false,
		};
		self.cmd = match pos {
			Some(i) => self.history[i].clone(),
			None => std::mem::take(&mut self.hist_draft),
		};
		self.hist_pos = pos;
		true
	}

	// fill in the next candidate (forward = Tab, backward = Shift+Tab). Returns true if the text changed.
	fn complete(&mut self, forward: bool) -> bool {
		if self.hits.is_empty() {
			return false;
		}
		let len = self.hits.len();
		let i = match (self.hit_i, forward) {
			(Some(i), true) => (i + 1) % len,            // next one, wrapping back to the first
			(Some(i), false) => (i + len - 1) % len,     // previous one, wrapping to the last
			(None, true) => 0,
			(None, false) => len - 1,
		};
		self.hit_i = Some(i);
		self.cmd = format!("{}{}", self.head, self.hits[i]);

		// A single folder: step into it right away, so the next Tab lists what's inside.
		if self.hits.len() == 1 && self.cmd.ends_with('/') {
			self.build_hits();
		}
		self.show_hits = true;                           // show the wildmenu from the first Tab on
		true
	}
	
	// Creates the folders and any missing default files. Returns false if something failed.
	fn ensure_config(&mut self) -> bool {
		let config_dir = self.config_dir.clone();      // a copy, so we can still call self.error_log below
		let fonts_dir = config_dir.join(FONTS_DIR_NAME);
		let languages_dir = config_dir.join(LANGUAGES_DIR_NAME);
	

		let servers_dir = config_dir.join(lsp::LSP_DIR);
		for dir in [&config_dir, &fonts_dir, &languages_dir, &servers_dir] {
			if let Err(e) = std::fs::create_dir_all(dir) {   // also succeeds if the folder already exists
				self.error_log(Error::CouldNotCreateConfig(e.to_string()));
				return false;
			}
		}

		let defaults = [
			(SETTINGS_FILE, DEFAULT_SETTINGS),
			(KEYBINDINGS_FILE, DEFAULT_KEYBINDINGS),
			(COLORS_FILE, DEFAULT_COLORS),
			(lsp::SERVERS_FILE, DEFAULT_SERVERS),
		];
		for (name, content) in defaults {
			let path = config_dir.join(name);
			if path.exists() {
				continue;                                  // never overwrite the user's files
			}
			if let Err(e) = std::fs::write(&path, content) {
				self.error_log(Error::CouldNotCreateConfig(e.to_string()));
				return false;
			}
		}
		let readme = languages_dir.join("README.txt");
		if !readme.exists() {
			let _ = std::fs::write(&readme, GRAMMARS_README);
		}
		let readme = servers_dir.join("README.txt");
		if !readme.exists() {
			let _ = std::fs::write(&readme, LSP_README);
		}
		true
	}

	fn load_config(&mut self) {
		if !self.ensure_config() {
			return;
		}
		let settings = self.config_dir.join(SETTINGS_FILE);
		self.source(&settings);
		self.lsp.load(&self.config_dir);     // read directly: a sourced file may not run commands, and this one only names them
	}

	// "~" and "~/x" mean the home folder.
	fn expand(&self, p: &str) -> String {
		let expanded = if p == "~" {
			self.home_dir.clone()
		} else if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
			format!("{}/{}", self.home_dir, rest)
		} else {
			p.to_owned()
		};
		self.fix_windows_path(&expanded)
	}

	// Windows only: "D:" -> "D:/", "D:foo" -> "D:/foo", "/foo" -> "<current drive>/foo".
	fn fix_windows_path(&self, p: &str) -> String {
		if !cfg!(windows) {
			return p.to_owned();
		}
		let b = p.as_bytes();
		let has_drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
		if has_drive && (b.len() == 2 || (b[2] != b'/' && b[2] != b'\\')) {
			return format!("{}/{}", &p[..2], &p[2..]);   // safe: the first two bytes are ASCII
		}
		let rooted = p.starts_with('/') || p.starts_with('\\');
		let unc = p.starts_with("//") || p.starts_with("\\\\");
		if rooted && !unc {
			if let Some(drive) = self.work_dir.get(..2).filter(|d| d.ends_with(':')) {
				return format!("{drive}{p}");
			}
		}
		p.to_owned()
	}

	// Typed by hand: relative paths are relative to the working directory.
	fn resolve(&self, p: &str) -> PathBuf {
		let expanded = PathBuf::from(self.expand(p));
		if expanded.is_absolute() { expanded } else { Path::new(&self.work_dir).join(expanded) }
	}

	// Inside a sourced file: relative paths are relative to that file's folder.
	fn resolve_for_source(&self, p: &str) -> PathBuf {
		let Some(current) = self.source_stack.last() else {
			return self.resolve(p);                       // the stack is empty: typed by hand
		};
		let expanded = PathBuf::from(self.expand(p));
		if expanded.is_absolute() {
			return expanded;
		}
		current.parent().unwrap_or(Path::new("")).join(expanded)
	}

	fn source(&mut self, filepath: &Path) {
		let filepath = simplify(filepath);
		let key = path_key(&filepath);

		if self.source_stack.iter().any(|p| path_key(p) == key) {
			let chain = self.source_stack.iter().map(|p| file_name_of(p)).collect::<Vec<_>>().join(" -> ");
			self.error_log(Error::CircularSource { filepath: file_name_of(&filepath), chain });
			return;
		}
		if self.source_stack.len() >= MAX_SOURCE_DEPTH {
			self.error_log(Error::SourceTooDeep(MAX_SOURCE_DEPTH));
			return;
		}

		self.source_stack.push(filepath.clone());
		self.source_run(&filepath);
		self.source_stack.pop();

		// Only the outermost call reports, so the trace is complete.
		if self.source_stack.is_empty() && !self.source_error.is_empty() {
			self.cmd = format!("{} [{}]", self.source_error, self.source_trace.join(" <- "));
			self.source_error.clear();
			self.source_trace.clear();
		}
	}

	fn source_run(&mut self, filepath: &Path) {
		let Ok(contents) = std::fs::read_to_string(filepath) else {
			self.error_log(Error::CannotOpen(filepath.display().to_string()));
			return;
		};
		// Notepad can put an invisible marker (BOM) at the start of a file. Skip it.
		let contents = contents.trim_start_matches('\u{feff}');

		for (index, raw) in contents.lines().enumerate() {
			let line = raw.split('#').next().unwrap_or("").trim();   // drop comments
			if line.is_empty() {
				continue;
			}
			let command = if line.starts_with(':') { line.to_owned() } else { format!(":{line}") };

			self.run(&command);

			// The first error stops this file. Each file up the chain adds its own line to the trace.
			if self.cmd.starts_with("E:") {
				if self.source_error.is_empty() {
					self.source_error = self.cmd.clone();
				}
				self.source_trace.push(format!("{} L{}", file_name_of(filepath), index + 1));
				return;
			}
		}

		self.message_log(Message::Sourced(filepath.display().to_string()));
	}
	
	fn apply_caret_style(&self, ui: &mut egui::Ui) {
		if self.block_caret {
			ui.visuals_mut().text_cursor.stroke = egui::Stroke::NONE;
		} else {
			ui.visuals_mut().text_cursor.stroke.color = self.theme.caret;
		}
	}
	
	fn parse_font_px(&mut self, value: &str) -> Option<f32> {
		match value.trim().parse::<f32>() {
			Ok(px) if (1.0..=72.0).contains(&px) => Some(px),
			_ => {
				self.error_log(Error::BadFontSize(value.trim().to_owned()));
				None
			}
		}
	}	

	fn set_mode(&mut self, mode : Mode){
		self.mode = mode;
		self.mode_changed = true;
		self.cmd.clear();
		self.hits.clear();
		self.hit_i = None;
		self.show_hits = false;
		self.preview_re = None;
		self.show_ls = false;
	}
	
	// Allows setting caret to block or the simple line
	fn set_caret(&mut self, value : &str) {
		match value.trim() {
			"block" => self.block_caret = true,
			"line" => self.block_caret = false,
			_ => self.error_log(Error::UnknownCaretType(value.to_owned())),
		}
	}
	
	fn zoom(&mut self, step: f32) {
		self.font_px = (self.font_px + step).clamp(8.0, 72.0);
	}
	
	fn color(&mut self, arg: &str) {
		// next() takes the next word. We need exactly two words, so a third next() must give None.
		let mut parts = arg.split_whitespace();
		let (Some(element), Some(hex), None) = (parts.next(), parts.next(), parts.next()) else {
			self.error_log(Error::ColorUsage);
			return;
		};

		if hex == "default" {        // back to following the other colors
			match element {
				"tab" => self.theme.tab = None,
				"tabselected" => self.theme.tabselected = None,
				_ => self.error_log(Error::BadHexColor(hex.to_owned())),
			}
			return;
		}

		let Some(color) = parse_hex(hex) else {
			self.error_log(Error::BadHexColor(hex.to_owned()));
			return;
		};

		match element {
			"border" => self.theme.border = color,
			"background" => self.theme.background = color,
			"cborder" => self.theme.cborder = color,
			"cbackground" => self.theme.cbackground = color,
			"sbackground" => self.theme.sbackground = color,
			"sborder" => self.theme.sborder = color,
			"font" => self.theme.font = color,
			"caret" => self.theme.caret = color,
			"selection" => self.theme.selection = color,
			"search" => self.theme.search = color,
			"cursorline" => self.theme.cursorline = color,
			"matchbracket" => self.theme.matchbracket = color,
			"tab" => self.theme.tab = Some(color),
			"tabselected" => self.theme.tabselected = Some(color),
			"modeedit" => self.theme.modeedit = color,
			"modecommand" => self.theme.modecommand = color,
			"modefont" => self.theme.modefont = color,
			"splash" => self.theme.splash = color,
			"popup" => self.theme.popup[0] = color,
			"popupselected" => self.theme.popup[1] = color,
			"popupfont" => self.theme.popup[2] = color,
			"error" => self.theme.diag[0] = color,
			"warning" => self.theme.diag[1] = color,
			"info" => self.theme.diag[2] = color,
			"hint" => self.theme.diag[3] = color,
			_ => match syntax::GROUPS.iter().position(|g| *g == element) {
				Some(i) => self.theme.syntax[i] = color,
				None => self.error_log(Error::UnknownColorElement(element.to_owned())),
			},
		}
	}
	
	fn set(&mut self, arg : &str) {
		let arg = arg.trim();
		let (name, value) = arg.split_once(' ').unwrap_or((arg, ""));
	
		// vim-style `pairs+=<>`, `pairs-=<>`, `pairs&` (no spaces around the operator)
		if name == "pairs&" {
			self.pairs = parse_pairs(DEFAULT_PAIRS).unwrap_or_default();
			return;
		}
		if let Some((add, v)) = name.strip_prefix("pairs+=").map(|v| (true, v)).or_else(|| name.strip_prefix("pairs-=").map(|v| (false, v))) {
			match parse_pairs(v) {
				Some(new) => for p in new {
					self.pairs.retain(|q| *q != p);
					if add { self.pairs.push(p); }
				},
				None => self.error_log(Error::BadPairs(v.to_owned())),
			}
			return;
		}

		match name {
			"number" => self.line_numbers = true,
			"nonumber" => self.line_numbers = false,
			"wrap" => {
				self.wrap = true;
				if self.ed.buf.large() {
					self.message_log(Message::WrapLarge);
				}
			}
			"nowrap" => self.wrap = false,
			"relativenumber" | "rnu" => {
				// an optional number limits how far from the caret line the distances are shown; no number = no limit
				let value = value.trim();
				let range = if value.is_empty() { Ok(None) } else { value.parse::<usize>().map(Some) };
				match range {
					Ok(r) => { self.relative = true; self.relative_range = r; }
					Err(_) => self.error_log(Error::WrongArgument { arg: value.to_owned(), cmd: "relativenumber".to_owned() }),
				}
			}
			"norelativenumber" | "nornu" => self.relative = false,
			"relativenumber?" | "rnu?" => self.message_log(Message::RelativeState),
			"cursorline" | "cul" => self.cursorline = true,
			"nocursorline" | "nocul" => self.cursorline = false,
			"cursorline?" | "cul?" => self.message_log(Message::CursorlineState),
			"matchbracket" | "mb" => self.matchbracket = true,
			"nomatchbracket" | "nomb" => self.matchbracket = false,
			"matchbracket?" | "mb?" => self.message_log(Message::MatchbracketState),
			"showtabs" => self.showtabs = true,
			"noshowtabs" => self.showtabs = false,
			"showtabs?" => self.message_log(Message::TabsState),
			"splash" => self.splash_on = true,
			"nosplash" => self.splash_on = false,
			"splash?" => self.message_log(Message::SplashState),
			"syntax" => {
				self.syntax_on = true;
				self.syntax_only = value.split_whitespace().map(str::to_lowercase).collect();    // none given = every pack
			}
			"nosyntax" => self.syntax_on = false,
			"syntax?" => self.message_log(Message::SyntaxState),
			"lsp" => self.lsp_on = true,
			"nolsp" => {
				self.lsp_on = false;
				self.clear_diagnostics();
			}
			"lsp?" => self.message_log(Message::LspState),
			"autosave" => self.set_interval("autosave", value, AUTOSAVE_DEFAULT, AUTOSAVE_RANGE),
			"noautosave" => self.autosave = None,
			"autosave?" => self.message_log(Message::AutosaveState),
			"swap" => self.set_interval("swap", value, SWAP_DEFAULT, SWAP_RANGE),
			"noswap" => self.swap = None,
			"swap?" => self.message_log(Message::SwapState),
			"autoindent" => self.autoindent = true,
			"noautoindent" => self.autoindent = false,
			"autoindent?" => self.message_log(Message::AutoindentState),
			"autopair" => self.autopair = true,
			"noautopair" => self.autopair = false,
			"autopair?" => self.message_log(Message::AutopairState),
			"pairs" => match parse_pairs(value.trim()) {
				Some(p) => self.pairs = p,
				None => self.error_log(Error::BadPairs(value.trim().to_owned())),
			},
			"pairs?" => self.message_log(Message::Pairs),
			"wrap?" => self.message_log(Message::WrapState),
			"ignorecase" => self.ignore_case = true,
			"noignorecase" => self.ignore_case = false,
			"smartcase" => self.smart_case = true,
			"nosmartcase" => self.smart_case = false,
			"hlsearch" => self.hl_search = true,
			"nohlsearch" => self.hl_search = false,
			"number?" => self.message_log(Message::NumberLines),
			"caret" => self.set_caret(value),
			"caret?" => self.message_log(Message::CaretType),
			"font" => self.set_font(value),
			"home" => self.set_home_dir(value),
			"cfontsize" => {
				if let Some(px) = self.parse_font_px(value) {   // only change the size if the number was valid
					self.cmd_font_px = px;
				}
			}
			"sfontsize" => {
				if let Some(px) = self.parse_font_px(value) {
					self.status_font_px = px;
				}
			}
			_ => self.error_log(Error::UnknownSetArg(name.to_owned())),
		}
	}
	
	fn set_font(&mut self, path : &str) {
		let exe_dir = std::env::current_exe().expect("Failed to get executable path");
		let font_path = exe_dir.parent().unwrap().join(APP_DIR_NAME).join(FONTS_DIR_NAME).join(path);

		if font_path.is_file(){
			self.fontfile = font_path.to_string_lossy().into_owned();
			self.update_font = true;
		} else {
			self.error_log(Error::NoFontFile(path.to_owned()));
		}
	}
	
	// ---------------------------------------------------------------- buffers

	fn doc_id(&self, i: usize) -> egui::Id {
		if i == self.cur { self.edit_id } else { self.docs[i].as_ref().map_or(self.edit_id, |d| d.id) }
	}

	fn doc_name(&self, i: usize) -> String {
		let f = self.doc_path(i);
		if f == NO_NAME {
			if Some(self.doc_id(i)) == self.output_id { "[Output]".to_owned() } else { f }
		} else {
			file_name_of(Path::new(&f))
		}
	}

	fn doc_path(&self, i: usize) -> String {
		if i == self.cur {
			return self.filename.clone();
		}
		self.docs[i].as_ref().map_or_else(|| NO_NAME.to_owned(), |d| d.filename.clone())
	}

	fn doc_dirty(&self, i: usize) -> bool {
		if self.doc_path(i) == TUTOR_NAME || self.output_index() == Some(i) {
			return false;      // nothing in it is worth keeping
		}
		if i == self.cur { self.dirty } else { self.docs[i].as_ref().is_some_and(|d| d.dirty) }
	}

	fn any_dirty(&self) -> bool {
		(0..self.docs.len()).any(|i| self.doc_dirty(i))
	}

	fn take_current(&mut self) -> Doc {
		Doc {
			ed: std::mem::replace(&mut self.ed, Editor::new()),
			id: self.edit_id,
			filename: std::mem::take(&mut self.filename),
			dirty: std::mem::take(&mut self.dirty),
			loading: self.loading.take(),
		}
	}

	fn put_current(&mut self, d: Doc) {
		self.ed = d.ed;
		self.edit_id = d.id;
		self.filename = d.filename;
		self.dirty = d.dirty;
		self.loading = d.loading;
		self.swap_stale = false;
		self.mode_changed = true;     // the new editor takes the keyboard focus
		self.show_ls = false;
	}

	fn switch_to(&mut self, i: usize) {
		if i == self.cur || i >= self.docs.len() {
			return;
		}
		self.cancel_search();         // it belongs to the buffer we are leaving
		self.leaving_buffer();
		let old = self.take_current();
		self.docs[self.cur] = Some(old);
		if let Some(d) = self.docs[i].take() {
			self.put_current(d);
			self.cur = i;
		}
	}

		// the current buffer is about to be parked: bring its swap file up to date, and autosave it
		fn leaving_buffer(&mut self) {
			self.autosave_now();
			if self.swap_stale {
				self.write_swap();
			}
		}
	
	
	// a new buffer, which becomes the current one
	fn add_doc(&mut self, d: Doc) {
		self.cancel_search();
		self.leaving_buffer();
		let old = self.take_current();
		self.docs[self.cur] = Some(old);
		self.docs.push(None);
		self.cur = self.docs.len() - 1;
		self.put_current(d);
	}

	fn announce_buffer(&mut self) {
		let name = self.doc_name(self.cur);
		self.message_log(Message::Buffer { name, index: self.cur + 1, total: self.docs.len() });
	}

	// :b 2 or :b name (an exact file name, or a part of one that only one buffer has)
	fn buffer_cmd(&mut self, arg: &str) {
		let arg = arg.trim();
		if arg.is_empty() {
			return self.announce_buffer();
		}
		let n = self.docs.len();
		let target = if let Ok(k) = arg.parse::<usize>() {
			(1..=n).contains(&k).then(|| k - 1)
		} else {
			let want = arg.to_lowercase();
			let names: Vec<String> = (0..n).map(|i| self.doc_name(i).to_lowercase()).collect();
			let exact: Vec<usize> = (0..n).filter(|&i| names[i] == want).collect();
			let hits = if exact.len() == 1 { exact } else { (0..n).filter(|&i| names[i].contains(&want)).collect() };
			match hits.len() {
				0 => None,
				1 => Some(hits[0]),
				_ => return self.error_log(Error::AmbiguousBuffer(arg.to_owned())),
			}
		};
		match target {
			Some(i) => {
				self.switch_to(i);
				self.announce_buffer();
			}
			None => self.error_log(Error::NoSuchBuffer(arg.to_owned())),
		}
	}

	// :bn (+1) and :bp (-1), wrapping around
	fn buffer_step(&mut self, delta: isize) {
		let n = self.docs.len() as isize;
		self.switch_to((self.cur as isize + delta).rem_euclid(n) as usize);
		self.announce_buffer();
	}

	// :q closes the buffer (and quits when it was the last one), :bd closes it but keeps the app open
	fn close_buffer(&mut self, force: bool, quit_on_last: bool) {
		if self.dirty && !force {
			return self.message_log(Message::UnsavedProgress);
		}
		self.cancel_search();
		self.drop_swap();             // closing: nothing left to recover (the buffer is saved, or thrown away on purpose)
		if self.docs.len() == 1 {
			if quit_on_last {
				self.close = true;
			} else {
				let empty = Doc { ed: Editor::new(), id: egui::Id::unique("edit_area"), filename: NO_NAME.to_owned(), dirty: false, loading: None };
				self.put_current(empty);
			}
			return;
		}
		self.docs.remove(self.cur);
		self.cur = self.cur.min(self.docs.len() - 1);
		if let Some(d) = self.docs[self.cur].take() {
			self.put_current(d);       // the buffer that was closed is dropped with the fields it replaces
		}
		self.announce_buffer();
	}

	// :wa, stops at the first buffer that cannot be written (and stays on it)
	fn write_all(&mut self) -> bool {
		let start = self.cur;
		for i in 0..self.docs.len() {
			if !self.doc_dirty(i) {
				continue;
			}
			self.switch_to(i);
			if !self.write("") {
				return false;
			}
		}
		self.switch_to(start);
		true
	}

		// :set autosave [seconds] / :set swap [seconds]: the number is optional and must be within `range`
		fn set_interval(&mut self, name: &str, value: &str, default: u64, range: (u64, u64)) {
			let value = value.trim();
			let secs = if value.is_empty() { Some(default) } else { value.parse::<u64>().ok().filter(|s| (range.0..=range.1).contains(s)) };
			match (secs, name) {
				(Some(s), "autosave") => self.autosave = Some(s),
				(Some(s), _) => self.swap = Some(s),
				(None, _) => self.error_log(Error::BadInterval { name: name.to_owned(), lo: range.0, hi: range.1 }),
			}
		}
	
		// ---------------------------------------------------------------- autosave and swap files
		// A swap file is a copy of a buffer's unsaved text in <config>/swap, named after the file and this process.
		// It is deleted when the buffer is saved or thrown away, so one that is still there after a start is
		// what a crash left behind. Large (memory-mapped) files get neither a swap file nor autosave.
		//  two Jot windows at once see each other's swap files as crash leftovers (:recover! would delete
		// them); a swap write that is still running on its thread can bring back a file that was just deleted.
	
		fn swap_path(&self, name: &str, id: egui::Id) -> PathBuf {
			let key = if name == NO_NAME {
				format!("noname-{:016x}", id.value())
			} else {
				let mut h = std::collections::hash_map::DefaultHasher::new();
				path_key(Path::new(name)).hash(&mut h);
				format!("{:016x}", h.finish())
			};
			self.config_dir.join("swap").join(format!("{key}.{}.{SWAP_EXT}", std::process::id()))
		}
	
		// write the current buffer's text to its swap file
		fn write_swap(&mut self) {
			self.swap_stale = false;
			self.last_swap = Instant::now();
			if self.swap.is_none() || self.ed.buf.large() {
				return;
			}
			let path = self.swap_path(&self.filename, self.edit_id);
			let mut data = format!("{SWAP_MAGIC}\n{}\n", self.filename).into_bytes();
			data.extend_from_slice(self.ed.buf.slice_string(0, self.ed.buf.len_chars()).as_bytes());
			let write = move || {
				if let Some(dir) = path.parent() {
					let _ = fs::create_dir_all(dir);
				}
				let _ = fs::write(&path, data);   // best effort: a swap file is a convenience
			};
			if self.ed.buf.len_bytes() < SWAP_SYNC_MAX { write() } else { std::thread::spawn(write); }
		}
	
		// the current buffer is saved or thrown away: its swap file is no longer needed
		fn drop_swap(&mut self) {
			let _ = fs::remove_file(self.swap_path(&self.filename, self.edit_id));
			self.swap_stale = false;
		}
	
		// :w-like save of the current buffer for autosave; false when it could not be written
		fn autosave_now(&mut self) {
			// only a file that is already on disk: `:e newname` and typing must not make the file by itself (:w does)
			if self.autosave.is_none() || !self.dirty || self.filename == NO_NAME || self.ed.buf.large() || !Path::new(&self.filename).is_file() {
				return;
			}
			if self.write("") {
				self.message_log(Message::Autosaved(file_name_of(Path::new(&self.filename))));
			} else {
				self.autosave = None;       // do not fail again every few seconds
				self.cmd.push_str(" (autosave is off now)");
			}
		}
	
		// called every frame: the timers for swap files and autosave
		fn tick_saves(&mut self, ctx: &egui::Context) {
			let now = Instant::now();
			if !self.swap_stale {
				self.last_swap = now;
			}
			if !self.dirty {
				self.last_auto = now;
			}
			if self.dirty && (self.swap.is_some() || self.autosave.is_some()) {
				ctx.request_repaint_after(Duration::from_secs(1));   // wake up to check the timers
			}
			if let Some(secs) = self.swap {
				if self.swap_stale && now.duration_since(self.last_swap).as_secs() >= secs {
					self.write_swap();
				}
			}
			if let Some(secs) = self.autosave {
				// not while a command is being typed: the message would replace it
				if self.mode == Mode::Edit && self.dirty && now.duration_since(self.last_auto).as_secs() >= secs {
					self.last_auto = now;
					self.autosave_now();
				}
			}
		}
	
		// the swap files a crash left behind: (path of the swap file, path of the file it belongs to, text)
		fn leftover_swaps(&self) -> Vec<(PathBuf, String, String)> {
			let Ok(entries) = fs::read_dir(self.config_dir.join("swap")) else { return Vec::new() };
			let mut found: Vec<(std::time::SystemTime, PathBuf, String, String)> = Vec::new();
			for e in entries.flatten() {
				let p = e.path();
				if p.extension().is_none_or(|x| x != SWAP_EXT) {
					continue;
				}
				let Ok(bytes) = fs::read(&p) else { continue };
				let text = String::from_utf8_lossy(&bytes).into_owned();
				let mut parts = text.splitn(3, '\n');
				if parts.next() != Some(SWAP_MAGIC) {
					continue;
				}
				let (Some(name), Some(body)) = (parts.next(), parts.next()) else { continue };
				let when = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
				found.push((when, p.clone(), name.to_owned(), body.to_owned()));
			}
			found.sort_by(|a, b| b.0.cmp(&a.0));      // newest first
			found.into_iter().map(|(_, p, n, b)| (p, n, b)).collect()
		}
	
		// at the start: tell the user when there is something to recover
		fn check_swaps(&mut self) {
			let n = self.leftover_swaps().len();
			if n > 0 {
				self.message_log(Message::Recoverable(n));
			}
		}
	
		// :recover opens every recovery file as a modified buffer (save it with :w, or :bd! to throw it away);
		// :recover! deletes them all
		fn recover(&mut self, discard: bool) {
			let swaps = self.leftover_swaps();
			if discard {
				for (p, _, _) in &swaps {
					let _ = fs::remove_file(p);
				}
				return self.message_log(Message::RecoveryDiscarded(swaps.len()));
			}
			if swaps.is_empty() {
				return self.message_log(Message::RecoveryDiscarded(0));
			}
			for (p, name, text) in &swaps {
				let mut ed = Editor::new();
				ed.load(Buffer::from_text(text));
				let pristine = self.filename == NO_NAME && !self.dirty && self.ed.buf.len_chars() == 0;
				if pristine {
					self.ed = ed;
					self.filename = name.clone();
					self.dirty = true;
				} else {
					self.add_doc(Doc { ed, id: egui::Id::unique("edit_area"), filename: name.clone(), dirty: true, loading: None });
				}
				self.write_swap();                       // the recovered text is under this session's protection first,
				if self.swap_path(&self.filename, self.edit_id) != *p {
					let _ = fs::remove_file(p);          // then the old file can go
				}
			}
			let n = swaps.len();
			self.cmd = format!("{n} buffer{} recovered, not saved yet", if n == 1 { "" } else { "s" });
		}
	
	
	// :tutor / :help: the playground text in an unnamed buffer (the empty one you start with is filled)
	//  no topics (:help set); the index at the top of the text is the table of contents
	fn tutor(&mut self) {
		self.cancel_search();
		if let Some(i) = (0..self.docs.len()).find(|&i| self.doc_path(i) == TUTOR_NAME) {
			self.switch_to(i);                   // already open: go to it
		} else {
			let mut ed = Editor::new();
			ed.load(Buffer::from_text(TUTOR));
			if self.filename == NO_NAME && !self.dirty && self.ed.buf.len_chars() == 0 {
				self.ed = ed;
				self.filename = TUTOR_NAME.to_owned();
				self.swap_stale = false;
			} else {
				self.add_doc(Doc { ed, id: egui::Id::unique("edit_area"), filename: TUTOR_NAME.to_owned(), dirty: false, loading: None });
			}
		}
		self.cmd = "tutor: the index is at the top, you can try everything, it cannot be saved".to_owned();
	}

	// Files handed over by a Jot that was started later: a buffer each, and this window comes to the front.
	fn open_incoming(&mut self, ui: &egui::Ui) {
		let Some(rx) = &self.inbox else { return };
		let batches: Vec<Vec<String>> = rx.try_iter().collect();
		if batches.is_empty() {
			return;
		}
		for file in batches.concat() {
			self.edit(&file, false);
		}
		ui.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
		ui.send_viewport_cmd(egui::ViewportCommand::Focus);   //  Windows may only flash the taskbar button instead
	}

	// :e file opens the file in a buffer of its own (or goes to the buffer that has it);
	// :e reloads the current file, and :e! throws its changes away
	fn edit(&mut self, arg: &str, force: bool) {
		let arg = arg.trim();
		let reload = arg.is_empty();
		if reload && self.filename == TUTOR_NAME {       // back to the text as it was written
			self.ed.load(Buffer::from_text(TUTOR));
			return;
		}

		if reload && self.shell_job.is_none() && self.output_index() == Some(self.cur) && !self.last_shell.is_empty() {
			let cmd = self.last_shell.clone();      // :e in the output buffer runs the command again
			return self.shell_cmd(&cmd, false);
		}

		// No argument: reload the current file. No argument and no name: error.
		let target: String = if !reload {
			arg.to_owned()
		} else if self.filename != NO_NAME {
			self.filename.clone()
		} else {
			self.error_log(Error::NoFileName);
			return;
		};

		// Don't throw away unsaved work unless the user said e!
		if reload && self.dirty && !force {
			self.message_log(Message::UnsavedProgress);
			return;
		}

		let full = simplify(&self.resolve(&target));

		if target.ends_with(['/', '\\']) || full.is_dir() {
			let cmd = if force { "e!" } else { "e" };
			self.error_log(Error::WrongArgument { arg: target, cmd: cmd.to_owned() });
			return;
		}

		let path = full.to_string_lossy().replace('\\', "/");

		if !reload {
			let key = path_key(&full);
			if let Some(i) = (0..self.docs.len()).find(|&i| path_key(Path::new(&self.doc_path(i))) == key) {
				self.switch_to(i);
				return self.announce_buffer();
			}
		}

		let (buf, new_file) = match Buffer::open(&full) {
			Ok(b) => (b, false),
			Err(e) if e.kind() == io::ErrorKind::NotFound => (Buffer::new(), true),
			Err(e) => {
				// includes "stream did not contain valid UTF-8" for binary files
				self.error_log(Error::FileSystemError(e.to_string()));
				return;
			}
		};

		let lines = buf.text_lines();
		let bytes = buf.len_bytes();

		self.cancel_search();
		// a reload, or the empty unnamed buffer you start with, is filled; anything else gets a buffer of its own
		let pristine = self.filename == NO_NAME && !self.dirty && self.ed.buf.len_chars() == 0;
		if reload || pristine {
			self.ed.load(buf);
			self.filename = path.clone();
			self.dirty = false;
			self.drop_swap();
		} else {
			let mut ed = Editor::new();
			ed.load(buf);
			self.add_doc(Doc { ed, id: egui::Id::unique("edit_area"), filename: path.clone(), dirty: false, loading: None });
		}

		self.loading = None;
		if self.ed.buf.large() {
			self.message_log(Message::OpenedLarge { path, bytes });
			self.loading = Some(self.cmd.clone());
		} else if new_file {
			self.message_log(Message::NewFile(path));
		} else {
			self.message_log(Message::Opened { path, lines, bytes });
		}
	}


	fn write(&mut self, arg: &str) -> bool {
		if self.filename == TUTOR_NAME {
			self.error_log(Error::TutorNotSaved);
			return false;
		}
		let arg = arg.trim();
		let unnamed = self.filename == NO_NAME;

		// No argument: use the current file name. No argument and no name: error.
		let target: String = if !arg.is_empty() {
			arg.to_owned()
		} else if !unnamed {
			self.filename.clone()
		} else {
			self.error_log(Error::NoFileName);
			return false;
		};

		// A trailing slash means "folder", and PathBuf would hide that, so check the raw text.
		if target.ends_with(['/', '\\']) {
			self.error_log(Error::WrongArgument { arg: target, cmd: "w".to_owned() });
			return false;
		}

		// expand ~, fix Windows drives, make relative paths relative to work_dir
		let full = simplify(&self.resolve(&target));

		if full.file_name().is_none() || full.is_dir() {
			self.error_log(Error::WrongArgument { arg: target, cmd: "w".to_owned() });
			return false;
		}

		// Are we saving the buffer's own file? Decide before anything changes.
		let same_file = !unnamed
			&& path_key(&full) == path_key(&simplify(&self.resolve(&self.filename)));

		self.cancel_search();   // it holds the file open, and Windows cannot replace an open file
		if let Err(e) = self.ed.buf.save(&full) {
			if e.kind() == io::ErrorKind::NotFound {
				let parent = full.parent().map(|p| p.display().to_string()).unwrap_or_default();
				self.error_log(Error::NoSuchFile(parent));
			} else {
				self.error_log(Error::FileSystemError(e.to_string()));
			}
			return false;
		}

		let path = full.to_string_lossy().replace('\\', "/");

		if unnamed || same_file {
			self.drop_swap();          // saved: the swap file (of the old name, for an unnamed buffer) is obsolete
		}

		// An unnamed buffer adopts the name; saving the buffer's own file clears dirty.
		// Saving a copy under another name changes neither.
		if unnamed {
			self.filename = path.clone();
			self.dirty = false;
		} else if same_file {
			self.dirty = false;
		}

		if same_file {
			self.lsp_flush();            // the server must have the edits before it hears of the save
			self.lsp.saved(&self.filename, &self.ed.buf);
		}

		self.message_log(Message::Written {
			path,
			lines: self.ed.buf.text_lines(),
			bytes: self.ed.buf.len_bytes(),
		});
		true
	}
	
	fn compile_search(&self, pat: &str) -> Result<regex::Regex, regex::Error> {
		// smartcase: a pattern containing a capital letter is case sensitive
		let has_upper = pat.chars().any(|c| c.is_uppercase());
		let insensitive = self.ignore_case && !(self.smart_case && has_upper);
		regex::RegexBuilder::new(pat)
			.case_insensitive(insensitive)
			.multi_line(true)                 // ^ and $ match at every line, like in Vim
			.build()
	}

	// Which regex to paint right now, if any.
	fn highlight_regex(&self) -> Option<&regex::Regex> {
		if self.mode == Mode::Command {
			if let Some(re) = &self.preview_re {
				return Some(re);                  // live preview while typing /pattern
			}
		}
		if self.hl_search && !self.hl_off { self.search_re.as_ref() } else { None }
	}

	// :s/pattern/replacement/[gi] on the caret's line, :%s/... on the whole file. One undo step.
	//  the replacement is regex-crate syntax ($1, ${name}, $$), not Vim's \1 and &; no `c` flag;
	// :%s is refused on large files (it would build the whole file as one String).
	fn substitute_cmd(&mut self, whole: bool, arg: &str) {
		let Some((pat, rep, flags)) = parse_substitute(arg) else {
			return self.error_log(Error::SubstituteUsage);
		};
		if let Some(f) = flags.chars().find(|c| !matches!(c, 'g' | 'i')) {
			return self.error_log(Error::BadPattern(format!("unknown flag '{f}'")));
		}
		let pat = if pat.is_empty() { self.search_pat.clone() } else { pat };
		if pat.is_empty() {
			return self.error_log(Error::NoPreviousPattern);
		}
		if whole && self.ed.buf.large() {
			return self.error_log(Error::ReplaceLarge);
		}
		let src = if flags.contains('i') { format!("(?i){pat}") } else { pat.clone() };
		let re = match self.compile_search(&src) {
			Ok(re) => re,
			Err(e) => return self.error_log(bad_pattern(&e)),
		};
		self.cancel_search();   // its positions belong to the old text
		let global = flags.contains('g');
		match self.ed.edit_lines(whole, |t| substitute(t, &re, &rep, global)) {
			None => self.error_log(Error::NotEditable),
			Some(0) => self.error_log(Error::PatternNotFound(pat)),
			Some(n) => {
				self.dirty = true;
				self.swap_stale = true;
				self.message_log(Message::Substituted(n));
			}
		}
	}

	// /pattern and ?pattern. An empty pattern reuses the last one.
	fn search(&mut self, pat: &str, forward: bool) {
		let pat = if pat.is_empty() { self.search_pat.clone() } else { pat.to_owned() };
		if pat.is_empty() {
			self.error_log(Error::NoPreviousPattern);
			return;
		}
		let re = match self.compile_search(&pat) {
			Ok(re) => re,
			Err(e) => {
				self.error_log(bad_pattern(&e));
				return;
			}
		};
		self.search_pat = pat;
		self.search_re = Some(re);
		self.search_fwd = forward;
		self.hl_off = false;
		self.jump_to_match(forward);
	}

	// n (same direction) and N (opposite direction)
	fn search_again(&mut self, same_direction: bool) {
		if self.search_re.is_none() {
			self.error_log(Error::NoPreviousPattern);
			return;
		}
		self.hl_off = false;
		let forward = if same_direction { self.search_fwd } else { !self.search_fwd };
		self.jump_to_match(forward);
	}

	fn jump_to_match(&mut self, forward: bool) {
		let Some(re) = self.search_re.clone() else { return; };   // cloning a Regex is cheap
		self.cancel_search();
		// a large file is searched on another thread, on a frozen copy of the document
		if let Some(snap) = self.ed.buf.snapshot() {
			let (tx, rx) = mpsc::channel();
			let stop = Arc::new(AtomicBool::new(false));
			let (caret, stop2) = (self.ed.caret, stop.clone());
			std::thread::spawn(move || {
				let _ = tx.send(snap.find_until(&re, caret, forward, &stop2));
			});
			self.search_job = Some(SearchJob { rx, stop, forward });
			let prefix = if self.search_fwd { '/' } else { '?' };
			self.cmd = format!("{prefix}{} (searching, Esc cancels)", self.search_pat);
			return;
		}
		let found = self.ed.buf.find(&re, self.ed.caret, forward);
		self.finish_search(found, forward);
	}

	// ---------------------------------------------------------------- language servers

	// the editor of a file, wherever it is (the one on screen, or parked)
	fn editor_for(&mut self, path: &str) -> Option<&mut Editor> {
		let k = lsp::key(path);
		if lsp::key(&self.filename) == k {
			return Some(&mut self.ed);
		}
		self.docs.iter_mut().flatten().find(|d| lsp::key(&d.filename) == k).map(|d| &mut d.ed)
	}

	fn clear_diagnostics(&mut self) {
		self.ed.diagnostics.clear();
		for d in self.docs.iter_mut().flatten() {
			d.ed.diagnostics.clear();
		}
	}

	// Tell the servers what the buffers hold now (see Lsp::sync). Every frame, and before anything that asks a server.
	fn lsp_flush(&mut self) {
		let named = |n: &str| n != NO_NAME && n != TUTOR_NAME && !n.is_empty();
		let mut files: Vec<(String, &mut Buffer)> = Vec::new();
		if named(&self.filename) {
			files.push((self.filename.clone(), &mut self.ed.buf));
		}
		for d in self.docs.iter_mut().flatten().filter(|d| named(&d.filename)) {
			files.push((d.filename.clone(), &mut d.ed.buf));
		}
		self.lsp.sync(self.lsp_on, &mut files);
	}

	fn poll_lsp(&mut self, ctx: &egui::Context) {
		self.lsp.set_ctx(ctx);
		self.lsp_flush();                 // so a diagnostic for an older text is recognized as one
		let events = self.lsp.poll();
		self.lsp_flush();                 // an answer to initialize lets the files open at once
		for ev in events {
			self.lsp_event(ev);
		}
	}

	fn lsp_event(&mut self, ev: lsp::Event) {
		use lsp::Event;
		match ev {
			Event::Diagnostics { path, list } => {
				let Some(ed) = self.editor_for(&path) else { return };
				let buf = &ed.buf;
				let mut out: Vec<editor::Diag> = list.iter().filter(|d| d.line < buf.len_lines()).map(|d| {
					let from = buf.col_from_lsp(d.line, d.col0);
					let to = if d.end_line == d.line { buf.col_from_lsp(d.line, d.col1).max(from) } else { usize::MAX };
					editor::Diag { line: d.line, from, to, severity: d.severity, message: d.message.clone() }
				}).collect();
				out.sort_by_key(|d| (d.line, d.from));
				out.truncate(MAX_DIAGNOSTICS);      //  the first ones only, a server with 50000 of them is not helped by more
				ed.diagnostics = out;
			}
			Event::Definition(locs) => {
				let l = &locs[0];
				if lsp::key(&self.filename) != lsp::key(&l.path) {
					self.edit(&l.path, false);
					if lsp::key(&self.filename) != lsp::key(&l.path) {
						return;                       // it could not be opened: edit() said why
					}
				}
				let idx = self.ed.buf.idx_from_lsp(l.line, l.col);
				self.ed.jump_to(idx);
				self.set_mode(Mode::Edit);
				if locs.len() > 1 {
					self.cmd = format!("{} definitions, this is the first", locs.len());
				}
			}
			Event::Hover { text, full } => {
				if full {
					if self.shell_job.is_some() {
						return self.error_log(Error::ShellBusy);
					}
					self.open_output(":hover");
					self.ed.append(&format!("{}\n", text.trim_end()));
				} else {
					let one: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("```")).collect();
					self.cmd = one.join(" ").chars().take(300).collect();
				}
			}
			Event::Format { path, version, edits } => {
				self.lsp_flush();
				if self.lsp.doc_version(&path) != Some(version) || lsp::key(&self.filename) != lsp::key(&path) {
					self.cmd = "E: lsp: the text changed while the server formatted it, its answer was dropped".to_owned();
					return;
				}
				let list: Vec<(usize, usize, String)> = edits.iter().map(|e| {
					let b = &self.ed.buf;
					(b.idx_from_lsp(e.start.0, e.start.1), b.idx_from_lsp(e.end.0, e.end.1), e.text.clone())
				}).collect();
				if self.ed.apply_edits(list) {
					self.cancel_search();
					self.dirty = true;
					self.swap_stale = true;
					self.cmd = "formatted".to_owned();
				} else {
					self.cmd = "nothing to format".to_owned();
				}
			}
			Event::Completion { seq, items } => {
				let Some((id, start, manual)) = self.comp_for.filter(|_| seq == self.comp_seq) else { return };
				self.comp_for = None;
				if id != self.edit_id || self.mode != Mode::Edit {
					return;
				}
				let n = items.len();
				let items = items.into_iter().map(|i| editor::CompItem { label: i.label, insert: i.insert, filter: i.filter, kind: comp_kind(i.kind), snippet: i.snippet }).collect();
				if !self.ed.open_completion(items, start) && manual {
					self.cmd = if n == 0 {
						"no completions: the server sent none for this place (still loading the project? try again in a moment)".to_owned()
					} else {
						format!("no completions: the server sent {n}, none match what is typed")
					};
				}
			}
			Event::Message(m) => self.cmd = m,
			Event::Died(why) => {
				self.clear_diagnostics();
				self.error_log(Error::Lsp(why));
			}
		}
	}

	// Ask for the completion list of the word at the caret (after two letters, a dot, ::, or Ctrl+Space). The answer comes
	// in a later frame; a list for a word that is no longer there is dropped (Event::Completion).
	fn lsp_complete(&mut self, manual: bool) {
		if !self.lsp_on {
			return;
		}
		self.lsp_flush();
		let start = self.ed.word_start();
		let pos = self.ed.buf.lsp_position(self.ed.caret);
		let seq = self.comp_seq + 1;
		match self.lsp.request(lsp::Req::Completion { seq }, &self.filename, pos) {
			Ok(()) => {
				self.comp_seq = seq;
				self.comp_for = Some((self.edit_id, start, manual));
			}
			Err(e) if manual => self.error_log(Error::Lsp(e)),
			Err(_) => {}          // typing in a file that has no server is not an error
		}
	}

	// :def, :hover, :hover!, :fmt: the answer comes in a later frame
	fn lsp_ask(&mut self, req: lsp::Req) {
		if !self.lsp_on {
			return self.error_log(Error::Lsp("it is off (set lsp)".to_owned()));
		}
		if matches!(req, lsp::Req::Format) && (self.ed.readonly || self.ed.buf.read_only()) {
			return self.error_log(Error::NotEditable);
		}
		self.lsp_flush();
		let pos = self.ed.buf.lsp_position(self.ed.caret);
		match self.lsp.request(req, &self.filename, pos) {
			Ok(()) => self.cmd = "waiting for the language server...".to_owned(),
			Err(e) => self.error_log(Error::Lsp(e)),
		}
	}

	// :diag: the problems of this file as a list in the output buffer
	fn diag_list(&mut self) {
		let name = self.doc_name(self.cur);
		let lines: Vec<String> = self.ed.diagnostics.iter().map(|d| {
			let kind = ["E", "W", "I", "H"][(d.severity as usize).clamp(1, 4) - 1];
			format!("{name}:{}:{}: {kind} {}", d.line + 1, d.from + 1, d.message.split_whitespace().collect::<Vec<_>>().join(" "))
		}).collect();
		if lines.is_empty() {
			self.cmd = "no diagnostics".to_owned();
		} else if self.shell_job.is_some() {
			self.error_log(Error::ShellBusy);
		} else {
			self.open_output(":diag");
			self.ed.append(&format!("{}\n", lines.join("\n")));
		}
	}

	fn diag_step(&mut self, forward: bool) {
		self.cmd = self.ed.goto_diagnostic(forward).unwrap_or_else(|| "no diagnostics".to_owned());
	}

	// :lsp [status|restart|reload]
	fn lsp_cmd(&mut self, arg: &str) {
		match arg.trim() {
			"" | "status" => self.cmd = if self.lsp_on { self.lsp.status(&self.filename) } else { "off (set lsp)".to_owned() },
			"restart" => {
				self.lsp.restart();
				self.clear_diagnostics();
				self.cmd = "language servers stopped, they start again when a file needs one".to_owned();
			}
			"reload" => {
				let n = self.lsp.load(&self.config_dir);
				self.clear_diagnostics();
				self.cmd = format!("{n} language server{} in {}", if n == 1 { "" } else { "s" }, lsp::SERVERS_FILE);
			}
			other => self.error_log(Error::WrongArgument { arg: other.to_owned(), cmd: "lsp".to_owned() }),
		}
	}

	// ---------------------------------------------------------------- commands (:! and :r !)

	// The buffer that shows the output, as long as it is still unnamed (saved with :w <name> it is an ordinary file).
	fn output_index(&self) -> Option<usize> {
		let id = self.output_id?;
		(0..self.docs.len()).find(|&i| self.doc_id(i) == id && self.doc_path(i) == NO_NAME)
	}

	// the editor of the output buffer, wherever it is (the one on screen, or parked)
	fn output_ed(&mut self) -> Option<&mut Editor> {
		let i = self.output_index()?;
		if i == self.cur { Some(&mut self.ed) } else { self.docs[i].as_mut().map(|d| &mut d.ed) }
	}

	// show the output buffer, empty, with the command on its first line
	fn open_output(&mut self, cmd: &str) {
		match self.output_index() {
			Some(i) => self.switch_to(i),
			None => {
				// the empty unnamed buffer you start with is used, otherwise a buffer of its own
				if !(self.filename == NO_NAME && !self.dirty && self.ed.buf.len_chars() == 0) {
					self.add_doc(Doc { ed: Editor::new(), id: egui::Id::unique("edit_area"), filename: NO_NAME.to_owned(), dirty: false, loading: None });
				}
				self.output_id = Some(self.edit_id);
			}
		}
		self.cancel_search();
		self.ed.load(Buffer::new());
		self.ed.readonly = true;
		self.ed.append(&format!("$ {cmd}\n"));
		self.dirty = false;
		self.swap_stale = false;
	}

	// `insert`: `:r !cmd`, the output goes below the caret's line when the command ends. Otherwise it fills the
	// [Output] buffer as it arrives.
	//  a command that starts others and exits leaves them running (Esc does not reach them), and one that
	// waits for input gets none (stdin is closed). A job object (Windows) or a process group (Unix) would fix the first.
	fn shell_cmd(&mut self, cmd: &str, insert: bool) {
		if !self.source_stack.is_empty() {
			return self.error_log(Error::ShellInSource);   // a sourced file could be someone else's
		}
		if self.shell_job.is_some() {
			return self.error_log(Error::ShellBusy);
		}
		let cmd = if cmd == "!" { self.last_shell.clone() } else { cmd.to_owned() };
		if cmd.is_empty() {
			return self.error_log(Error::ShellUsage);
		}
		if insert && (self.ed.buf.read_only() || self.ed.readonly) {
			return;
		}
		let mut c = Command::new(if cfg!(windows) { "cmd" } else { "sh" });
		#[cfg(windows)]
		{
			use std::os::windows::process::CommandExt;
			c.arg("/C").raw_arg(format!("({cmd}) 2>&1")).creation_flags(0x0800_0000);   // no console window
		}
		#[cfg(not(windows))]
		c.arg("-c").arg(format!("exec 2>&1; {cmd}"));      // errors come in the same stream, in order
		c.current_dir(&self.work_dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
		let mut child = match c.spawn() {
			Ok(ch) => ch,
			Err(e) => return self.error_log(Error::ShellFailed(e.to_string())),
		};
		let mut out = child.stdout.take().expect("stdout was piped");
		let child = Arc::new(Mutex::new(child));
		let (tx, rx) = mpsc::channel();
		let c2 = child.clone();
		std::thread::spawn(move || {
			let (mut buf, mut pending, mut total) = ([0u8; 8192], Vec::new(), 0u64);
			let mut cut = false;
			loop {
				let n = match out.read(&mut buf) {
					Ok(0) | Err(_) => break,
					Ok(n) => n,
				};
				let n = n.min((SHELL_MAX - total) as usize);
				total += n as u64;
				pending.extend_from_slice(&buf[..n]);
				let text = take_text(&mut pending, false);
				if !text.is_empty() && tx.send(ShellMsg::Out(text)).is_err() {
					return;                    // nobody is listening any more (Esc, or the buffer was closed)
				}
				if total >= SHELL_MAX {
					cut = true;
					let _ = c2.lock().unwrap().kill();
					break;
				}
			}
			let text = take_text(&mut pending, true);
			if !text.is_empty() {
				let _ = tx.send(ShellMsg::Out(text));
			}
			let code = c2.lock().unwrap().wait().ok().and_then(|s| s.code());
			let _ = tx.send(ShellMsg::Done { code, cut });
		});
		self.last_shell = cmd.clone();
		self.cmd = format!("!{cmd} (running, Esc stops)");
		if !insert {
			self.open_output(&cmd);
		}
		self.shell_job = Some(ShellJob { rx, child, cmd, insert_into: insert.then_some(self.edit_id), collected: String::new() });
	}

	fn cancel_shell(&mut self) {
		if let Some(job) = self.shell_job.take() {
			let _ = job.child.lock().unwrap().kill();   // its thread ends when the pipe closes or its next send fails
			if job.insert_into.is_none() {
				if let Some(e) = self.output_ed() {
					e.append("[stopped]\n");
				}
			}
		}
	}

	// take what arrived from a running command (called every frame)
	fn poll_shell(&mut self, ctx: &egui::Context) {
		let Some(job) = &mut self.shell_job else { return };
		let mut text = String::new();
		let mut done = None;
		loop {
			match job.rx.try_recv() {
				Ok(ShellMsg::Out(t)) => text += &t,
				Ok(ShellMsg::Done { code, cut }) => {
					done = Some((code, cut));
					break;
				}
				Err(mpsc::TryRecvError::Empty) => break,
				Err(mpsc::TryRecvError::Disconnected) => {
					done = Some((None, false));
					break;
				}
			}
		}
		let into = job.insert_into;
		if into.is_some() {
			job.collected += &text;
		}
		if done.is_none() {
			ctx.request_repaint_after(Duration::from_millis(50));
		}
		if into.is_none() {
			if self.output_index().is_none() {
				return self.cancel_shell();        // the output buffer was closed: nothing to show it in
			}
			if !text.is_empty() {
				if let Some(e) = self.output_ed() {
					e.append(&text);
				}
			}
		}
		if let Some((code, cut)) = done {
			let job = self.shell_job.take().expect("checked above");
			self.finish_shell(job, code, cut);
		}
	}

	fn finish_shell(&mut self, job: ShellJob, code: Option<i32>, cut: bool) {
		let mut notes = String::new();
		match code {
			Some(0) => {}
			Some(c) => notes += &format!("[exit code {c}]\n"),
			None => notes += "[ended without an exit code]\n",
		}
		if cut {
			notes += &format!("[output cut at {} MB]\n", SHELL_MAX >> 20);
		}
		let failed = if notes.is_empty() { "" } else { " (it failed)" };
		if let Some(id) = job.insert_into {
			if id != self.edit_id {
				return self.error_log(Error::ShellBufferChanged);
			}
			let text = job.collected.trim_end_matches('\n');
			if !text.is_empty() {
				let line = self.ed.buf.line_col(self.ed.caret).0;
				self.ed.jump_to(self.ed.buf.line_end(line));
				self.ed.insert(&format!("\n{text}"));
			}
			self.cmd = format!("!{}: {} lines inserted{failed}", job.cmd, text.lines().count());
			return;
		}
		let Some(e) = self.output_ed() else { return };
		let n = e.buf.len_chars();
		if n > 0 && e.buf.char_before(n) != Some('\n') {
			e.append("\n");
		}
		e.append(&notes);
		let lines = e.buf.text_lines();
		self.cmd = format!("!{}: {} lines{failed}", job.cmd, lines);
	}

	// stop a running background search (the document is about to change, or the user asked)
	fn cancel_search(&mut self) {
		if let Some(job) = self.search_job.take() {
			job.stop.store(true, Ordering::Relaxed);
		}
	}

	// pick up the result of a background search, if it is ready
	fn poll_search(&mut self, ctx: &egui::Context) {
		let Some(job) = &self.search_job else { return; };
		let forward = job.forward;
		match job.rx.try_recv() {
			Ok(found) => {
				self.search_job = None;
				self.finish_search(found, forward);
			}
			Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(50)),
			Err(mpsc::TryRecvError::Disconnected) => self.search_job = None,
		}
	}

	fn finish_search(&mut self, found: Option<(usize, usize, bool)>, forward: bool) {
		match found {
			None => self.error_log(Error::PatternNotFound(self.search_pat.clone())),
			Some((start, _end, wrapped)) => {
				self.ed.jump_to(start);
				if wrapped {
					self.message_log(Message::SearchWrapped(forward));
				} else {
					let prefix = if self.search_fwd { '/' } else { '?' };
					self.cmd = format!("{prefix}{}", self.search_pat);
				}
			}
		}
	}

	fn change_dir(&mut self, arg : &str) {
		let arg = arg.trim();
		let target = if arg.is_empty() { self.home_dir.clone() } else { arg.to_owned() };
		if let Some(dir) = self.resolve_dir(&target, "cd") {
			self.work_dir = dir;
		}
	}
	
	fn run(&mut self, line : &str){
		// /pattern searches forward, ?pattern backward
		if let Some(pat) = line.strip_prefix('/') {
			self.set_mode(Mode::Edit);
			self.search(pat, true);
			return;
		}
		if let Some(pat) = line.strip_prefix('?') {
			self.set_mode(Mode::Edit);
			self.search(pat, false);
			return;
		}

		let Some(rest) = line.strip_prefix(':') else {
			self.error_log(Error::NotACommand);
			return;
		};
		
		let rest = rest.trim();
		let (name, arg) = rest.split_once(' ').unwrap_or((rest, ""));
		self.set_mode(Mode::Edit);

		if let Some(shell) = rest.strip_prefix('!') {
			return self.shell_cmd(shell.trim(), false);
		}

		// :s/a/b/ and :%s/a/b/ (the pattern may hold spaces, so this looks at all of `rest`)
		let sub = rest.strip_prefix("%s").map(|r| (true, r)).or_else(|| rest.strip_prefix('s').map(|r| (false, r)));
		if let Some((whole, r)) = sub.filter(|(_, r)| r.chars().next().is_some_and(|c| !c.is_alphanumeric() && !c.is_whitespace())) {
			return self.substitute_cmd(whole, r);
		}
		// :42 jumps to line 42, :+3 / :-3 move from the caret's line, :$ goes to the last line
		match parse_jump(name) {
			Some(Jump::Line(n)) => return self.ed.goto_line(n),
			Some(Jump::By(d)) => return self.ed.goto_relative(d),
			None => {}
		}
		if name == "$" {
			return self.ed.goto_line(usize::MAX);
		}
		
		match name {
			"pwd" => self.message_log(Message::WorkDir),
			"def" | "definition" | "gd" => self.lsp_ask(lsp::Req::Definition),
			"hover" => self.lsp_ask(lsp::Req::Hover { full: false }),
			"hover!" => self.lsp_ask(lsp::Req::Hover { full: true }),
			"fmt" | "format" => self.lsp_ask(lsp::Req::Format),
			"diag" => self.diag_list(),
			"dn" => self.diag_step(true),
			"dp" => self.diag_step(false),
			"lsp" => self.lsp_cmd(arg),
			"complete" => self.ed.comp_request = Some(true),
			"match" => if !self.ed.jump_to_partner() { self.error_log(Error::NoMatch) },
			"set" => self.set(arg),
			"tutor" | "help" => self.tutor(),
			"syntax" => self.syntax_cmd(arg),
			"r" => match arg.trim().strip_prefix('!') {
				Some(cmd) => self.shell_cmd(cmd.trim(), true),
				None => self.error_log(Error::ShellUsage),
			},
			"map" => self.map_cmd(arg),
			"unmap" => match parse_key(arg.trim()) {
				Some(k) => self.keymap.retain(|m| m.0 != k),
				None => self.error_log(Error::BadKey(arg.trim().to_owned())),
			},
			"mapclear" => self.keymap.clear(),
			"color" => self.color(arg),
			"source" => {
				if arg.trim().is_empty() {
					self.error_log(Error::SourceUsage);
				} else {
					let path = self.resolve_for_source(arg.trim());
					self.source(&path);
				}
			}
			"w" => {self.write(arg);},
			"wq" if self.output_index() == Some(self.cur) => self.close_buffer(true, true),   // nothing to write: it just closes
			"wq" => { if self.write(arg) { self.close_buffer(false, true); } },
			"wa" => { self.write_all(); },
			"wqa" | "xa" => { if self.write_all() { self.close = true; } },
			"qa" | "qa!" => {
				if name == "qa!" || !self.any_dirty() {
					for i in 0..self.docs.len() {      // thrown away on purpose: no recovery files either
						let id = if i == self.cur { self.edit_id } else { self.docs[i].as_ref().map_or(self.edit_id, |d| d.id) };
						let _ = fs::remove_file(self.swap_path(&self.doc_path(i), id));
					}
					self.close = true;
				} else {
					self.message_log(Message::UnsavedProgress);
				}
			},
			"recover" => self.recover(false),
			"recover!" => self.recover(true),
			"ls" | "buffers" | "files" => self.show_ls = true,
			"b" | "buffer" => self.buffer_cmd(arg),
			"bn" | "bnext" => self.buffer_step(1),
			"bp" | "bprevious" | "bN" => self.buffer_step(-1),
			"bd" | "bdelete" => self.close_buffer(false, false),
			"bd!" | "bdelete!" => self.close_buffer(true, false),
			"e" => self.edit(arg, false),
			"e!" => self.edit(arg, true),
			"cd" => self.change_dir(arg),
			"noh" | "nohlsearch" => self.hl_off = true,
			"q" | "q!" => self.close_buffer(name == "q!", true),
			_ => self.error_log(Error::UnknownCommand(name.to_owned())),
		}
	}
	
////////////////////////////////////////////////////////////////
///////////////// UI DRAW //////////////////////////////////////
////////////////////////////////////////////////////////////////

	// The start screen shows when Jot starts with nothing to open. It reads <config>/splash.txt if there is one.
	//  each paragraph is centered as a block (so ASCII art keeps its shape), no colors or images inside it.
	fn start_screen(&mut self, nothing_to_open: bool) {
		self.splash = self.splash_on && nothing_to_open && self.docs.len() == 1 && self.filename == NO_NAME && self.ed.buf.len_chars() == 0;
		if let Ok(text) = fs::read_to_string(self.config_dir.join(SPLASH_FILE)) {
			self.splash_text = text;
		}
	}

	// it goes away for good with the first text, file or buffer
	fn update_splash(&mut self) {
		if self.splash && (self.ed.buf.len_chars() > 0 || self.filename != NO_NAME || self.docs.len() > 1) {
			self.splash = false;
		}
	}

	fn draw_splash(&self, ui: &egui::Ui) {
		let font = egui::FontId::monospace(self.font_px);
		let m = ui.painter().layout_no_wrap("M".to_owned(), font.clone(), self.theme.splash).size();
		let text = self.splash_text.replace("{version}", env!("CARGO_PKG_VERSION"))
									.replace("{home}", self.home_dir.as_str());

		let lines: Vec<String> = text.lines().map(|l| l.trim_end().replace('\t', "    ")).collect();
		// every paragraph (lines up to a blank one) is centered as a block, without the blanks all its lines start with, so ASCII art keeps its shape
		// and a one-line paragraph is centered by itself
		let (mut wide, mut cut) = (vec![0usize; lines.len()], vec![0usize; lines.len()]);
		let mut i = 0;
		while i < lines.len() {
			let end = lines[i..].iter().position(|l| l.is_empty()).map_or(lines.len(), |p| i + p);
			let indent = lines[i..end].iter().map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);   // blanks all its lines start with
			let w = lines[i..end].iter().map(|l| l.chars().count()).max().unwrap_or(0) - indent;
			wide[i..end].fill(w);
			cut[i..end].fill(indent);
			i = end + 1;
		}
		let area = ui.max_rect();
		let y = (area.center().y - lines.len() as f32 * m.y / 2.0).max(area.min.y);
		for (i, l) in lines.iter().enumerate() {
			let x = (area.center().x - wide[i] as f32 * m.x / 2.0).max(area.min.x);
			ui.painter().text(egui::pos2(x, y + i as f32 * m.y), egui::Align2::LEFT_TOP, &l[cut[i]..], font.clone(), self.theme.splash);
		}
	}

	fn draw_edit_area(&mut self, ui: &mut egui::Ui) {
		self.update_splash();
		let style = EditorStyle {
			background: self.theme.background,
			font: self.theme.font,
			caret: self.theme.caret,
			selection: self.theme.selection,
			search: self.theme.search,
			block_caret: self.block_caret,
			line_numbers: self.line_numbers || self.relative,
			wrap: self.wrap,
			pairs: if self.autopair { self.pairs.clone() } else { Vec::new() },
			font_px: self.font_px,
		};
		self.registry.refresh(&self.config_dir.join(LANGUAGES_DIR_NAME), false);   // packs dropped in while running show up
		let allowed = self.syntax_on && (self.syntax_only.is_empty()
			|| self.registry.name_for(&self.filename).is_some_and(|n| self.syntax_only.contains(&n.to_lowercase())));
		let grammar = if allowed { self.registry.for_path(&self.filename) } else { None };
		self.ed.set_grammar(grammar);
		self.ed.syntax_palette = self.syntax_on.then_some(self.theme.syntax);
		if let Some(e) = self.registry.errors.pop() {
			self.cmd = format!("E: syntax: {e}");
		}
		self.ed.autoindent = self.autoindent;
		self.ed.cursorline = self.cursorline.then_some(self.theme.cursorline);
		self.ed.match_color = self.matchbracket.then_some(self.theme.matchbracket);
		self.ed.diag_colors = self.lsp_on.then_some(self.theme.diag);
		self.ed.popup_colors = self.theme.popup;
		self.ed.diag_float = self.lsp_on;
		self.ed.match_pairs = self.pairs.iter().filter(|p| p.0 != p.1).copied().collect();
		self.ed.relative_range = self.relative_range;
		self.ed.relative = self.relative.then_some(self.line_numbers);   // both on = hybrid
		let focus = self.mode_changed && self.mode == Mode::Edit;
		let re = self.highlight_regex().cloned();   // cloning a Regex is cheap
		let caret = (self.ed.caret, self.ed.anchor);
		if self.ed.show(ui, self.edit_id, &style, re.as_ref(), focus) {
			self.cancel_search();   // its positions belong to the old text
			self.dirty = true;
			self.swap_stale = true;
		}
		if let Some(manual) = self.ed.comp_request.take() {
			self.lsp_complete(manual);
		}
		if (self.ed.caret, self.ed.anchor) != caret {
			self.show_ls = false;   // the :ls row stays until you do something in the text
		}
		self.update_splash();       // what was just typed ends it in this frame
		if self.splash {
			self.draw_splash(ui);
		}
	}
	
	// The tab bar: tabs on a strip in the border color. The current tab has the text box's background and is open
	// at the bottom, so it flows into the text box below it. Returns the tab that was clicked.
	//  tabs that do not fit are cut off (the current one is kept in view); :b reaches the rest.
	fn draw_tabs(&mut self, ui: &mut egui::Ui) -> Option<usize> {
		const LINE: f32 = 2.0;      // the strip's bottom edge, the same thickness as the text box's border
		const PAD: f32 = 10.0;
		const GAP: f32 = 2.0;
		let font = egui::FontId::monospace(self.status_font_px);
		let galleys: Vec<_> = (0..self.docs.len())
			.map(|i| {
				let label = format!("{}{}", if self.doc_dirty(i) { "+ " } else { "" }, self.doc_name(i));
				ui.painter().layout_no_wrap(label, font.clone(), self.theme.font)
			})
			.collect();
		let tab_h = galleys.iter().map(|g| g.size().y).fold(0.0, f32::max) + 8.0;
		let (strip, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), tab_h + LINE), egui::Sense::hover());
		let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 2.0 * PAD).collect();
		let cur_end: f32 = widths[..=self.cur].iter().sum::<f32>() + GAP * self.cur as f32;
		let mut x = strip.min.x - (cur_end - strip.width()).max(0.0);
		let mut click = None;
		let mut rects = Vec::new();
		for (i, w) in widths.iter().enumerate() {
			let r = egui::Rect::from_min_size(egui::pos2(x, strip.min.y), egui::vec2(*w, tab_h));
			x += w + GAP;
			if ui.interact(r.intersect(strip), ui.scope_id().with(("tab", i)), egui::Sense::click()).clicked() {
				click = Some(i);
			}
			rects.push(r);
		}
		let painter = ui.painter_at(strip);
		let top = egui::CornerRadius { nw: 5, ne: 5, sw: 0, se: 0 };
		let idle = self.theme.tab.unwrap_or(self.theme.cborder);
		let hover = idle.lerp_to_gamma(egui::Color32::WHITE, 0.12);
		let hovered = ui.input(|i| i.pointer.hover_pos());
		for (i, r) in rects.iter().enumerate().filter(|(i, _)| *i != self.cur) {
			let hot = hovered.is_some_and(|p| r.contains(p) && strip.contains(p));
			painter.rect_filled(*r, top, if hot { hover } else { idle });
			painter.galley(egui::pos2(r.min.x + PAD, r.center().y - galleys[i].size().y / 2.0), galleys[i].clone(), self.theme.font.gamma_multiply(0.7));
		}
		// the current tab reaches down over the strip's bottom edge and into the text box
		let r = rects[self.cur];
		painter.rect_filled(egui::Rect::from_min_max(r.min, egui::pos2(r.max.x, strip.max.y)), top, self.theme.tabselected.unwrap_or(self.theme.background));
		painter.galley(egui::pos2(r.min.x + PAD, r.center().y - galleys[self.cur].size().y / 2.0), galleys[self.cur].clone(), self.theme.font);
		click
	}

	// Vim's wildmenu: one row of candidates that takes the place of the status bar.
	// Vim's wildmenu: one row of candidates that takes the place of the status bar.
	fn draw_wildmenu(&mut self, ui: &mut egui::Ui) {
		let (hits, sel) = (self.hits.clone(), self.hit_i);
		self.draw_wild_row(ui, &hits, sel);
	}

	// the row itself: path completion candidates, or the :ls buffer list
	fn draw_wild_row(&mut self, ui: &mut egui::Ui, hits: &[String], hit_i: Option<usize>) {
		let font_id = egui::FontId::monospace(self.status_font_px);
		let gap = 12.0;
		let room = ui.available_width() - 40.0;     // leave space for the < and > markers

		let widths: Vec<f32> = hits.iter()
			.map(|h| ui.painter().layout_no_wrap(h.clone(), font_id.clone(), self.theme.font).size().x + gap)
			.collect();
		let sel = hit_i.unwrap_or(0).min(hits.len() - 1);

		// scroll so the selected candidate is always visible
		if sel < self.wild_start {
			self.wild_start = sel;
		}
		while self.wild_start < sel && widths[self.wild_start..=sel].iter().sum::<f32>() > room {
			self.wild_start += 1;
		}

		// how many candidates fit starting from wild_start
		let start = self.wild_start;
		let mut end = start;
		let mut used = 0.0;
		while end < widths.len() && (end == start || used + widths[end] <= room) {
			used += widths[end];
			end += 1;
		}

		ui.horizontal(|ui| {
			ui.spacing_mut().item_spacing.x = gap;
			if start > 0 { ui.label("<"); }
			for i in start..end {
				let mut text = egui::RichText::new(hits[i].as_str());
				if Some(i) == hit_i {
					text = text.background_color(self.theme.selection);
				}
				ui.label(text);
			}
			if end < hits.len() { ui.label(">"); }
		});
	}
	
	fn draw_status_bar(&mut self, ui: &mut egui::Ui){
		ui.style_mut().override_font_id = Some(egui::FontId::monospace(self.status_font_px));
		if self.show_ls {
			let items: Vec<String> = (0..self.docs.len())
				.map(|i| format!("{} {}{}", i + 1, if self.doc_dirty(i) { "[+] " } else { "" }, self.doc_name(i)))
				.collect();
			let cur = Some(self.cur);
			self.draw_wild_row(ui, &items, cur);
			return;
		}
		if self.mode == Mode::Command && self.show_hits && !self.hits.is_empty() {
			self.draw_wildmenu(ui);
			return;
		}
		let (line, col) = self.ed.line_col_1based();
		let (label, bg) = match self.mode {
			Mode::Edit => ("EDIT", self.theme.modeedit),
			Mode::Command => ("COMMAND", self.theme.modecommand),
		};
		// the name as it is shown: just the file name (the full path stays in self.filename)
		let mut name = self.doc_name(self.cur);
		if self.ed.readonly {
			name += " (read-only)";
		}
		if self.dirty {
			name += " [+]";
		}
		if self.docs.len() > 1 {
			name += &format!(" [{}/{}]", self.cur + 1, self.docs.len());
		}
		// problems of the language server: how many, and the one at the caret
		let (errors, warnings) = self.ed.diag_counts();
		let counts = (errors + warnings > 0).then(|| (format!("E{errors} W{warnings}"), self.theme.diag[if errors > 0 { 0 } else { 1 }]));
		let here = self.ed.diag_here().map(|d| (d.message.split_whitespace().collect::<Vec<_>>().join(" "), self.theme.diag[(d.severity as usize).clamp(1, 4) - 1]));
		let char_w = ui.painter().layout_no_wrap("M".to_owned(), egui::FontId::monospace(self.status_font_px), self.theme.font).size().x.max(1.0);
		ui.horizontal(|ui| {
			// the mode in a colored label, the name right next to it; the position at the right end
			egui::Frame::NONE.fill(bg).inner_margin(egui::Margin::symmetric(6, 1)).show(ui, |ui| {
				ui.label(egui::RichText::new(format!("{label:^7}")).color(self.theme.modefont).strong());   // padded: the same width for every mode (the font is monospace)
			});
			ui.label(name);
			if let Some((t, c)) = counts {
				ui.label(egui::RichText::new(t).color(c));
			}
			if let Some((t, c)) = here {
				// as much of the message as fits between the name and the position box, which keeps its place
				let room = ((ui.available_width() - 11.0 * char_w - 24.0) / char_w) as usize;
				if room >= 8 {
					let cut: String = if t.chars().count() > room { t.chars().take(room - 1).chain(std::iter::once('…')).collect() } else { t };
					ui.label(egui::RichText::new(cut).color(c));
				}
			}
			ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
				egui::Frame::NONE.fill(bg).inner_margin(egui::Margin::symmetric(6, 1)).show(ui, |ui| {
					//  padded to 9 columns so the box keeps its size until a position gets longer than that
					ui.label(egui::RichText::new(format!("{:^9}", format!("{line}:{col}"))).color(self.theme.modefont).strong());
				});
			});
		});
	}
	
	fn draw_command_bar(&mut self, ui: &mut egui::Ui) {
		ui.style_mut().override_font_id = Some(egui::FontId::monospace(self.cmd_font_px));
		self.apply_caret_style(ui);
		
		let cmd_id = egui::Id::unique("command_line");
		
		let has_focus = ui.memory(|m| m.has_focus(cmd_id));
		// Shift+Tab must be checked first: a plain Tab check would also match it.
		let (tab_back, tab_fwd, up, down) = if has_focus {
			ui.input_mut(|i| (
				i.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab),
				i.consume_key(egui::Modifiers::NONE, egui::Key::Tab),
				i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
				i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
			))
		} else {
			(false, false, false, false)
		};
		if std::mem::take(&mut self.caret_end) {
			let mut state = egui::TextEdit::load_state(ui.ctx(), cmd_id).unwrap_or_default();
			state.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(self.cmd.chars().count()))));
			state.store(ui.ctx(), cmd_id);
		}
		let recalled = (up || down) && self.recall(up);
		if recalled || ((tab_back || tab_fwd) && self.complete(!tab_back)) {
			// Put the caret at the end of the new text.
			let len = self.cmd.chars().count();
			if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), cmd_id) {
				state.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(len))));
				state.store(ui.ctx(), cmd_id);
			}
		}
		
		let out = egui::TextEdit::singleline(&mut self.cmd)
			.id(cmd_id) 
			.desired_width(f32::INFINITY)
			.frame(egui::Frame::NONE.fill(self.theme.cbackground).inner_margin(egui::Margin::symmetric(4, 2)))
			.interactive(self.mode == Mode::Command)
			.show(ui);
		let response = out.response.clone();       // a copy, so `out` stays usable below

		if response.has_focus() {
			ui.memory_mut(|m| m.set_focus_lock_filter(cmd_id, egui::EventFilter {
				tab: true,
				horizontal_arrows: true,
				vertical_arrows: true,
				..Default::default()
			}));
		}
		
		if response.changed() || recalled {
			if response.changed() {
				self.hist_pos = None;      // typing makes the text the user's own again
			}
			self.build_hits();
			self.show_hits = false;   // the user typed, so hide the menu until the next Tab
			// typing /pattern or ?pattern: compile it for the live highlight (errors are only shown on Enter)
			self.preview_re = self.cmd.strip_prefix(['/', '?'])
				.filter(|p| !p.is_empty())
				.and_then(|p| self.compile_search(p).ok());
		}

		if self.mode_changed && self.mode == Mode::Command {
			response.request_focus();
		}

		// Block caret, only while the command bar has focus
		if self.block_caret && response.has_focus() {
			if let Some(range) = out.state.cursor.char_range() {
				// At the end of the text there is no next character, so use the width of a space.
				let font_id = ui.style().override_font_id.clone()
					.unwrap_or_else(|| egui::TextStyle::Body.resolve(ui.style()));
				let space = ui.painter().layout_no_wrap(" ".to_owned(), font_id, self.theme.font).size().x;
				let width = caret_width(&out.galley, range.primary, space);

				paint_block_caret(ui, &out.galley, out.galley_pos, range.primary, width, self.theme.caret.gamma_multiply(0.5));
			}
		}

		if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
			let line = std::mem::take(&mut self.cmd);
			self.hist_pos = None;
			//  kept in memory only (lost on exit), at most 100, no consecutive duplicates
			if !line.trim().is_empty() && self.history.last() != Some(&line) {
				self.history.push(line.clone());
				if self.history.len() > 100 {
					self.history.remove(0);
				}
			}
			self.run(&line);
		}
	}
	
	fn draw_central_panel(&mut self, ui: &mut egui::Ui) {
		self.draw_edit_area(ui);
	}
	
	fn intercept_close(&mut self, ui: &mut egui::Ui) {
		let close_requested = ui.input(|i| i.viewport().close_requested());
		if close_requested && self.any_dirty() && !self.close {
			ui.send_viewport_cmd(egui::ViewportCommand::CancelClose);
			self.message_log(Message::UnsavedProgress);
		}
	}	
}

//////////////////////////////////////////////////////////////////////////////////
//////////////////////////////////////////////////////////////////////////////////
//////////////////////////////////////////////////////////////////////////////////

impl eframe::App for Jot {
	fn ui(&mut self, ui: &mut egui::Ui, _:&mut eframe::Frame){
		if self.filename == TUTOR_NAME {
			self.dirty = false;       // edits to the tutor are never worth a warning, a swap file or an autosave
			self.swap_stale = false;
		}
		self.open_incoming(ui);
		self.intercept_close(ui);
		
		if self.close {
			ui.send_viewport_cmd(egui::ViewportCommand::Close);
		}
		
		if self.update_font {
			let mut fonts = egui::FontDefinitions::default();
			let font_data = std::fs::read(&self.fontfile).expect("Failed to load font");
			
		    fonts.font_data.insert(self.fontfile.clone(), egui::FontData::from_owned(font_data).into());
		    fonts.families.entry(egui::FontFamily::Monospace).or_default().insert(0, self.fontfile.clone());
		    ui.set_fonts(fonts);
			
			self.update_font = false;
		}
		
		ui.ctx().options_mut(|o| o.zoom_with_keyboard = false);
		
		let (zoom_in, zoom_out, zoom_reset, wheel) = ui.input_mut(|i| {
			let m = egui::Modifiers::CTRL;   // Ctrl on Windows and Linux, Cmd on macOS
			(
				// `|` instead of `||` so both keys are checked and consumed, even if the first one fired
				i.consume_key(m, egui::Key::Equals) | i.consume_key(m, egui::Key::Plus),
				i.consume_key(m, egui::Key::Minus),
				i.consume_key(m, egui::Key::Num0),
				i.zoom_delta(),                 // Ctrl + wheel arrives here; 1.0 means "no zoom"
			)
		});
		
		if zoom_in { self.zoom(1.0); }
		if zoom_out { self.zoom(-1.0); }
		if zoom_reset { self.font_px = 16.0; }
		
		if wheel != 1.0 {
			self.font_px = (self.font_px * wheel.powf(WHEEL_GAIN)).clamp(8.0, 72.0);
		}
		
		// F3 repeats the search (n), Shift+F3 reverses it (N). Shift is checked first, as with Tab.
		if ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::F3)) {
			self.search_again(false);
		} else if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F3)) {
			self.search_again(true);
		}

		// Ctrl+Tab / Ctrl+Shift+Tab: next / previous buffer (Shift first, as with F3)
		let step = if ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, egui::Key::Tab)) {
			-1
		} else if ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::Tab)) {
			1
		} else {
			0
		};
		// the shortcuts of :map (they win over the built-in ones)
		let hit = self.keymap.iter().find(|(k, _)| ui.input_mut(|i| i.consume_shortcut(k))).map(|(_, t)| t.clone());
		if let Some(text) = hit {
			self.apply_key(&text);
		}
		if step != 0 && self.docs.len() > 1 {
			self.set_mode(Mode::Edit);
			self.buffer_step(step);
		}
		
		self.poll_search(ui.ctx());
		self.tick_saves(ui.ctx());
		self.ed.readonly = self.output_index() == Some(self.cur);   // saved under a name, it is an ordinary file
		self.poll_shell(ui.ctx());
		self.poll_lsp(ui.ctx());

		// the line count of a large file is done: replace the "still counting" message (unless something else is shown by now)
		if let Some(msg) = self.loading.clone() {
			if !self.ed.buf.scanning() {
				self.loading = None;
				if self.cmd == msg {
					self.message_log(Message::LoadedLarge { path: self.filename.clone(), lines: self.ed.buf.text_lines(), bytes: self.ed.buf.len_bytes() });
				}
			}
		}

		if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)){
			if self.search_job.is_some() {
				self.cancel_search();
				self.message_log(Message::SearchCancelled);
			} else if self.shell_job.is_some() {
				self.cancel_shell();
				self.cmd = "command stopped".to_owned();
			} else if self.mode == Mode::Edit && (self.ed.close_completion() || self.ed.end_snippet()) {
				// the first Esc closes the completion list, the next one gives up the placeholders
			} else if self.mode == Mode::Edit && !self.ed.extra.is_empty() {
				self.ed.extra.clear();      // the first Esc goes back to one cursor
			} else {
				let next = if self.mode == Mode::Edit {Mode::Command} else {Mode::Edit};
				self.set_mode(next)
			}
		}
	
		let v = ui.visuals_mut();
		v.override_text_color = Some(self.theme.font);
		v.selection.bg_fill = self.theme.selection;
	
		if self.showtabs {
			let mut click = None;
			egui::Panel::top("tabs")
				.show_separator_line(false)
				.frame(egui::Frame::new().fill(self.theme.border).inner_margin(egui::Margin { left: 2, right: 2, top: 2, bottom: 0 }))
				.show(ui, |ui| {
					click = self.draw_tabs(ui);
				});
			if let Some(i) = click {
				self.set_mode(Mode::Edit);
				self.switch_to(i);
			}
		}

		egui::Panel::bottom("command_bar")
			.show_separator_line(false)
			.frame(egui::Frame::new().fill(self.theme.cborder).inner_margin(egui::Margin { left: 2, right: 2, top: 2, bottom: 5 }))
			.show(ui, |ui| {
				self.draw_command_bar(ui);
			});
		
		egui::Panel::bottom("status_bar")
			.show_separator_line(false)
			.frame(egui::Frame::new().fill(self.theme.sbackground)
				.stroke(egui::Stroke::new(2.0, self.theme.sborder))
				.inner_margin(egui::Margin::symmetric(5, 0)))
			.show(ui, |ui| {
				self.draw_status_bar(ui);
			});
		
		egui::CentralPanel::default()
			.frame(egui::Frame::new().fill(self.theme.border).inner_margin(egui::Margin { left: 2, right: 2, top: if self.showtabs { 0 } else { 2 }, bottom: 2 }))
			.show(ui, 
				|ui| {
					self.draw_central_panel(ui);
				}
			);
		
		self.mode_changed = false;
	}
}

// The shortcuts a fresh Jot starts with.  :unmap removes one, :mapclear all of them; there is no
// "back to the defaults" other than restarting, since settings.jot is run on every start.
const DEFAULT_KEYS: &[(&str, &str)] = &[
	("ctrl+s", ":w<CR>"),
	("ctrl+w", ":q<CR>"),
	("ctrl+f", "/"),
	("ctrl+g", ":"),
	("ctrl+h", ":%s/"),
	("ctrl+o", ":e "),
	("ctrl+pageup", ":bp<CR>"),
	("ctrl+pagedown", ":bn<CR>"),
];

fn default_keymap() -> Vec<(egui::KeyboardShortcut, String)> {
	DEFAULT_KEYS.iter().filter_map(|(k, t)| Some((parse_key(k)?, (*t).to_owned()))).collect()
}

// "ctrl+shift+tab", "alt+x", "f5", "ctrl+pagedown". Needs ctrl, alt or cmd, unless it is an F key: a bare letter is typing.
fn parse_key(spec: &str) -> Option<egui::KeyboardShortcut> {
	let spec = spec.to_lowercase();
	let mut parts: Vec<&str> = spec.split('+').collect();
	let name = parts.pop().filter(|n| !n.is_empty())?;
	let mut m = egui::Modifiers::NONE;
	for p in parts {
		m = m | match p {
			"ctrl" => egui::Modifiers::CTRL,
			"shift" => egui::Modifiers::SHIFT,
			"alt" => egui::Modifiers::ALT,
			"cmd" => egui::Modifiers::COMMAND,
			_ => return None,
		};
	}
	let key = match name {
		"pageup" | "pgup" => egui::Key::PageUp,
		"pagedown" | "pgdn" => egui::Key::PageDown,
		_ => {
			let mut c = name.chars();
			let first = c.next()?.to_uppercase().collect::<String>();
			egui::Key::from_name(&(first + c.as_str()))?
		}
	};
	let f_key = name.strip_prefix('f').is_some_and(|n| n.parse::<u8>().is_ok());
	(m.ctrl || m.alt || m.command || f_key).then_some(egui::KeyboardShortcut::new(m, key))
}

fn key_label(k: &egui::KeyboardShortcut) -> String {
	let m = k.modifiers;
	let mut s = String::new();
	for (on, name) in [(m.ctrl || m.command, "ctrl+"), (m.alt, "alt+"), (m.shift, "shift+")] {
		if on {
			s += name;
		}
	}
	s + &k.logical_key.name().to_lowercase()
}

fn new_jot() -> Jot {
	Jot{
		ed: Editor::new(),
		edit_id: egui::Id::unique("edit_area"),
		cmd: String::new(), 
		dirty: false, 
		filename: NO_NAME.to_owned(), 
		work_dir: default_work_dir(), // should be loaded from the config file
		home_dir: default_home_dir(), // should be loaded from the config file
		config_dir: default_config_dir(),
		source_stack: Vec::new(),
		source_error: String::new(),
		source_trace: Vec::new(),
		mode: Mode::Edit,
		mode_changed: true,
		block_caret: true,
		line_numbers: true,
		wrap: false,
		matchbracket: false,
		cursorline: false,
		relative: false,
		relative_range: None,
		autoindent: false,
		autopair: false,
		pairs: parse_pairs(DEFAULT_PAIRS).unwrap_or_default(),
		close: false,
		theme: Theme::default(),
		font_px: 16.0,
		cmd_font_px : 16.0,
		status_font_px : 16.0,
		head: String::new(),
		hit_i: None,
		hits: Vec::new(),
		update_font: false,
		fontfile: String::new(),
		show_hits: false,
		wild_start: 0,
		shell_job: None,
		output_id: None,
		last_shell: String::new(),
		search_job: None,
		loading: None,
		docs: vec![None],
		cur: 0,
		showtabs: false,
		splash_on: true,
		splash: false,
		splash_text: DEFAULT_SPLASH.to_owned(),
		syntax_on: true,
		syntax_only: Vec::new(),
		registry: syntax::Registry::default(),
		show_ls: false,
		autosave: None,
		swap: None,               // off: :set swap turns it on (settings.jot to keep it)
		swap_stale: false,
		keymap: default_keymap(),
		caret_end: false,
		inbox: None,
		history: Vec::new(),
		hist_pos: None,
		hist_draft: String::new(),
		last_swap: Instant::now(),
		last_auto: Instant::now(),
		lsp: lsp::Lsp::default(),
		lsp_on: true,
		comp_seq: 0,
		comp_for: None,
		search_pat: String::new(),
		search_re: None,
		preview_re: None,
		search_fwd: true,
		hl_search: true,
		hl_off: false,
		ignore_case: false,
		smart_case: false,
	}
}

fn main() -> eframe::Result{
	println!("Starting Jot - Rust edition");

	// Files to open (a double click or "Open with" passes them), as absolute paths: the Jot that gets them
	// may have another working folder. A Jot that is already running takes them and this one ends here.
	let files: Vec<PathBuf> = std::env::args_os().skip(1).map(|a| std::path::absolute(&a).unwrap_or_else(|_| a.into())).collect();
	let server = match instance::claim(&default_config_dir(), &files) {
		instance::Claim::Forwarded => return Ok(()),
		instance::Claim::Server(listener, token) => Some((listener, token)),
		instance::Claim::Alone => None,
	};

	let mut jot = new_jot();
	
	let options = eframe::NativeOptions {
		viewport: egui::ViewportBuilder::default()
		.with_icon(
			eframe::icon_data::from_png_bytes(
				include_bytes!("../assets/jot_icon.png")
			).expect("Failed to load icon")
		),
		..Default::default()
	};
	
	println!("config: {}", jot.config_dir.display());   // so you can find the folder
	jot.load_config();
	for f in &files {
		jot.edit(&f.to_string_lossy(), false);
	}
	jot.start_screen(files.is_empty());
	jot.check_swaps();       // after the files: its message about leftover swap files is the one to see
	
	return eframe::run_native("JoR", options, Box::new(move |cc| {
		if let Some((listener, token)) = server {
			let (tx, rx) = std::sync::mpsc::channel();
			let ctx = cc.egui_ctx.clone();
			instance::serve(listener, token, tx, move || ctx.request_repaint());
			jot.inbox = Some(rx);
		}
		Ok(Box::new(jot))
	}));
}

#[cfg(test)]
mod tests {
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
		let sent = || -> Vec<Value> { out.try_iter().map(|o| serde_json::from_str(&o.body()).unwrap()).collect() };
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
}