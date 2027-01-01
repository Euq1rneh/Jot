#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod config;
mod instance;
mod links;
mod lsp;
mod buffer;
mod disk;
mod editor;
mod encoding;
mod files;
mod folder;
mod mapped;
mod panel;
mod plugins;
mod blocks;
mod syntax;
mod terminal;
mod view;
mod wake;

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::process::{Child, Command, Stdio};
use std::io::Read;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};
use std::{fs, io};

use gpui::{Keystroke, Modifiers, Rgba, SharedString};

use buffer::{Buffer, Stamp};
use disk::Disk;
use config::migrate;
use editor::Editor;
use encoding::{Encoding, Format};
use panel::Panel;
use wake::Wake;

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
const HELP_START: &str = "[Help ";                     // the same for the help page of a plugin, "[Help name]"

// Ctrl + wheel changes the font size smoothly: the size is multiplied by the wheel's zoom factor raised to
// this power. Smaller = slower and finer, 1.0 = what the wheel asks for. (The keys still move 1 px at a time.)
const WHEEL_GAIN: f32 = 0.1;
const APP_DIR_NAME: &str = "Jot";
const SETTINGS_FILE: &str = "settings.lua";
const KEYBINDINGS_FILE: &str = "keybindings.lua";
const COLORS_FILE: &str = "colors.lua";
const FONTS_DIR_NAME: &str = "fonts";
const LANGUAGES_DIR_NAME: &str = "grammars";
const LANGUAGES_FILE: &str = "languages.lua";
const PLUGINS_DIR_NAME: &str = "plugins";
const MAX_SOURCE_DEPTH: usize = 16;
const DEFAULT_PAIRS: &str = "()[]{}\"\"''``";   // what `set pairs` starts out as: two chars per pair
const AUTOSAVE_DEFAULT: u64 = 30;                       // :set autosave without a number
const AUTOSAVE_RANGE: (u64, u64) = (5, 3600);           // seconds between autosaves
const SWAP_DEFAULT: u64 = 10;                           // :set swap without a number
const SWAP_RANGE: (u64, u64) = (2, 300);                // seconds between swap file writes
const SWAP_MAGIC: &str = "JOTSWAP1";                    // first line of a swap file (with Format::tag), then the file's path, then the text
const SWAP_EXT: &str = "jot-swap";

const GRAMMARS_README: &str = "Language packs for syntax highlighting. One folder per language, dropped in while Jot runs:

  grammars/rust/manifest.jot     ext rs                       (extensions or whole file names, e.g. ext Makefile)
  grammars/rust/rust.dll         the compiled grammar         (.so on Linux, .dylib on macOS; any name)
  grammars/rust/highlights.scm   the highlight query          (in the grammar's queries/ folder)
  grammars/rust/indents.scm      how lines are indented       (optional; from nvim-treesitter, runtime/queries/rust)

manifest.jot may also say:  lib parser.dll   symbol tree_sitter_rust
:syntax lists what was found and what is used for the current file. set nosyntax turns it all off.
set syntax python rust uses only those packs (pack folder names); plain set syntax uses every pack.
";

const DEFAULT_SERVERS: &str = r#"-- Jot Language servers
-- One entry per server: the extensions it handles and the command. The server starts when the first file it handles is
-- opened, with the nearest folder above that file that holds .git, Cargo.toml, package.json, ... as its root.
-- "ext:languageId" when the id is not the usual one ("ts:typescript"). Remove the -- to use a line, then :lsp reload.
-- Ctrl+Space (or two letters, a dot) opens the completion list: Up and Down choose, Enter or Tab insert, Esc closes.
-- :def goes to the definition, :hover shows what the server knows (:hover! in a buffer), :fmt formats the file,
-- :rename changes a name everywhere it is used, :action lists what the server can change at the cursor,
-- :diag lists the problems, :dn / :dp jump to the next / previous one, :lsp shows what the server is doing.
-- A server is found in the lsp folder next to this file (or a folder inside it) before the system's PATH.
-- Large files (memory-mapped) are never followed. jot.opt.lsp = false (in settings.lua) turns it all off.

return {
	--{ ext = "rs", cmd = "rust-analyzer" },
	--{ ext = { "py", "pyi" }, cmd = "pyright-langserver --stdio" },
	--{ ext = { "c", "h", "cpp", "hpp" }, cmd = "clangd" },
	--{ ext = { "ts", "tsx", "js", "jsx" }, cmd = "typescript-language-server --stdio" },
	--{ ext = "go", cmd = "gopls" },
}
"#;

const LSP_README: &str = "Language servers. servers.lua (in Jot's folder) says which server handles which files:
  return { { ext = \"rs\", cmd = \"rust-analyzer\" } }
A server is found by its name here first, then in the system's PATH. Put the program in this folder, or in a folder of
its own inside it (one per server, like the language packs):
  lsp/rust-analyzer.exe                    (no .exe on Linux and macOS)
  lsp/clangd/clangd.exe                    only lsp and the folders directly in it are searched
A server that needs its own files (clangd, jdtls) can keep them next to it in its folder.
:lsp reload reads servers.lua again, :lsp says what the server of the current file is doing.
A server is a program that Jot runs, so only drop in ones from a source you trust.
";

const DEFAULT_KEYBINDINGS: &str = r#"-- Jot Keybindings
-- One jot.map per shortcut. <CR> at the end runs the command, without it the text waits in the command bar.
-- Jot starts with these already (ctrl+s, ctrl+w, ctrl+f, ctrl+g, ctrl+h, ctrl+o, ctrl+pageup, ctrl+pagedown),
-- and with a key for each mode: alt+e (:mode edit), alt+c (:mode command), alt+t (:mode terminal), and alt+w (:mode window) for windows of plugins that stay open.
-- Remove the -- to use a line. :help has the rest.

--jot.map("ctrl+q", ":q<CR>")
--jot.map("f5", ":w<CR>")
--jot.unmap("ctrl+h")

-- a chord: press ctrl+shift+g, let go, then press s
--jot.map("ctrl+shift+g s", ":!git status<CR>")

-- another key for a mode: map the new one, and unmap the old one if you do not want both
--jot.map("f2", ":mode edit<CR>")
--jot.unmap("alt+e")
"#;

const DEFAULT_COLORS: &str = r##"-- Jot Colors

jot.color.border = "#2E2F36"
jot.color.background = "#282a36"
jot.color.cbackground = "#585C7A"
jot.color.cborder = "#46495E"
jot.color.sbackground = "#585C7A"
jot.color.sborder = "#46495E"
jot.color.font = "#FFFFFF" -- D5C1E3
jot.color.caret = "#FFFFFF"
jot.color.selection = "#8A7C96"
jot.color.search = "#FFC850"
jot.color.cursorline = "#303347"
jot.color.matchbracket = "#4E5276"

-- syntax highlighting (jot.opt.syntax = false turns it off, { "python", "rust" } uses only those packs)
jot.color.keyword = "#FF79C6"
jot.color.string = "#F1FA8C"
jot.color.comment = "#6272A4"
jot.color["function"] = "#50FA7B"   -- in brackets, because function is a word of Lua
jot.color.type = "#8BE9FD"
jot.color.number = "#BD93F9"
jot.color.constant = "#BD93F9"
jot.color.operator = "#FF79C6"
jot.color.punctuation = "#D5C1E3"
jot.color.variable = "#D5C1E3"
jot.color.property = "#FFB86C"

-- language server: the line under a problem (jot.opt.lsp = false turns the language servers off)
jot.color.error = "#FF5555"
jot.color.warning = "#FFB86C"
jot.color.info = "#8BE9FD"
jot.color.hint = "#6272A4"

-- links in the tutor (:help)
jot.color.link = "#0088FF"

-- the completion list of a language server
jot.color.popup = "#44475A"
jot.color.popupselected = "#6272A4"
jot.color.popupfont = "#F8F8F2"

-- the windows of plugins: without these they follow the colors above
-- jot.color.windowbackground = "#21222C"
-- jot.color.windowfont = "#F8F8F2"
-- jot.color.windowborder = "#6272A4"
-- jot.color.windowtitle = "#BD93F9"
-- jot.color.windowselected = "#44475A"
"##;

const DEFAULT_SETTINGS: &str = r#"-- Jot Settings
-- jot.opt.name = value is :set, jot.cmd("...") runs any other command. :help has the list.
-- jot.plugin("name") runs the plugin with that name from the plugins folder.

jot.source("keybindings.lua")
jot.source("colors.lua")

jot.opt.number = true
jot.opt.syntax = true
jot.opt.caret = "block"
jot.opt.ignorecase = true
jot.opt.smartcase = true
jot.opt.cfontsize = 16
jot.opt.sfontsize = 16
"#;

const DEFAULT_LANGUAGES: &str = r##"-- What starts a comment, for :comment: ["token"] = the extensions or whole file names that use it
return {
	["//"] = { "rs", "c", "h", "cpp", "hpp", "js", "ts", "go", "java", "cs", "swift", "kt" },
	["#"] = { "py", "sh", "bash", "rb", "toml", "yml", "yaml", "Makefile" },
	["--"] = { "lua", "sql", "hs" },
	['"'] = "vim",
}
"##;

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
	ThemeUsage,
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
	ChordTaken { new: String, old: String },
	TutorNotSaved,
	ChangedOutside(String),
	FileExists(String),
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
	NoCommentToken(String),
	NoLink,
	DeadLink(String),
	BadLink(String),
	NoBack,
}

enum Message {
	CaretType,
	NumberLines,
	WrapState,
	AutopairState,
	LigaturesState,
	AutoindentState,
	CursorlineState,
	MatchbracketState,
	TabsState,
	SplashState,
	LsplogState,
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
	Converted,
	Written { path: String, lines: usize, bytes: usize },
	Opened { path: String, lines: usize, bytes: usize, encoding: Encoding },
	NewFile(String),
	Folder { path: String, folders: usize, files: usize },
	OpenedLarge { path: String, bytes: usize },
	LoadedLarge { path: String, lines: usize, bytes: usize },   // the line count of a large file is done
	SearchWrapped(bool),   // true = went past the bottom, false = past the top
	SearchCancelled,
	WorkDir,
}

// a command of `:r !` running on another thread (`:!` runs in a terminal, see panel.rs)
struct ShellJob {
	rx: mpsc::Receiver<ShellMsg>,
	child: Arc<Mutex<Child>>,
	cmd: String,
	insert_into: u64,           // the buffer the output goes to, once the command ends
	collected: String,          // the output so far
}

enum ShellMsg {
	Out(String),                     // output that arrived (whole chars, line endings already \n)
	Done { code: Option<i32>, cut: bool },   // cut: more than SHELL_MAX bytes, the rest was dropped
}

// a search running on another thread: of a large file, or for the pattern that is being typed
struct SearchJob {
	rx: mpsc::Receiver<Option<(usize, usize, bool)>>,
	stop: Arc<AtomicBool>,
	forward: bool,
	inc: bool,        // for the pattern that is being typed (:set incsearch)
}

// an autosave running on another thread. The buffer can be typed in, and another one can be current, meanwhile
struct SaveJob {
	rx: mpsc::Receiver<Saved>,
	id: u64,                    // the buffer
	text: Buffer,               // what is being saved
}

enum Saved {
	NoFile,                     // there is no such file (yet): only :w makes one
	ChangedOutside,
	Tried { result: io::Result<()>, before: Option<Stamp>, after: Option<Stamp> },     // the file before and after
}

// The search that follows the pattern while it is typed. Only Enter keeps the new place, see stop_inc.
struct IncSearch {
	start: editor::Place,       // where to go back to
	from: usize,                // where the search starts: the caret then, or the match F3 went to
	stepped: bool,              // F3 was pressed since the last typed character
	found: Option<(usize, usize, bool)>,   // the match it is at now
}

struct Theme {
	border: Rgba,		// border of the main text box
	background: Rgba,	// background color of the main text box
	cborder: Rgba,		// border of the command bar
	cbackground: Rgba,	// background color of the command bar
	sbackground: Rgba,	// background color of the status bar
	sborder: Rgba,		// border of the status bar
	font: Rgba,			// font color
	caret: Rgba,		// caret color always at 0.5 alpha
	search: Rgba,		// highlight color of search matches
	selection: Rgba,	// selection color
	cursorline: Rgba,	// background of the caret's line (set cursorline)
	matchbracket: Rgba,	// background of a bracket and its partner (set matchbracket)
	tab: Option<Rgba>,		// background of the tabs that are not selected (None: the command bar's border color)
	tabselected: Option<Rgba>,	// background of the selected tab (None: the text box background, so it flows into it)
	modeedit: Rgba,		// background of the mode label in the status bar while editing
	modecommand: Rgba,	// the same while typing a command
	modefont: Rgba,		// color of the text in the mode label
	splash: Rgba,		// color of the start screen text
	syntax: syntax::Palette,	// colors of syntax highlighting, in the order of syntax::GROUPS
	popup: [Rgba; 3],	// the completion list: background, selected row, text
	diag: [Rgba; 4],	// the line under an error, warning, information and hint of a language server
	link: Rgba,		// links in the tutor
	window: [Option<Rgba>; 5],	// the windows of plugins, in the order of plugins::windows::COLORS (None: see there)
}

// A buffer that is not the current one. The current buffer lives in the Jot fields (ed, edit_id, filename,
// dirty, loading); `docs[cur]` is None while it does.
struct Doc {
	ed: Editor,
	id: u64,                 // its own id (new_id)
	filename: String,
	dirty: bool,
	loading: Option<String>,
	full: Option<usize>,     // a terminal buffer: the number of its terminal (panel.rs), and `ed` stays empty
}

struct Jot {
	ed: Editor,				// the main text box: document, caret, selection, undo
	edit_id: u64,			// id of the main text box
	cmd: String, 				// TextEdit text (command box)
	filename: String, 			// path to the file that is currently being edited
	home_dir: String, 			// path to the home dir
	work_dir: String, 			// path to the work dir
	dirty : bool,				// save state flag
	block_caret : bool,			// flag to indicate the type of caret block/line
	line_numbers : bool,			// flag to indicate if line numbers should be drawn
	wrap : bool,					// break long lines into rows (never for large files)
	relative_range : Option<usize>,	// :set rnu N: relative numbers only N lines from the caret
	matchbracket : bool,		// highlight the bracket at the caret and its partner
	cursorline : bool,			// highlight the caret's line
	relative : bool,				// line numbers show the distance from the caret line
	autoindent : bool,			// Enter keeps the indentation of the line above
	indent : editor::Indent,	// set tabstop, shiftwidth, softtabstop, expandtab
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
	converted: bool,			// .jot files of an older Jot were turned into Lua files at this start
	lua: mlua::Lua,			// runs the configuration files (config.rs)
	plugins: plugins::Plugins,	// the plugins that are loaded, and what their code waits for
	hits: Vec<String>,    		// the candidates for the command line text
	hit_i: Option<usize>, 		// which candidate Tab last picked (None = none yet)
	head: String,         		// the text before the candidate, e.g. ":source Jot/",
	font_family: SharedString,	// the font everything is drawn with
	ligatures: bool,			// draw the ligatures of the font (set ligatures), not in the terminals
	font_name: String,		// what :set font was given, empty for the font that Jot comes with
	font_file: Option<PathBuf>,	// :set font chose this file: view.rs loads it before the next frame
	show_hits: bool,        	// true after Tab, false as soon as the user edits the command text
	search_pat: String,		// last committed search pattern
	search_re: Option<regex::Regex>,	// compiled search_pat
	preview_re: Option<regex::Regex>,	// pattern being typed after / or ? (live highlight)
	search_fwd: bool,		// direction of the last search
	hl_search: bool,			// highlight matches at all (set hlsearch)
	hl_count: Option<usize>,	// highlight only this many matches, from the current one on (set hlcount; None = all)
	inc_search: bool,		// search while the pattern is typed (set incsearch)
	inc: Option<IncSearch>,	// Some while that is going on
	scrolloff: usize,		// rows kept in view above and below the caret (set scrolloff)
	hl_off: bool,			// :noh was used, no highlight until the next search
	ignore_case: bool,		// set ignorecase
	smart_case: bool,		// set smartcase
	wild_start: usize,      	// first candidate shown in the wildmenu (for scrolling)
	shell_job: Option<ShellJob>,
	output_id: Option<u64>,		// the buffer that shows what :diag, :hover! and :lsp log say (while it is still unnamed)
	panel: Panel,			// the terminals, below the text or in a buffer
	full: Option<usize>,		// the terminal of the current buffer, if it is one (like ed, it belongs to docs[cur])
	wake: Wake,				// asks the window for a redraw when a terminal has something new
	last_shell: String,		// for :!!
	search_job: Option<SearchJob>,	// Some while a search runs
	save_job: Option<SaveJob>,	// Some while autosave writes
	disk: Disk,				// writes and deletes the swap files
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
	before_list: u64,		// the buffer that Esc in the list of a folder goes back to
	autosave: Option<u64>,		// :set autosave N: write the file every N seconds while it has changes
	swap: Option<u64>,			// :set swap N: copy unsaved text to a recovery file every N seconds (None: off)
	swap_stale: bool,			// the text changed since the last swap file write
	keymap: Vec<(Vec<Keystroke>, String)>,	// the keyboard shortcuts (:map), the most specific first; more than one step is a chord
	pending: Vec<Keystroke>,	// the steps of a chord that were pressed, while Jot waits for the next one
	inbox: Option<std::sync::mpsc::Receiver<Vec<String>>>,	// files that later Jots hand over (instance.rs)
	history: Vec<String>,		// the commands that were run, oldest first (Up / Down in the command bar)
	hist_pos: Option<usize>,	// which of them the command bar shows (None = what the user typed)
	hist_draft: String,		// what was typed before Up was pressed
	last_swap: Instant,
	last_auto: Instant,
	lsp: lsp::Lsp,			// the language servers (servers.lua)
	lsp_on: bool,			// follow the files with them (set lsp)
	lsp_log: bool,			// write what is said to and by them to a file (set lsplog)
	comp_seq: u64,			// the number of the last completion request: older answers are dropped
	actions_for: Option<(u64, usize)>,	// the buffer and the place that code actions were asked for
	actions: Option<(Vec<lsp::Action>, lsp::Basis)>,	// ... and the ones in the list that is open
	comp_for: Option<(u64, usize, bool)>,	// the buffer, the start of the word and whether it was asked for with Ctrl+Space
	comments :Vec<(String, String)>,
	link_back: Vec<(u64, usize)>,	// where the links of the tutor or a help page were followed from (:back): the buffer and the place, newest last
}

impl Default for Theme {
	fn default() -> Self {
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
			link: rgb(0, 136, 255),
			window: [None; 5],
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

fn path_key(path: &Path) -> String {
	let key = path.to_string_lossy().replace('\\', "/");
	if cfg!(windows) { key.to_lowercase() } else { key }
}

// a buffer with the tutor or the help page of a plugin
const LARGE_FORMAT: &str = "E: a large file keeps its encoding and its line endings";

fn is_page(name: &str) -> bool {
	name == TUTOR_NAME || name.starts_with(HELP_START)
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

// A pattern as / takes it. smartcase: one containing a capital letter is case sensitive.
fn compile_pattern(pat: &str, ignore_case: bool, smart_case: bool) -> Result<regex::Regex, regex::Error> {
	let has_upper = pat.chars().any(|c| c.is_uppercase());
	regex::RegexBuilder::new(pat)
		.case_insensitive(ignore_case && !(smart_case && has_upper))
		.multi_line(true)                 // ^ and $ match at every line, like in Vim
		.build()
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

// an id no other buffer of this Jot has
fn new_id() -> u64 {
	static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
	NEXT.fetch_add(1, Ordering::Relaxed)
}

pub fn rgb(r: u8, g: u8, b: u8) -> Rgba {
	gpui::rgb(u32::from_be_bytes([0, r, g, b]))
}

fn parse_hex(hex: &str) -> Option<Rgba> {
	let hex = hex.strip_prefix('#').unwrap_or(hex);
	if hex.len() != 6 || !hex.is_ascii() {            // is_ascii guards the slicing below
		return None;
	}

	let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
	let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
	let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
	Some(rgb(r, g, b))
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
			Error::ColorUsage => "E: color <border|background|cborder|cbackground|sbackground|sborder|font|caret|selection|search|cursorline|matchbracket|tab|tabselected|modeedit|modecommand|modefont|splash|error|warning|info|hint|popup|popupselected|popupfont|link|windowbackground|windowfont|windowborder|windowtitle|windowselected|keyword|string|comment|function|type|number|constant|operator|punctuation|variable|property> <hex> (tab, tabselected and the window ones also take 'default')".to_owned(),
			Error::BadHexColor(hex) => format!("E: Invalid hex color {hex}"),
			Error::UnknownColorElement(name) => format!("E: Unknown color element {name}"),
			Error::BadFontSize(v) => format!("E: Invalid font size '{v}' (use a number from 1 to 72)"),
			Error::CannotOpen(path) => format!("E: Cannot open {path}"),
			Error::SourceUsage => "E: source <file>".to_owned(),
			Error::ThemeUsage => "E: theme <file>".to_owned(),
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
			Error::ShellBusy => "E: a command is still running".to_owned(),
			Error::ShellUsage => "E: :!command runs it, :!! runs the last one again, :! opens a shell, :r !command inserts its output".to_owned(),
			Error::ShellFailed(e) => format!("E: could not run it: {e}"),
			Error::ShellBufferChanged => "E: the buffer changed while the command ran, its output was dropped".to_owned(),
			Error::TutorNotSaved => "E: a help page cannot be saved (:e puts it back as it was, :q closes it)".to_owned(),
			Error::ChangedOutside(name) => format!("E: not saved, another program changed it (:w! overwrites, :e! reloads): \"{name}\""),
			Error::FileExists(name) => format!("E: not saved, there is a file with that name (:w! <name> overwrites): \"{name}\""),
			Error::NoFileName => "E: No file name".to_owned(),
			Error::BadPattern(e) => format!("E: Invalid pattern: {e}"),
			Error::PatternNotFound(p) => format!("E: Pattern not found: {p}"),
			Error::BadPairs(p) => format!("E: pairs needs two characters per pair, no blanks, like ()[]{{}} (got '{p}')"),
			Error::BadKey(k) => match chord_form(&k) {
				Some(chord) => format!("E: bad key {k}: write {chord} for a chord (only one key can go with ctrl, alt and shift, a space starts the next step)"),
				None => format!("E: bad key {k}: write it like ctrl+s, alt+shift+f, f5 or ctrl+k a (the first step needs ctrl or alt, unless it is an F key)"),
			},
			Error::ChordTaken { new, old } if new.len() > old.len() => format!("E: {0} is a shortcut, so it cannot start {new} (:unmap {0} first)", old),
			Error::ChordTaken { new, old } => format!("E: {new} starts the chord {old}, so it cannot be a shortcut (:unmap {old} first)"),
			Error::SubstituteUsage => "E: usage :s/pattern/replacement/[gi] (:%s for the whole file)".to_owned(),
			Error::ReplaceLarge => "E: :%s is not available on large files, use :s on a line".to_owned(),
			Error::NotEditable => "E: the file is still being indexed, try again in a moment".to_owned(),
			Error::NoMatch => "E: no bracket at the caret, or its partner is too far away".to_owned(),
			Error::NoSuchBuffer(a) => format!("E: No buffer matching {a}"),
			Error::BadInterval { name, lo, hi } => format!("E: {name} needs a number of seconds from {lo} to {hi}"),
			Error::AmbiguousBuffer(a) => format!("E: More than one buffer matches {a}"),
			Error::NoPreviousPattern => "E: No previous search pattern".to_owned(),
			Error::NoCommentToken(name) => format!("E: no comment syntax for {name} (add it in languages.lua)"),
			Error::NoLink => "E: no link under the cursor".to_owned(),
			Error::DeadLink(name) => format!("E: this page has no *{name}* to go to"),
			Error::BadLink(t) => format!("E: a link to '{t}' goes nowhere (a target is *name* or :command)"),
			Error::NoBack => "E: no link to go back from".to_owned(),
		}
	}
	
	fn wrong_argument(&mut self, arg: &str, cmd: &str) {
		self.error_log(Error::WrongArgument { arg: arg.to_owned(), cmd: cmd.to_owned() });
	}

	fn message_log(&mut self, message: Message){
		self.cmd = match message {
			Message::CaretType => if self.block_caret {"block".to_owned()} else {"line".to_owned()},
			Message::WrapState => match (self.wrap, self.ed.buf.large()) {
				(true, true) => "wrap (off for this large file)".to_owned(),
				(true, false) => "wrap".to_owned(),
				(false, _) => "nowrap".to_owned(),
			},
			Message::LigaturesState => if self.ligatures {"ligatures".to_owned()} else {"noligatures".to_owned()},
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
			Message::LsplogState => if self.lsp_log {"lsplog".to_owned()} else {"nolsplog".to_owned()},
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
			Message::Converted => format!("your .jot files are Lua files now, edit {SETTINGS_FILE}"),
			Message::Sourced(path) => format!("Sourced {path} successfully"),
			Message::Written { path, lines, bytes } => format!("\"{path}\" {lines}L, {bytes}B written"),
			Message::Opened { path, lines, bytes, encoding: Encoding::Utf8 } => format!("\"{path}\" {lines}L, {bytes}B"),
			Message::Opened { path, lines, bytes, encoding } => format!("\"{path}\" {lines}L, {bytes}B [{}]", encoding.label()),
			Message::NewFile(path) => format!("\"{path}\" [New File]"),
			Message::Folder { path, folders, files } => format!("\"{path}\" {folders} folder{}, {files} file{} (Enter opens, Backspace goes up, % d R D: new file, new folder, rename, delete)", if folders == 1 {""} else {"s"}, if files == 1 {""} else {"s"}),
			Message::LoadedLarge { path, lines, bytes } => format!("\"{path}\" {lines}L, {bytes}B (large file: ready)"),
			Message::OpenedLarge { path, bytes } => format!("\"{path}\" {bytes}B (large file: lines are still being counted, editing starts when that is done)"),
			Message::SearchCancelled => "search cancelled".to_owned(),
			Message::SearchWrapped(forward) => if forward {"search hit BOTTOM, continuing at TOP".to_owned()} else {"search hit TOP, continuing at BOTTOM".to_owned()},
			Message::WorkDir => self.work_dir.clone(),
		}
	}
	
	fn comment_token(&self) -> Option<&str>{
		let file = file_name_of(Path::new(&self.filename)).to_lowercase();
		let ext = file.rsplit_once('.').map(|(_, e)| e);
		self.comments.iter().find(|(k, _)| *k == file || Some(k.as_str()) == ext).map(|(_, t)| t.as_str())
	}
	
	fn move_lines(&mut self, down: bool) {
	    if self.ed.move_lines(down) {
	        self.cancel_search();
	        self.dirty = true;
	        self.swap_stale = true;
	    }
	}
	
	fn resolve_dir(&mut self, path: &str, cmd: &str) -> Option<String> {
		let path = path.trim();
		let full = simplify(&self.resolve(path));
		match is_folder(&full) {
			Ok(TriBool::Yes) => Some(full.to_string_lossy().replace('\\', "/")),
			Ok(TriBool::No) => {
				self.wrong_argument(path, cmd);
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
		if self.plugin_hits_here() {
			return;
		}

		let cmd = self.cmd.clone();                     // a copy, so we don't fight the borrow checker
		let Some(sp) = cmd.find(' ') else { return; };  // no space yet: still typing the command name
		let command = cmd[..sp].trim_start_matches(':');
		if ["b", "buffer", "bd", "bd!", "bdelete", "bdelete!"].contains(&command) {
			let prefix = cmd[sp + 1..].to_lowercase();
			let names: Vec<String> = (0..self.docs.len()).map(|i| self.doc_name(i)).filter(|n| n.to_lowercase().starts_with(&prefix)).collect();
			self.hits = names;
			self.head = cmd[..=sp].to_owned();
			return;
		}
		if command == "plugin" {
			let typed = &cmd[sp + 1..];
			self.hits = self.plugin_hits().into_iter().filter(|h| h.starts_with(typed)).collect();
			self.head = cmd[..=sp].to_owned();
			return;
		}
		if command == "help" {
			let typed = &cmd[sp + 1..];
			self.hits = self.plugins_with_help().into_iter().filter(|h| h.starts_with(typed)).collect();
			self.head = cmd[..=sp].to_owned();
			return;
		}
		if !["e", "e!", "w", "w!", "wq", "wq!", "cd", "source", "theme"].contains(&command) {
			return;                                      // this command takes no path
		}
		(self.head, self.hits) = self.path_hits(&cmd[..=sp], &cmd[sp + 1..], command == "cd").unwrap_or_default();
		self.hits.retain(|h| h.starts_with(&cmd[self.head.len()..]));
	}

	// What is in the folder that `arg` names up to its last slash, and what stays in front of it; `before` is the command.
	fn path_hits(&self, before: &str, arg: &str, only_folders: bool) -> Option<(String, Vec<String>)> {
		// Split the argument at the last slash: "Jot/col" -> folder "Jot/", and "col" is the prefix.
		let slash = arg.rfind(['/', '\\']).map(|i| i + 1).unwrap_or(0);
		let dir = &arg[..slash];
		let head = format!("{before}{dir}");            // everything before the prefix, kept when completing

		let entries = std::fs::read_dir(self.resolve(dir)).ok()?;

		let mut folders = Vec::new();
		let mut files = Vec::new();
		for entry in entries.flatten() {                 // flatten() skips entries that failed to read
			let name = entry.file_name().to_string_lossy().into_owned();
			if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
				folders.push(format!("{name}/"));
			} else if !only_folders {
				files.push(name);
			}
		}
		folders.sort_by_key(|n| n.to_lowercase());
		files.sort_by_key(|n| n.to_lowercase());
		folders.extend(files);                           // folders first, then files
		Some((head, folders))
	}

	// :syntax lists the language packs and the one this file uses; :syntax reload looks at the folder at once;
	// :syntax on / off is `set syntax` / `set nosyntax`
	fn syntax_cmd(&mut self, arg: &str) {
		match arg.trim() {
			"" => {}
			"on" => self.syntax_on = true,
			"off" => self.syntax_on = false,
			"reload" => {}
			other => return self.wrong_argument(other, "syntax"),
		}
		let dir = self.config_dir.join(LANGUAGES_DIR_NAME);
		self.registry.refresh_now(&dir);
		let this = match self.registry.name_for(&self.filename) {
			Some(n) => self.registry.failure(&n).map_or(n.clone(), |e| format!("{n} FAILED: {e}")),
			None => "no pack for it".to_owned(),
		};
		let state = if !self.syntax_on { "nosyntax".to_owned() } else { format!("syntax {}", self.syntax_only.join(" ")).trim_end().to_owned() };
		self.cmd = format!("{state} | {} | this file: {this}", self.registry.describe());
	}

	// :map                 lists the shortcuts       :map ctrl+s          shows one
	// :map ctrl+s :w<CR>   sets one (with <CR> the command runs, without it the text waits in the command bar)
	// :map ctrl+k a :w     sets a chord: the steps end where the text starts, with a ":", "/" or "?"
	fn map_cmd(&mut self, arg: &str) {
		let arg = arg.trim();
		let text_at = arg.match_indices([':', '/', '?']).map(|(i, _)| i).find(|&i| arg[..i].ends_with(char::is_whitespace));
		let (spec, text) = match text_at {
			Some(i) => (arg[..i].trim(), &arg[i..]),
			None if parse_key(arg).is_some() => (arg, ""),
			None => arg.split_once(char::is_whitespace).map_or((arg, ""), |(a, b)| (a, b.trim())),
		};
		let show = |k: &(Vec<Keystroke>, String)| format!("{} {}", key_label(&k.0), k.1);
		if spec.is_empty() {
			self.cmd = self.keymap.iter().map(show).collect::<Vec<_>>().join(" | ");
			return;
		}
		let Some(key) = parse_key(spec) else { return self.error_log(Error::BadKey(spec.to_owned())) };
		if text.is_empty() {
			self.cmd = self.keymap.iter().find(|k| k.0 == key).map_or_else(|| format!("{} is not mapped", key_label(&key)), show);
			return;
		}
		self.bind(key, text);
	}

	fn bind(&mut self, key: Vec<Keystroke>, text: &str) {
		// Jot could not tell ctrl+k from the start of ctrl+k a without waiting, so only one of them can be there
		if let Some((old, _)) = self.keymap.iter().find(|(k, _)| *k != key && (k.starts_with(&key) || key.starts_with(k))) {
			return self.error_log(Error::ChordTaken { new: key_label(&key), old: key_label(old) });
		}
		self.keymap.retain(|k| k.0 != key);
		self.keymap.push((key, text.to_owned()));
		// Shift and Alt that are not asked for are ignored when matching, so the shortcuts that ask for more go first
		self.keymap.sort_by_key(|k| std::cmp::Reverse(k.0.iter().map(|s| s.modifiers.shift as u8 + s.modifiers.alt as u8).collect::<Vec<_>>()));
	}

	fn unmap(&mut self, spec: &str) {
		match parse_key(spec) {
			Some(k) => self.keymap.retain(|m| m.0 != k),
			None => self.error_log(Error::BadKey(spec.to_owned())),
		}
	}

	// what a shortcut does: run the command (text ends in <CR>), or leave the text in the command bar to finish
	fn apply_key(&mut self, text: &str) {
		if let Some(n) = plugins::function_key(text) {
			self.set_mode(Mode::Edit);
			self.call_lua(("key", n));
		} else if let Some(cmd) = text.strip_suffix("<CR>") {
			self.run(cmd);
		} else {
			self.set_mode(Mode::Command);
			self.cmd = text.to_owned();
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
			self.build_hits();                       // only now: it reads a folder, which would hold up typing
		}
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
		for dir in [&config_dir, &fonts_dir, &languages_dir, &servers_dir, &config_dir.join(PLUGINS_DIR_NAME)] {
			if let Err(e) = std::fs::create_dir_all(dir) {   // also succeeds if the folder already exists
				self.error_log(Error::CouldNotCreateConfig(e.to_string()));
				return false;
			}
		}

		type Convert = fn(&str) -> String;
		let defaults: [(&str, &str, Convert); 5] = [
			(SETTINGS_FILE, DEFAULT_SETTINGS, migrate::commands),
			(KEYBINDINGS_FILE, DEFAULT_KEYBINDINGS, migrate::commands),
			(COLORS_FILE, DEFAULT_COLORS, migrate::commands),
			(lsp::SERVERS_FILE, DEFAULT_SERVERS, migrate::servers),
			(LANGUAGES_FILE, DEFAULT_LANGUAGES, migrate::languages),
		];
		for (name, content, convert) in defaults {
			let path = config_dir.join(name);
			if path.exists() {
				continue;                                  // never overwrite the user's files
			}
			// the .jot file of an older Jot becomes the Lua file, unless there are only comments in it
			let written = migrate::old_text(&path).and_then(|old| match old.filter(|t| migrate::has_commands(t)) {
				Some(t) => std::fs::write(&path, convert(&t)).map(|_| self.converted = true),
				None => std::fs::write(&path, content),
			});
			if let Err(e) = written {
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
		let mut error = self.cmd.starts_with("E:").then(|| self.cmd.clone());     // the first one is shown
		if let Err(e) = self.load_servers() {
			error.get_or_insert(e);
		}
		match self.data_file(LANGUAGES_FILE, config::comments) {
			Ok(c) => self.comments = c,
			Err(e) => { error.get_or_insert(e); }
		}
		match error {
			Some(e) => self.cmd = e,
			None if self.converted => self.message_log(Message::Converted),
			None => {}
		}
	}

	// servers.lua and languages.lua: read directly, not with source, since a sourced file may not name programs to run
	fn data_file<T>(&self, name: &str, read: fn(&mlua::Lua, &str, &str) -> Result<T, String>) -> Result<T, String> {
		let path = self.config_dir.join(name);
		let text = fs::read_to_string(&path).map_err(|e| format!("E: Cannot open {}: {e}", path.display()))?;
		read(&self.lua, name, &text).map_err(|e| format!("E: {e}"))
	}

	fn load_servers(&mut self) -> Result<usize, String> {
		let servers = self.data_file(lsp::SERVERS_FILE, config::servers)?;
		Ok(self.lsp.load(&self.config_dir, servers))
	}

	// jot.opt.name: what :set has made of it. The first letter says what it is: a boolean, a number, a text, a table of
	// words, or "-" for nothing.
	fn option(&mut self, name: &str) -> Option<String> {
		if let Some(on) = self.flag(name) {
			return Some(format!("b{on}"));
		}
		let or_no = |v: Option<u64>| v.map_or("bfalse".to_owned(), |v| format!("n{v}"));
		Some(match name {
			"lsplog" => format!("b{}", self.lsp_log),
			"bomb" => format!("b{}", self.ed.buf.format.bom),
			"tabstop" | "ts" => format!("n{}", self.indent.tabstop),
			"shiftwidth" | "sw" => format!("n{}", self.indent.shiftwidth),
			"softtabstop" | "sts" => format!("n{}", self.indent.softtabstop),
			"fileformat" | "ff" => format!("s{}", self.file_format()),
			"fileencoding" | "fenc" => format!("s{}", self.ed.buf.format.encoding.name()),
			"relativenumber" | "rnu" => match self.relative_range {
				Some(n) if self.relative => format!("n{n}"),
				_ => format!("b{}", self.relative),
			},
			"syntax" if self.syntax_on && !self.syntax_only.is_empty() => format!("t{}", self.syntax_only.join(" ")),
			"syntax" => format!("b{}", self.syntax_on),
			"autosave" => or_no(self.autosave),
			"swap" => or_no(self.swap),
			"scrolloff" | "so" => format!("n{}", self.scrolloff),
			"cfontsize" => format!("n{}", self.cmd_font_px),
			"sfontsize" => format!("n{}", self.status_font_px),
			"termsize" => format!("n{}", self.panel.rows),
			"hlcount" => self.hl_count.map_or("sall".to_owned(), |n| format!("n{n}")),
			"pairs" => format!("s{}", self.pairs.iter().flat_map(|&(a, b)| [a, b]).collect::<String>()),
			"caret" => if self.block_caret { "sblock" } else { "sline" }.to_owned(),
			"font" => if self.font_name.is_empty() { "-".to_owned() } else { format!("s{}", self.font_name) },
			"home" => format!("s{}", self.home_dir),
			"winborder" => format!("s{}", self.plugins.windows.border.name()),
			_ => return None,
		})
	}

	// the options that are only on or off, by name: `:set name` and `:set noname`
	fn flag(&mut self, name: &str) -> Option<&mut bool> {
		Some(match name {
			"number" => &mut self.line_numbers,
			"wrap" => &mut self.wrap,
			"cursorline" | "cul" => &mut self.cursorline,
			"matchbracket" | "mb" => &mut self.matchbracket,
			"showtabs" => &mut self.showtabs,
			"splash" => &mut self.splash_on,
			"lsp" => &mut self.lsp_on,
			"autoindent" | "ai" => &mut self.autoindent,
			"expandtab" | "et" => &mut self.indent.expandtab,
			"autopair" => &mut self.autopair,
			"ignorecase" => &mut self.ignore_case,
			"smartcase" => &mut self.smart_case,
			"hlsearch" => &mut self.hl_search,
			"incsearch" | "is" => &mut self.inc_search,
			"ligatures" => &mut self.ligatures,
			_ => return None,
		})
	}

	// what a configuration file asks for (config/prelude.lua). Returns the error, without the "E: "
	fn host(&mut self, what: &str, a: &str, b: &str) -> Option<String> {
		if !["set", "color", "map", "unmap", "theme", "source", "cmd", "open"].contains(&what) {
			return self.plugin_host(what, a, b);
		}
		self.cmd.clear();
		match what {
			"set" => self.set(a),
			"color" => self.color(&format!("{a} {b}")),
			"map" => match parse_key(a) {
				Some(k) => self.bind(k, b),
				None => self.error_log(Error::BadKey(a.to_owned())),
			},
			"unmap" if plugins::function_key(a).is_some() => self.keymap.retain(|k| k.1 != a),
			"unmap" => self.unmap(a),
			"theme" => {
				let path = self.resolve_for_source(a);
				self.theme(&path);
			}
			"source" => self.source_cmd(a),
			"cmd" => self.caused_by(b, |j| j.run(&if a.starts_with(':') { a.to_owned() } else { format!(":{a}") })),
			"open" => self.caused_by(b, |j| j.edit(a, false)),
			_ => unreachable!("it is in the list above"),
		}
		self.cmd.strip_prefix("E: ").map(str::to_owned)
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

	// :source and jot.source. A cd in the file counts until the file is done: only settings.lua at startup (load_config)
	// sets the working folder.
	fn source_cmd(&mut self, p: &str) {
		let before = self.source_stack.is_empty().then(|| self.work_dir.clone());
		let path = self.resolve_for_source(p);
		self.source(&path);
		if let Some(dir) = before {
			self.work_dir = dir;
		}
	}

	fn source(&mut self, filepath: &Path) {
		let filepath = match migrate::lua_path(&simplify(filepath)) {
			Ok(p) => p,
			Err(_) => return self.error_log(Error::CannotOpen(filepath.display().to_string())),
		};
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

		self.plugins.forget_file(&key);
		if self.source_stack.is_empty() {
			self.sourcing();
		}
		let settings = self.source_stack.is_empty() && key == path_key(&self.config_dir.join(SETTINGS_FILE));
		if settings {
			self.settings_start();
		}
		self.source_stack.push(filepath.clone());
		self.source_run(&filepath);
		if settings {
			self.forget_other_plugins();
		}
		self.source_stack.pop();
		if self.source_stack.is_empty() {
			self.plugins_loaded();
		}
	}

	// The first error stops the file, and the file that sourced it: "E: settings.lua:3: colors.lua:7: Invalid hex color x"
	fn source_run(&mut self, filepath: &Path) {
		let Ok(text) = std::fs::read_to_string(filepath) else {
			self.error_log(Error::CannotOpen(filepath.display().to_string()));
			return;
		};
		let lua = self.lua.clone();             // a handle to the same Lua
		match config::run(&lua, &file_name_of(filepath), &text, &mut |what, a, b| self.host(what, a, b)) {
			Ok(()) => self.message_log(Message::Sourced(filepath.display().to_string())),
			Err(e) => self.cmd = format!("E: {e}"),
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
		self.answer(None);               // the question of a plugin is given up
		self.stop_inc();
		self.mode = mode;
		self.cmd.clear();
		self.hits.clear();
		self.hit_i = None;
		self.show_hits = false;
		self.preview_re = None;
		self.show_ls = false;
	}
	
	// The text of the command bar in command mode, for keep_typed. Ask for it before something that may show a message.
	fn typed(&self) -> Option<String> {
		(self.mode == Mode::Command).then(|| self.cmd.clone())
	}

	// In command mode the bar holds what the user types, never a message: that would be text to edit. What was typed comes
	// back, and the message is shown when command mode is left (poll_plugins).
	fn keep_typed(&mut self, typed: Option<String>) {
		if let Some(typed) = typed.filter(|t| self.mode == Mode::Command && self.cmd != *t) {
			let said = std::mem::replace(&mut self.cmd, typed);
			if !said.is_empty() {
				self.plugins.note = Some(said);
			}
		}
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
			match self.optional_color(element) {
				Some(slot) => *slot = None,
				None => self.error_log(Error::BadHexColor(hex.to_owned())),
			}
			return;
		}

		let Some(color) = parse_hex(hex) else {
			self.error_log(Error::BadHexColor(hex.to_owned()));
			return;
		};

		if let Some(slot) = self.optional_color(element) {
			*slot = Some(color);
		} else if let Some(slot) = self.color_slot(element) {
			*slot = color;
		} else {
			self.error_log(Error::UnknownColorElement(element.to_owned()));
		}
	}

	// the colors that follow others until they are set, by name
	fn optional_color(&mut self, element: &str) -> Option<&mut Option<Rgba>> {
		match element {
			"tab" => Some(&mut self.theme.tab),
			"tabselected" => Some(&mut self.theme.tabselected),
			_ => {
				let name = element.strip_prefix("window")?;
				Some(&mut self.theme.window[plugins::windows::COLORS.iter().position(|c| *c == name)?])
			}
		}
	}

	// the colors that always have a value, by name
	fn color_slot(&mut self, element: &str) -> Option<&mut Rgba> {
		Some(match element {
			"border" => &mut self.theme.border,
			"background" => &mut self.theme.background,
			"cborder" => &mut self.theme.cborder,
			"cbackground" => &mut self.theme.cbackground,
			"sbackground" => &mut self.theme.sbackground,
			"sborder" => &mut self.theme.sborder,
			"font" => &mut self.theme.font,
			"caret" => &mut self.theme.caret,
			"selection" => &mut self.theme.selection,
			"search" => &mut self.theme.search,
			"cursorline" => &mut self.theme.cursorline,
			"matchbracket" => &mut self.theme.matchbracket,
			"modeedit" => &mut self.theme.modeedit,
			"modecommand" => &mut self.theme.modecommand,
			"modefont" => &mut self.theme.modefont,
			"splash" => &mut self.theme.splash,
			"popup" => &mut self.theme.popup[0],
			"popupselected" => &mut self.theme.popup[1],
			"popupfont" => &mut self.theme.popup[2],
			"error" => &mut self.theme.diag[0],
			"warning" => &mut self.theme.diag[1],
			"info" => &mut self.theme.diag[2],
			"hint" => &mut self.theme.diag[3],
			"link" => &mut self.theme.link,
			_ => &mut self.theme.syntax[syntax::GROUPS.iter().position(|g| *g == element)?],
		})
	}
	
	fn file_format(&self) -> &'static str {
		if self.ed.buf.newline() == "\r\n" { "dos" } else { "unix" }
	}

	// The options that say how the current file is written, as in Neovim: they belong to the buffer, and count at the next save.
	fn set_file_option(&mut self, name: &str, value: &str) {
		if self.ed.buf.large() {
			self.cmd = LARGE_FORMAT.to_owned();
			return;
		}
		if self.term().is_some() || self.ed.readonly || is_page(&self.filename) {
			self.cmd = format!("E: {name} is for files, and this is not one");
			return;
		}
		let old = self.ed.buf.format;
		let mut new = old;
		match (name, value) {
			("fileformat" | "ff", "unix" | "dos") => {
				if self.ed.set_crlf(value == "dos") {
					self.text_changed();
				}
				return;
			}
			("fileformat" | "ff", _) => self.cmd = "E: fileformat is unix (LF) or dos (CRLF)".to_owned(),
			("bomb", _) if old.encoding == Encoding::Cp1252 => self.cmd = "E: cp1252 has no BOM".to_owned(),
			("bomb" | "nobomb", _) => new.bom = name == "bomb",
			_ => match Encoding::parse(value) {
				// without a BOM nobody can be sure that a file is UTF-16, and with one some programs do not take it for UTF-8
				Some(e) if e != old.encoding => new = Format { encoding: e, bom: matches!(e, Encoding::Utf16Le | Encoding::Utf16Be) },
				Some(_) => {}
				None => self.cmd = "E: fileencoding is utf-8, utf-16le, utf-16be or ansi (the same as cp1252)".to_owned(),
			},
		}
		if new != old {
			let changed = !self.pristine();          // else there is nothing to save yet
			self.ed.buf.format = new;
			self.dirty |= changed;
			self.swap_stale |= changed;
		}
	}

	fn set(&mut self, arg : &str) {
		let arg = arg.trim();
		// as in Neovim, `ts=4 sw=4 et` sets several. "font My Font.ttf" and "syntax python rust" are one option
		let alone = |w: &str| {
			let name = w.trim_end_matches('?');
			w.split_once('=').is_some_and(|(n, _)| config::TAKES_VALUE.contains(&n)) || config::FLAGS.contains(&name) || config::FLAGS.contains(&name.strip_prefix("no").unwrap_or(name))
		};
		if arg.contains(' ') && arg.split_whitespace().all(alone) {
			for one in arg.split_whitespace() {
				self.set(one);
				if self.cmd.starts_with("E:") {
					return;
				}
			}
			return;
		}
		let (name, value) = arg.split_once('=').filter(|(n, _)| config::TAKES_VALUE.contains(n)).or_else(|| arg.split_once(' ')).unwrap_or((arg, ""));
	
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

		if name.ends_with('?') {
			return self.show_option(name);
		}
		let (flag, on) = match name.strip_prefix("no") {
			Some(flag) if self.flag(flag).is_some() => (flag, false),
			_ => (name, true),
		};
		let Some(state) = self.flag(flag) else { return self.set_option(name, value) };
		*state = on;
		match flag {
			"wrap" if on && self.ed.buf.large() => self.message_log(Message::WrapLarge),
			"lsp" if !on => self.clear_diagnostics(),
			_ => {}
		}
	}

	// `:set name?`
	fn show_option(&mut self, name: &str) {
		let on_or_no = |on: bool, name: &str| if on { name.to_owned() } else { format!("no{name}") };
		self.cmd = match name {
			"tabstop?" | "ts?" => format!("tabstop {}", self.indent.tabstop),
			"shiftwidth?" | "sw?" => format!("shiftwidth {}", self.indent.shiftwidth),
			"softtabstop?" | "sts?" => format!("softtabstop {}", self.indent.softtabstop),
			"expandtab?" | "et?" => on_or_no(self.indent.expandtab, "expandtab"),
			"fileformat?" | "ff?" => format!("fileformat {}", self.file_format()),
			"fileencoding?" | "fenc?" | "bomb?" if self.ed.buf.large() => LARGE_FORMAT.to_owned(),
			"fileencoding?" | "fenc?" => format!("fileencoding {}", self.ed.buf.format.encoding.label()),
			"bomb?" => on_or_no(self.ed.buf.format.bom, "bomb"),
			"hlcount?" => format!("hlcount {}", self.hl_count.map_or("all".to_owned(), |n| n.to_string())),
			"incsearch?" | "is?" => on_or_no(self.inc_search, "incsearch"),
			"scrolloff?" | "so?" => format!("scrolloff {}", self.scrolloff),
			"winborder?" => format!("winborder {}", self.plugins.windows.border.name()),
			"termsize?" => format!("termsize {}", self.panel.rows),
			"number?" => return self.message_log(Message::NumberLines),
			"wrap?" => return self.message_log(Message::WrapState),
			"relativenumber?" | "rnu?" => return self.message_log(Message::RelativeState),
			"cursorline?" | "cul?" => return self.message_log(Message::CursorlineState),
			"matchbracket?" | "mb?" => return self.message_log(Message::MatchbracketState),
			"showtabs?" => return self.message_log(Message::TabsState),
			"splash?" => return self.message_log(Message::SplashState),
			"syntax?" => return self.message_log(Message::SyntaxState),
			"lsp?" => return self.message_log(Message::LspState),
			"lsplog?" => return self.message_log(Message::LsplogState),
			"autosave?" => return self.message_log(Message::AutosaveState),
			"swap?" => return self.message_log(Message::SwapState),
			"autoindent?" | "ai?" => return self.message_log(Message::AutoindentState),
			"autopair?" => return self.message_log(Message::AutopairState),
			"pairs?" => return self.message_log(Message::Pairs),
			"ligatures?" => return self.message_log(Message::LigaturesState),
			"caret?" => return self.message_log(Message::CaretType),
			_ => return self.error_log(Error::UnknownSetArg(name.to_owned())),
		};
	}

	// the options that are more than on or off
	fn set_option(&mut self, name: &str, value: &str) {
		let trimmed = value.trim();
		match name {
			// an optional number limits how far from the caret line the distances are shown; no number = no limit
			"relativenumber" | "rnu" => match trimmed.parse() {
				Ok(n) => (self.relative, self.relative_range) = (true, Some(n)),
				Err(_) if trimmed.is_empty() => (self.relative, self.relative_range) = (true, None),
				Err(_) => self.wrong_argument(trimmed, "relativenumber"),
			},
			"norelativenumber" | "nornu" => self.relative = false,
			"syntax" => {
				self.syntax_on = true;
				self.syntax_only = value.split_whitespace().map(str::to_lowercase).collect();    // none given = every pack
			}
			"nosyntax" => self.syntax_on = false,
			"lsplog" => self.set_lsp_log(true),
			"nolsplog" => self.set_lsp_log(false),
			"autosave" => self.set_interval("autosave", value, AUTOSAVE_DEFAULT, AUTOSAVE_RANGE),
			"noautosave" => self.autosave = None,
			"swap" => self.set_interval("swap", value, SWAP_DEFAULT, SWAP_RANGE),
			"noswap" => self.swap = None,
			"tabstop" | "ts" | "shiftwidth" | "sw" | "softtabstop" | "sts" => match (name, trimmed.parse::<isize>()) {
				("tabstop" | "ts", Ok(n @ 1..=99)) => self.indent.tabstop = n as usize,
				("shiftwidth" | "sw", Ok(n @ 0..=99)) => self.indent.shiftwidth = n as usize,
				("softtabstop" | "sts", Ok(n @ -1..=99)) => self.indent.softtabstop = n,
				_ => self.wrong_argument(trimmed, name),
			},
			"fileformat" | "ff" | "fileencoding" | "fenc" | "bomb" | "nobomb" => self.set_file_option(name, trimmed),
			"pairs" => match parse_pairs(trimmed) {
				Some(p) => self.pairs = p,
				None => self.error_log(Error::BadPairs(trimmed.to_owned())),
			},
			"hlcount" => match trimmed.parse() {
				Ok(n @ 1..) => self.hl_count = Some(n),
				_ if trimmed == "all" => self.hl_count = None,
				_ => self.cmd = "E: hlcount needs a number from 1 up, or all".to_owned(),
			},
			"scrolloff" | "so" => match trimmed.parse() {
				Ok(n) => self.scrolloff = n,
				Err(_) => self.wrong_argument(trimmed, "scrolloff"),
			},
			"noscrolloff" | "noso" => self.scrolloff = 0,
			"caret" => self.set_caret(value),
			"font" => self.set_font(value),
			"home" => self.set_home_dir(value),
			"cfontsize" => self.cmd_font_px = self.parse_font_px(value).unwrap_or(self.cmd_font_px),
			"sfontsize" => self.status_font_px = self.parse_font_px(value).unwrap_or(self.status_font_px),
			"termsize" => match trimmed.parse() {
				Ok(rows @ 1..=200) => self.panel.rows = rows,
				_ => self.wrong_argument(trimmed, "termsize"),
			},
			"winborder" => match plugins::windows::Border::new(trimmed) {
				Some(b) => self.plugins.windows.border = b,
				None => self.wrong_argument(trimmed, "winborder"),
			},
			_ => self.error_log(Error::UnknownSetArg(name.to_owned())),
		}
	}

	fn set_lsp_log(&mut self, on: bool) {
		self.lsp_log = on;
		let path = self.config_dir.join(lsp::LOG_FILE);
		self.lsp.set_log_file(on.then(|| path.clone()));
		if on {
			self.cmd = format!("the language server messages go to {}", path.display());
		}
	}

	fn set_font(&mut self, path : &str) {
		let font_path = self.config_dir.join(FONTS_DIR_NAME).join(path);

		if font_path.is_file(){
			self.font_file = Some(font_path);
			self.font_name = path.to_owned();
		} else {
			self.error_log(Error::NoFontFile(path.to_owned()));
		}
	}
	
	// ---------------------------------------------------------------- buffers

	fn doc_id(&self, i: usize) -> u64 {
		if i == self.cur { self.edit_id } else { self.docs[i].as_ref().map_or(self.edit_id, |d| d.id) }
	}

	fn doc_full(&self, i: usize) -> Option<usize> {
		if i == self.cur { self.full } else { self.docs[i].as_ref()?.full }
	}

	fn doc_name(&self, i: usize) -> String {
		if let Some(p) = self.doc_full(i).and_then(|n| self.panel.get(n)) {
			return p.title();
		}
		let f = self.doc_path(i);
		if f == NO_NAME {
			if Some(self.doc_id(i)) == self.output_id { "[Output]".to_owned() } else { f }
		} else {
			match file_name_of(Path::new(&f)) {
				name if !f.ends_with('/') => name,
				name if name.is_empty() => f,          // the root of a drive
				name => name + "/",                    // a folder (folder.rs)
			}
		}
	}

	fn doc_path(&self, i: usize) -> String {
		if i == self.cur {
			return self.filename.clone();
		}
		self.docs[i].as_ref().map_or_else(|| NO_NAME.to_owned(), |d| d.filename.clone())
	}

	fn doc_dirty(&self, i: usize) -> bool {
		if is_page(&self.doc_path(i)) || self.output_index() == Some(i) {
			return false;      // nothing in it is worth keeping
		}
		if i == self.cur { self.dirty } else { self.docs[i].as_ref().is_some_and(|d| d.dirty) }
	}

	// the current buffer is empty and unnamed, like the one you start with: opening something fills it
	fn pristine(&self) -> bool {
		self.filename == NO_NAME && !self.dirty && self.full.is_none() && self.ed.buf.len_chars() == 0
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
			full: self.full.take(),
		}
	}

	fn put_current(&mut self, d: Doc) {
		self.ed = d.ed;
		self.edit_id = d.id;
		self.filename = d.filename;
		self.dirty = d.dirty;
		self.loading = d.loading;
		self.full = d.full;
		self.swap_stale = false;
		self.show_ls = false;
	}

	fn switch_to(&mut self, i: usize) {
		self.focus_text();     // it is the text that is asked for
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
			self.stop_inc();
			self.autosave_now();
			if self.swap_stale {
				self.write_swap();
			}
		}
	
	
	// a new buffer, which becomes the current one
	fn add_doc(&mut self, d: Doc) {
		self.focus_text();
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
		// the list of a folder that was just left is about to close
		let count = |docs: std::ops::Range<usize>| docs.filter(|&i| !self.is_left_list(i)).count();
		let (index, total) = (count(0..self.cur) + 1, count(0..self.docs.len()));
		self.message_log(Message::Buffer { name, index, total });
	}

	// the buffer that :b and :bd mean: its number in :ls, or its name (an exact file name, or a part of one that only one
	// buffer has). It says so when there is none.
	fn find_buffer(&mut self, arg: &str) -> Option<usize> {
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
				_ => {
					self.error_log(Error::AmbiguousBuffer(arg.to_owned()));
					return None;
				}
			}
		};
		if target.is_none() {
			self.error_log(Error::NoSuchBuffer(arg.to_owned()));
		}
		target
	}

	// :b 2 or :b name
	fn buffer_cmd(&mut self, arg: &str) {
		let arg = arg.trim();
		if !arg.is_empty() {
			let Some(i) = self.find_buffer(arg) else { return };
			self.switch_to(i);
		}
		self.announce_buffer();
	}

	// :bd closes the current buffer, :bd 2 or :bd name that one (the current one stays where it is)
	fn delete_cmd(&mut self, arg: &str, force: bool) {
		let arg = arg.trim();
		if arg.is_empty() {
			return self.close_buffer(force, false);
		}
		let Some(i) = self.find_buffer(arg) else { return };
		if i == self.cur {
			self.focus_text();         // the buffer is meant, not a terminal in the panel
			return self.close_buffer(force, false);
		}
		if let Some(n) = self.doc_full(i) {
			self.end(n);
		} else {
			self.poll_save(true);
			if self.doc_dirty(i) && !force {
				return self.message_log(Message::UnsavedProgress);
			}
			self.remove_doc(i);
		}
		self.announce_buffer();
	}

	// :bn (+1) and :bp (-1), wrapping around
	fn buffer_step(&mut self, delta: isize) {
		let n = self.docs.len() as isize;
		self.switch_to((self.cur as isize + delta).rem_euclid(n) as usize);
		self.announce_buffer();
	}

	// :q closes the buffer (and quits when it was the last one), :bd alone closes it but keeps the app open
	// While a terminal has the keyboard, they close that one.
	fn close_buffer(&mut self, force: bool, quit_on_last: bool) {
		if let Some(p) = self.pane() {
			let (n, full) = (p.n, p.full);
			self.panel.close(n);
			if !full {
				return;
			}
		}
		self.poll_save(true);
		if self.dirty && !force {
			return self.message_log(Message::UnsavedProgress);
		}
		if self.docs.len() == 1 && quit_on_last {
			self.drop_swap();
			self.close = true;
			return;
		}
		let last = self.docs.len() == 1;
		self.remove_doc(self.cur);
		if !last {
			self.announce_buffer();
		}
	}

	// without it, an empty buffer is left if it was the only one
	fn remove_doc(&mut self, i: usize) {
		self.poll_save(true);
		self.event("close", i);
		if i != self.cur {
			self.delete_swap(self.swap_path(&self.doc_path(i), self.doc_id(i)));
			self.plugins.closed.extend(self.docs.remove(i));
			self.cur -= (i < self.cur) as usize;
			return;
		}
		self.cancel_search();
		self.drop_swap();             // closing: nothing left to recover (the buffer is saved, or thrown away on purpose)
		let closed = self.take_current();
		self.plugins.closed.push(closed);
		if self.docs.len() == 1 {
			let empty = Doc { ed: Editor::new(), id: new_id(), filename: NO_NAME.to_owned(), dirty: false, loading: None, full: None };
			self.put_current(empty);
			return;
		}
		self.docs.remove(self.cur);
		self.cur = self.cur.min(self.docs.len() - 1);
		if let Some(d) = self.docs[self.cur].take() {
			self.put_current(d);
		}
	}

	// :wa, stops at the first buffer that cannot be written (and stays on it)
	fn write_all(&mut self, force: bool) -> bool {
		self.poll_save(true);
		let (start, focus) = (self.cur, (self.panel.focus, self.plugins.windows.focus));
		for i in 0..self.docs.len() {
			if !self.doc_dirty(i) {
				continue;
			}
			self.switch_to(i);
			if !self.write_from("", None, force) {
				return false;
			}
		}
		self.switch_to(start);
		(self.panel.focus, self.plugins.windows.focus) = focus;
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
		// them).
	
		fn swap_path(&self, name: &str, id: u64) -> PathBuf {
			let key = if name == NO_NAME {
				format!("noname-{id:016x}")
			} else {
				let mut h = std::collections::hash_map::DefaultHasher::new();
				path_key(Path::new(name)).hash(&mut h);
				format!("{:016x}", h.finish())
			};
			self.config_dir.join("swap").join(format!("{key}.{}.{SWAP_EXT}", std::process::id()))
		}
	
		// for Buffer::save_in_place: where the safety copy of a save goes, and how it starts. It is a swap file of its own, so
		// that a save on a thread does not delete what write_swap wrote meanwhile.
		fn save_copy(&self, path: &Path, format: Format) -> (PathBuf, String) {
			let name = path.to_string_lossy().replace('\\', "/");
			(self.swap_path(&name, 0).with_extension(format!("save.{SWAP_EXT}")), format!("{SWAP_MAGIC}{}\n{name}\n", format.tag()))
		}

		// write the current buffer's text to its swap file
		fn write_swap(&mut self) {
			self.swap_stale = false;
			self.last_swap = Instant::now();
			if self.swap.is_none() || self.ed.buf.large() {
				return;
			}
			let path = self.swap_path(&self.filename, self.edit_id);
			let (name, text) = (self.filename.clone(), self.ed.buf.snapshot());
			self.disk.run(move || {
				if let Some(dir) = path.parent() {
					let _ = fs::create_dir_all(dir);
				}
				let data = format!("{SWAP_MAGIC}{}\n{name}\n{}", text.format.tag(), text.slice_string(0, text.len_chars()));
				let _ = fs::write(&path, data);   // best effort: a swap file is a convenience
			});
		}

		fn delete_swap(&mut self, path: PathBuf) {
			self.disk.run(move || { let _ = fs::remove_file(path); });
		}
	
		// the current buffer is saved or thrown away: its swap file is no longer needed
		fn drop_swap(&mut self) {
			self.delete_swap(self.swap_path(&self.filename, self.edit_id));
			self.swap_stale = false;
		}
	
		// Starts saving the current buffer, if autosave is on and there is something to save. A thread does all of it (only
		// looking at a file can take a while), and typing goes on: poll_save sees how it went.
		fn autosave_now(&mut self) {
			if self.autosave.is_none() || !self.dirty || self.filename == NO_NAME || is_page(&self.filename) || self.ed.buf.large() {
				return;
			}
			self.poll_save(true);        // one at a time
			let (path, text, wake) = (simplify(&self.resolve(&self.filename)), self.ed.buf.snapshot(), self.wake.clone());
			let mut copy = self.ed.buf.snapshot();
			let (safe, head) = self.save_copy(&path, copy.format);
			let (tx, rx) = mpsc::channel();
			std::thread::spawn(move || {
				// only a file that is already on disk: `:e newname` and typing must not make the file by itself (:w does)
				let _ = tx.send(if !path.is_file() {
					Saved::NoFile
				} else if copy.changed_outside(&path) {
					Saved::ChangedOutside
				} else {
					let before = buffer::stamp(&path);
					let result = copy.save_in_place(&path, &safe, &head);
					Saved::Tried { result, before, after: buffer::stamp(&path) }
				});
				wake.now();
			});
			self.save_job = Some(SaveJob { rx, id: self.edit_id, text });
		}

		// Takes in what the autosave thread did. `wait`: until it is done, before anything that saves, reloads or closes
		// the file, or ends Jot.
		fn poll_save(&mut self, wait: bool) {
			let Some(job) = &self.save_job else { return };
			let saved = if wait { job.rx.recv().ok() } else {
				match job.rx.try_recv() {
					Err(mpsc::TryRecvError::Empty) => return,
					done => done.ok(),
				}
			};
			let Some(job) = self.save_job.take() else { return };
			let Some(i) = (0..self.docs.len()).find(|&i| self.doc_id(i) == job.id) else { return };
			let full = PathBuf::from(self.doc_path(i));
			let name = file_name_of(&full);
			let (result, before, after) = match saved {
				None | Some(Saved::NoFile) => return,
				// say so every time until the user decides (:w! or :e!), and stay on for the other files
				Some(Saved::ChangedOutside) => return self.error_log(Error::ChangedOutside(name)),
				Some(Saved::Tried { result, before, after }) => (result, before, after),
			};
			let ed = if i == self.cur { &mut self.ed } else { &mut self.docs[i].as_mut().expect("only the current one is out").ed };
			if result.is_ok() || after != before {
				ed.buf.disk = after;
			}
			let as_saved = ed.buf.same_text(&job.text);          // else something was typed since: that is still unsaved
			if let Err(e) = result {
				self.save_failed(&full, e);
				self.autosave = None;       // do not fail again every few seconds
				self.cmd.push_str(" (autosave is off now)");
				return;
			}
			if as_saved {
				self.delete_swap(self.swap_path(&self.doc_path(i), job.id));
				match &mut self.docs[i] {
					Some(d) => d.dirty = false,
					None => (self.dirty, self.swap_stale) = (false, false),
				}
			}
			self.lsp_flush();
			self.lsp.saved(&self.doc_path(i), &job.text);
			self.event("save", i);
			self.message_log(Message::Autosaved(name));
		}

		fn save_failed(&mut self, full: &Path, e: io::Error) {
			if e.kind() == io::ErrorKind::NotFound {
				let parent = full.parent().map(|p| p.display().to_string()).unwrap_or_default();
				self.error_log(Error::NoSuchFile(parent));
			} else if e.kind() == io::ErrorKind::InvalidData {
				self.cmd = format!("E: {e}");              // a character that the encoding does not have
			} else {
				self.error_log(Error::FileSystemError(e.to_string()));
			}
		}
	
		// called every frame: the timers for swap files and autosave
		fn tick_saves(&mut self, ctx: &Wake) {
			let now = Instant::now();
			if !self.swap_stale {
				self.last_swap = now;
			}
			if !self.dirty {
				self.last_auto = now;
			}
			if self.dirty && (self.swap.is_some() || self.autosave.is_some()) {
				ctx.after(Duration::from_secs(1));   // wake up to check the timers
			}
			if let Some(secs) = self.swap {
				if self.swap_stale && now.duration_since(self.last_swap).as_secs() >= secs {
					self.write_swap();
				}
			}
			// not while a command is being typed: the message would replace it
			if self.mode == Mode::Edit {
				self.poll_save(false);
			}
			if let Some(secs) = self.autosave {
				if self.mode == Mode::Edit && self.save_job.is_none() && self.dirty && now.duration_since(self.last_auto).as_secs() >= secs {
					self.last_auto = now;
					self.autosave_now();
				}
			}
		}
	
		// the swap files a crash left behind: (path of the swap file, path of the file it belongs to, its text)
		fn leftover_swaps(&mut self) -> Vec<(PathBuf, String, Buffer)> {
			self.disk.wait();
			let Ok(entries) = fs::read_dir(self.config_dir.join("swap")) else { return Vec::new() };
			let mut found: Vec<(std::time::SystemTime, PathBuf, String, Buffer)> = Vec::new();
			for e in entries.flatten() {
				let p = e.path();
				if p.extension().is_none_or(|x| x != SWAP_EXT) {
					continue;
				}
				let Ok(bytes) = fs::read(&p) else { continue };
				let text = String::from_utf8_lossy(&bytes).into_owned();
				let mut parts = text.splitn(3, '\n');
				let Some(format) = parts.next().and_then(|l| l.strip_prefix(SWAP_MAGIC)).and_then(Format::from_tag) else { continue };
				let (Some(name), Some(body)) = (parts.next(), parts.next()) else { continue };
				let when = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
				let mut buf = Buffer::from_text(body);
				buf.format = format;
				found.push((when, p.clone(), name.to_owned(), buf));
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
			self.focus_text();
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
			let n = swaps.len();
			for (p, name, buf) in swaps {
				let mut ed = Editor::new();
				ed.load(buf);
				// a file written after its recovery file was changed by another program: :w must ask first
				//  a change from before the last recovery write is not noticed, the recovery file does not say what it was based on
				let saved_at = buffer::stamp(&p).map(|s| s.0);
				ed.buf.disk = buffer::stamp(Path::new(&name)).filter(|s| Some(s.0) <= saved_at);
				let pristine = self.pristine();
				if pristine {
					self.ed = ed;
					self.filename = name.clone();
					self.dirty = true;
				} else {
					self.add_doc(Doc { ed, id: new_id(), filename: name.clone(), dirty: true, loading: None, full: None });
				}
				self.event("open", self.cur);
				self.write_swap();                       // the recovered text is under this session's protection first,
				if self.swap_path(&self.filename, self.edit_id) != p {
					self.delete_swap(p);         // then the old file can go
				}
			}
			self.cmd = format!("{n} buffer{} recovered, not saved yet", if n == 1 { "" } else { "s" });
		}
	
	
	// :tutor / :help: the playground text in an unnamed buffer (the empty one you start with is filled)
	//  no topics (:help set); the index at the top of the text is the table of contents
	// :help name: the page of a plugin, plugins/name/doc/name.txt, as Neovim has them
	fn help(&mut self, arg: &str) {
		let name = arg.trim();
		if name.is_empty() {
			self.open_page(TUTOR_NAME, TUTOR);
			self.cmd = "tutor: the index is at the top, you can try everything, it cannot be saved".to_owned();
			return;
		}
		match self.plugin_help(name) {
			Ok((name, text)) => {
				self.open_page(&format!("{HELP_START}{name}]"), &text);
				self.cmd = format!("help of the plugin {name}, :q closes it");
			}
			Err(e) => self.cmd = format!("E: {e}"),
		}
	}

	fn open_page(&mut self, name: &str, text: &str) {
		self.focus_text();
		self.cancel_search();
		if let Some(i) = (0..self.docs.len()).find(|&i| self.doc_path(i) == name) {
			self.switch_to(i);                   // already open: go to it
		} else {
			let mut ed = Editor::new();
			ed.load(Buffer::from_text(text));
			if self.pristine() {
				self.ed = ed;
				self.filename = name.to_owned();
				self.swap_stale = false;
			} else {
				self.add_doc(Doc { ed, id: new_id(), filename: name.to_owned(), dirty: false, loading: None, full: None });
			}
		}
	}

	// ---------------------------------------------------------------- links in the tutor and the help pages (links.rs)
	// Neovim's tutor#FollowLink: the target is read from the text at the link, *anchor* goes to the line that ends in it
	// (searching on from the link and wrapping round), and :command is typed into the command bar, not run.

	// :follow (and Ctrl+Enter, double click): the link the caret is in
	fn follow_link(&mut self) {
		match self.ed.link_at(self.ed.caret, true) {
			Some(target) => self.follow(&target),
			None => self.error_log(Error::NoLink),
		}
	}

	fn follow(&mut self, target: &str) {
		match links::parse_target(target) {
			links::Target::Anchor(name) => {
				let lines: Vec<String> = (0..self.ed.buf.len_lines()).map(|i| self.ed.buf.line_text(i).into_owned()).collect();
				let from = self.ed.buf.line_col(self.ed.caret).0;
				match links::find_anchor(&lines, from, &name) {
					Some(line) => {
						self.link_back.push((self.edit_id, self.ed.caret));
						self.ed.goto_line(line + 1);
					}
					None => self.error_log(Error::DeadLink(name)),
				}
			}
			links::Target::Command(text) => {
				self.set_mode(Mode::Command);
				self.cmd = text;
			}
			links::Target::Unknown(t) => self.error_log(Error::BadLink(t)),
		}
	}

	// :back: to where the last link was followed from
	fn back_link(&mut self) {
		let here = self.edit_id;
		match self.link_back.iter().rposition(|b| b.0 == here) {
			Some(i) => {
				let (_, at) = self.link_back.remove(i);
				self.ed.jump_to(at);
			}
			None => self.error_log(Error::NoBack),
		}
	}

	// Files handed over by a Jot that was started later: a buffer each. True when there were some: the window comes to the front.
	fn open_incoming(&mut self) -> bool {
		let Some(rx) = &self.inbox else { return false };
		let batches: Vec<Vec<String>> = rx.try_iter().collect();
		if batches.is_empty() {
			return false;
		}
		for file in batches.concat() {
			self.edit(&file, false);
		}
		true
	}

	// :e file opens the file in a buffer of its own (or goes to the buffer that has it);
	// :e reloads the current file, and :e! throws its changes away. A folder is listed (folder.rs)
	fn edit(&mut self, arg: &str, force: bool) {
		self.poll_save(true);
		let arg = arg.trim();
		let reload = arg.is_empty();
		if reload && let Some(t) = self.term() {       // :e in the terminal of a command runs it again
			match (&t.cmd, t.exit()) {
				(Some(cmd), Some(_)) => {
					let cmd = cmd.clone();
					self.rerun(&cmd);
				}
				_ => self.error_log(Error::ShellBusy),
			}
			return;
		}

		if reload && is_page(&self.filename) {           // back to the text as it was written
			let name = self.filename.strip_prefix(HELP_START).and_then(|n| n.strip_suffix(']')).map(str::to_owned);
			match name.map_or(Ok(TUTOR.to_owned()), |n| self.plugin_help(&n).map(|h| h.1)) {
				Ok(text) => self.ed.load(Buffer::from_text(&text)),
				Err(e) => self.cmd = format!("E: {e}"),
			}
			let here = self.edit_id;
			self.link_back.retain(|b| b.0 != here);
			return;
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

		self.focus_text();
		let full = simplify(&self.resolve(&target));

		if target.ends_with(['/', '\\']) || full.is_dir() {
			if let Some(dir) = self.resolve_dir(&target, if force { "e!" } else { "e" }) {
				self.open_folder(&dir, None);
			}
			return;
		}
		self.open_file(&full, reload);
	}

	fn open_file(&mut self, full: &Path, reload: bool) {
		let path = full.to_string_lossy().replace('\\', "/");

		if !reload {
			let key = path_key(full);
			if let Some(i) = (0..self.docs.len()).find(|&i| path_key(Path::new(&self.doc_path(i))) == key) {
				self.switch_to(i);
				return self.announce_buffer();
			}
		}

		let (buf, new_file) = match Buffer::open(full) {
			Ok(b) => (b, false),
			Err(e) if e.kind() == io::ErrorKind::NotFound => (Buffer::new(), true),
			Err(e) => {
				self.error_log(Error::FileSystemError(e.to_string()));
				return;
			}
		};

		let lines = buf.text_lines();
		let bytes = buf.disk.map_or(0, |d| d.1 as usize);      // as it is encoded
		let encoding = buf.format.encoding;

		self.cancel_search();
		// a reload, or the empty unnamed buffer you start with, is filled; anything else gets a buffer of its own
		let pristine = self.pristine();
		if reload || pristine {
			self.ed.load(buf);
			self.filename = path.clone();
			self.dirty = false;
			self.drop_swap();
		} else {
			let mut ed = Editor::new();
			ed.load(buf);
			self.add_doc(Doc { ed, id: new_id(), filename: path.clone(), dirty: false, loading: None, full: None });
		}
		self.event("open", self.cur);

		self.loading = None;
		if self.ed.buf.large() {
			self.message_log(Message::OpenedLarge { path, bytes });
			self.loading = Some(self.cmd.clone());
		} else if new_file {
			self.message_log(Message::NewFile(path));
		} else {
			self.message_log(Message::Opened { path, lines, bytes, encoding });
		}
	}


	#[cfg(test)]
	fn write(&mut self, arg: &str) -> bool {
		self.write_from(arg, None, false)
	}

	// :w, while a terminal has the keyboard: what it shows is saved, and it goes on
	fn write_cmd(&mut self, arg: &str, force: bool) -> bool {
		let screen = self.term().map(|t| Buffer::from_text(&t.text()));
		self.write_from(arg, screen, force)
	}

	// `screen`: the text to save, if it is not the current buffer
	// `force`: also when another program changed the file since it was read or saved, or when the name is taken (:w!)
	fn write_from(&mut self, arg: &str, mut screen: Option<Buffer>, force: bool) -> bool {
		self.poll_save(true);
		let Some((full, unnamed, same_file)) = self.save_target(arg, screen.is_some(), force) else { return false };

		self.cancel_search();   // it holds the file open, and Windows cannot replace an open file
		let before = buffer::stamp(&full);
		let (safe, head) = self.save_copy(&full, screen.as_ref().unwrap_or(&self.ed.buf).format);
		let res = screen.as_mut().unwrap_or(&mut self.ed.buf).save_in_place(&full, &safe, &head);
		let after = buffer::stamp(&full);
		// a save that failed halfway changed the file too, and that was us, not another program
		if (unnamed || same_file) && (res.is_ok() || after != before) {
			self.ed.buf.disk = after;
		}
		if let Err(e) = res {
			self.save_failed(&full, e);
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

		if unnamed || same_file {
			self.event("save", self.cur);
		}

		let buf = screen.as_ref().unwrap_or(&self.ed.buf);
		self.message_log(Message::Written {
			path,
			lines: buf.text_lines(),
			bytes: after.map_or(0, |s| s.1 as usize),
		});
		true
	}

	// Where :w arg saves to, whether that gives the buffer its name, and whether it is the file that it has already. None: it
	// may not be saved there, and the command bar says why. `screen`: it is not the buffer that is saved.
	fn save_target(&mut self, arg: &str, screen: bool, force: bool) -> Option<(PathBuf, bool, bool)> {
		if is_page(&self.filename) && !screen {
			self.error_log(Error::TutorNotSaved);
			return None;
		}
		let arg = arg.trim();
		let unnamed = self.filename == NO_NAME && !screen;

		// No argument: use the current file name. No argument and no name: error.
		let target: String = if !arg.is_empty() {
			arg.to_owned()
		} else if self.filename != NO_NAME && !screen {
			self.filename.clone()
		} else {
			self.error_log(Error::NoFileName);
			return None;
		};

		// A trailing slash means "folder", and PathBuf would hide that, so check the raw text.
		if target.ends_with(['/', '\\']) {
			self.wrong_argument(&target, "w");
			return None;
		}

		// expand ~, fix Windows drives, make relative paths relative to work_dir
		let full = simplify(&self.resolve(&target));

		if full.file_name().is_none() || full.is_dir() {
			self.wrong_argument(&target, "w");
			return None;
		}

		// Are we saving the buffer's own file? Decide before anything changes.
		let same_file = self.filename != NO_NAME && !screen
			&& path_key(&full) == path_key(&simplify(&self.resolve(&self.filename)));

		if same_file && !force && self.ed.buf.changed_outside(&full) {
			self.error_log(Error::ChangedOutside(file_name_of(&full)));
			return None;
		}
		if !same_file && !force && full.exists() {
			self.error_log(Error::FileExists(file_name_of(&full)));
			return None;
		}
		Some((full, unnamed, same_file))
	}

	fn compile_search(&self, pat: &str) -> Result<regex::Regex, regex::Error> {
		compile_pattern(pat, self.ignore_case, self.smart_case)
	}

	// Which regex to paint right now, if any.
	fn highlight_regex(&self) -> Option<&regex::Regex> {
		self.preview().or_else(|| if self.hl_search && !self.hl_off { self.search_re.as_ref() } else { None })
	}

	// the /pattern that is being typed
	fn preview(&self) -> Option<&regex::Regex> {
		self.preview_re.as_ref().filter(|_| self.mode == Mode::Command)
	}

	// ---------------------------------------------------------------- incremental search (:set incsearch), as in Neovim

	// The command bar was edited: go to the first match after the place where the search began, or back to that place when
	// there is none. (Not in a terminal: Enter searches it, as without incsearch.)
	fn inc_typed(&mut self) {
		if !self.inc_search || !self.cmd.starts_with(['/', '?']) || self.term().is_some() {
			self.stop_inc();
			return;
		}
		let forward = self.cmd.starts_with('/');
		let ed = &self.ed;
		let inc = self.inc.get_or_insert_with(|| IncSearch { start: ed.place(), from: ed.caret, stepped: false, found: None });
		if std::mem::take(&mut inc.stepped) && let Some((at, ..)) = inc.found {
			// go on from the match F3 went to, which may still be one: a search does not look at the place it starts from
			inc.from = match forward {
				true if at == 0 => ed.buf.len_chars(),
				true => ed.buf.prev_idx(at),
				false => ed.buf.next_idx(at),
			};
		}
		let from = inc.from;
		self.cancel_search();
		match self.preview_re.clone() {
			Some(re) => self.search_on_thread(re, from, forward, true),      // whatever the size: the next letter is typed meanwhile
			None => self.inc_found(None),
		}
	}

	// F3 / Shift+F3 while the pattern is typed (Ctrl+G / Ctrl+T in Neovim)
	fn inc_step(&mut self, same_direction: bool) {
		let forward = self.cmd.starts_with('/') == same_direction;
		let large = self.ed.buf.large();
		if !large && let Some(job) = self.search_job.take_if(|job| job.inc) && let Ok(found) = job.rx.recv() {
			self.inc_found(found);                               // the step starts where the typed pattern leads to
		}
		let (Some(re), Some(found)) = (self.preview_re.clone(), self.inc.as_ref().and_then(|i| i.found)) else { return };
		self.cancel_search();
		if let Some(inc) = &mut self.inc {
			(inc.stepped, inc.found) = (true, Some(found));      // Enter may come before a large file was searched
		}
		if large {
			return self.search_on_thread(re, found.0, forward, true);
		}
		self.inc_found(self.ed.buf.find(&re, found.0, forward));
	}

	fn inc_found(&mut self, found: Option<(usize, usize, bool)>) {
		let Some(inc) = &mut self.inc else { return };
		inc.found = found;
		match found {
			Some((at, ..)) => self.ed.jump_to(at),
			None => self.ed.go_back(&inc.start),
		}
	}

	// The incremental search is over: the text goes back to where it was. Enter then goes to what was found.
	fn stop_inc(&mut self) -> Option<IncSearch> {
		let inc = self.inc.take()?;
		self.cancel_search();
		self.ed.go_back(&inc.start);
		Some(inc)
	}

	// ... or it stays where it is
	fn inc_stay(&mut self) {
		if self.inc.take().is_some() {
			self.cancel_search();
		}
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

	// Enter after /pattern or ?pattern. An empty pattern reuses the last one.
	fn search(&mut self, pat: &str, forward: bool) {
		let typed = self.preview().is_some_and(|re| re.as_str() == pat);     // else a shortcut runs it
		let inc = self.stop_inc();
		self.set_mode(Mode::Edit);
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
		match inc {
			Some(IncSearch { found: Some(found), .. }) if typed => self.finish_search(Some(found), forward),
			Some(inc) if typed => self.jump_to_match(forward, inc.from),
			_ => self.jump_to_match(forward, self.ed.caret),
		}
	}

	// n (same direction) and N (opposite direction)
	fn search_again(&mut self, same_direction: bool) {
		if self.inc.is_some() {
			return self.inc_step(same_direction);
		}
		if self.search_re.is_none() {
			self.error_log(Error::NoPreviousPattern);
			return;
		}
		self.hl_off = false;
		let forward = if same_direction { self.search_fwd } else { !self.search_fwd };
		self.jump_to_match(forward, self.ed.caret);
	}

	fn jump_to_match(&mut self, forward: bool, from: usize) {
		let Some(re) = self.search_re.clone() else { return; };   // cloning a Regex is cheap
		self.cancel_search();
		if let Some(t) = self.term() {
			if !t.search(&re, forward) {
				self.error_log(Error::PatternNotFound(self.search_pat.clone()));
			}
			return;
		}
		// a large file is searched on another thread, on a frozen copy of the document
		if self.ed.buf.large() {
			self.search_on_thread(re, from, forward, false);
			let prefix = if self.search_fwd { '/' } else { '?' };
			self.cmd = format!("{prefix}{} (searching, Esc cancels)", self.search_pat);
			return;
		}
		let found = self.ed.buf.find(&re, from, forward);
		self.finish_search(found, forward);
	}

	fn search_on_thread(&mut self, re: regex::Regex, from: usize, forward: bool, inc: bool) {
		let (snap, wake) = (self.ed.buf.snapshot(), self.wake.clone());
		let (tx, rx) = mpsc::channel();
		let stop = Arc::new(AtomicBool::new(false));
		let stop2 = stop.clone();
		std::thread::spawn(move || {
			let _ = tx.send(snap.find_until(&re, from, forward, &stop2));
			wake.now();
		});
		self.search_job = Some(SearchJob { rx, stop, forward, inc });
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
		let named = |n: &str| n != NO_NAME && !is_page(n) && !n.is_empty() && !n.ends_with('/');
		let mut files: Vec<(String, &mut Buffer)> = Vec::new();
		if named(&self.filename) {
			files.push((self.filename.clone(), &mut self.ed.buf));
		}
		for d in self.docs.iter_mut().flatten().filter(|d| named(&d.filename)) {
			files.push((d.filename.clone(), &mut d.ed.buf));
		}
		self.lsp.sync(self.lsp_on, &mut files);
	}

	fn poll_lsp(&mut self, ctx: &Wake) {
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
			Event::Diagnostics { path, list } => self.show_diagnostics(&path, &list),
			Event::Definition(locs) => self.go_to_definition(&locs),
			Event::Hover { text, full: true } => {
				self.open_output(":hover");
				self.ed.append(&format!("{}\n", text.trim_end()));
			}
			Event::Hover { text, .. } => {
				let one: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("```")).collect();
				self.cmd = one.join(" ").chars().take(300).collect();
			}
			Event::Format { path, version, edits } => self.apply_format(&path, version, &edits),
			Event::Completion { seq, items } => self.show_completion(seq, items),
			Event::Actions { list, basis } => self.show_actions(list, basis),
			Event::Edit { title, ops, then } => {
				let done = ops.and_then(|ops| self.apply_ops(ops));
				self.lsp_flush();                // what the server does next is about the new text
				self.lsp.edited(then, done.as_ref().err().map(String::as_str));
				self.cmd = match done {
					Ok(what) if title.is_empty() || what.is_empty() => title + &what,
					Ok(what) => format!("{title}: {what}"),
					Err(e) => format!("E: lsp: {e}"),
				};
			}
			Event::Message(m) => self.cmd = m,
			Event::Died(why) => {
				self.clear_diagnostics();
				self.error_log(Error::Lsp(why));
			}
		}
	}

	fn show_diagnostics(&mut self, path: &str, list: &[lsp::RawDiag]) {
		let Some(ed) = self.editor_for(path) else { return };
		let buf = &ed.buf;
		ed.diagnostics = list.iter().filter(|d| d.line < buf.len_lines()).map(|d| {
			let from = buf.col_from_lsp(d.line, d.col0);
			let to = if d.end_line == d.line { buf.col_from_lsp(d.line, d.col1).max(from) } else { usize::MAX };
			editor::Diag { line: d.line, from, to, severity: d.severity, message: d.message.clone() }
		}).collect();
	}

	fn go_to_definition(&mut self, locs: &[lsp::Loc]) {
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

	fn apply_format(&mut self, path: &str, version: i64, edits: &[lsp::RawEdit]) {
		self.lsp_flush();
		if self.lsp.doc_version(path) != Some(version) || lsp::key(&self.filename) != lsp::key(path) {
			self.cmd = "E: lsp: the text changed while the server formatted it, its answer was dropped".to_owned();
			return;
		}
		let b = &self.ed.buf;
		let list = edits.iter().map(|e| (b.idx_from_lsp(e.start.0, e.start.1), b.idx_from_lsp(e.end.0, e.end.1), e.text.clone())).collect();
		if self.ed.apply_edits(list) {
			self.cancel_search();
			self.dirty = true;
			self.swap_stale = true;
			self.cmd = "formatted".to_owned();
		} else {
			self.cmd = "nothing to format".to_owned();
		}
	}

	fn show_completion(&mut self, seq: u64, items: Vec<lsp::CompItem>) {
		let Some((id, start, manual)) = self.comp_for.filter(|_| seq == self.comp_seq) else { return };
		self.comp_for = None;
		if id != self.edit_id || self.mode != Mode::Edit {
			return;
		}
		let n = items.len();
		if !self.ed.open_completion(items, start) && manual {
			self.cmd = if n == 0 {
				"no completions: the server sent none for this place (still loading the project? try again in a moment)".to_owned()
			} else {
				format!("no completions: the server sent {n}, none match what is typed")
			};
		}
	}

	fn show_actions(&mut self, list: Vec<lsp::Action>, basis: lsp::Basis) {
		let asked = self.actions_for.take();
		if self.mode != Mode::Edit {
			return;                       // something is being typed into the command bar
		}
		if asked != Some((self.edit_id, self.ed.caret)) {
			self.cmd = "the cursor moved, so the code actions are not shown".to_owned();
			return;
		}
		self.ed.open_menu(list.iter().map(|a| (a.kind, a.title.clone())));
		self.actions = Some((list, basis));
		self.cmd = "code actions: Up and Down choose, Enter does it, Esc closes the list".to_owned();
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

	// :def, :hover, :hover!, :fmt, :rename, :action: the answer comes in a later frame
	fn lsp_ask(&mut self, req: lsp::Req) {
		if !self.lsp_on {
			return self.error_log(Error::Lsp("it is off (set lsp)".to_owned()));
		}
		if matches!(req, lsp::Req::Format { .. }) && (self.ed.readonly || self.ed.buf.read_only()) {
			return self.error_log(Error::NotEditable);
		}
		self.lsp_flush();
		let pos = self.ed.buf.lsp_position(self.ed.caret);
		match self.lsp.request(req, &self.filename, pos) {
			Ok(()) => self.cmd = "waiting for the language server...".to_owned(),
			Err(e) => self.error_log(Error::Lsp(e)),
		}
	}

	// :rename newname; without a name the old one is put in the command bar, to change it there
	fn rename_cmd(&mut self, name: &str) {
		let old = self.ed.word_here();
		if old.is_empty() {
			self.cmd = "E: put the cursor on the name to change".to_owned();
		} else if name.is_empty() {
			self.set_mode(Mode::Command);
			self.cmd = format!(":rename {old}");
		} else {
			self.lsp_ask(lsp::Req::Rename(name.to_owned()));
		}
	}

	// :action: what the server can do about the selection, or the place of the caret. The list opens when it has answered.
	fn action_cmd(&mut self) {
		let end = self.ed.selection().map_or(self.ed.caret, |s| s.1);
		self.actions_for = Some((self.edit_id, self.ed.caret));
		self.lsp_ask(lsp::Req::Actions { end: self.ed.buf.lsp_position(end) });
	}

	// entry `i` of the list of code actions was chosen
	fn act(&mut self, i: usize) {
		let Some((mut list, basis)) = self.actions.take().filter(|(l, _)| i < l.len()) else { return };
		let action = list.swap_remove(i);
		self.cmd = action.title.clone();
		self.lsp.act(action, basis);
		self.wake.now();
	}

	fn doc_at(&self, path: &str) -> Option<usize> {
		let k = lsp::key(path);
		(0..self.docs.len()).find(|&i| lsp::key(&self.doc_path(i)) == k)
	}

	// Change files the way a language server says, like Neovim: each one is opened in a buffer and not saved, so that :wa
	// keeps the change and Ctrl+Z in a buffer takes it back there. Only creating folders and renaming files happens on
	// the disk at once. Everything that can be checked is checked before the first change.
	// Returns what was done, or why nothing was.
	fn apply_ops(&mut self, ops: Vec<lsp::FileOp>) -> Result<String, String> {
		self.poll_save(true);
		self.lsp_flush();
		let (start, focus) = (self.edit_id, (self.panel.focus, self.plugins.windows.focus));
		let done = self.check_ops(&ops).and_then(|_| self.do_ops(ops));
		if let Some(i) = (0..self.docs.len()).find(|&i| self.doc_id(i) == start) {
			self.switch_to(i);
		}
		(self.panel.focus, self.plugins.windows.focus) = focus;
		done
	}

	// opens the files too: whether a text can be edited is only known then
	fn check_ops(&mut self, ops: &[lsp::FileOp]) -> Result<(), String> {
		use lsp::FileOp;
		let mut made: Vec<String> = Vec::new();         // files and folders that an earlier step makes
		for op in ops {
			match op {
				FileOp::Edit { path, version, .. } => {
					let k = lsp::key(path);
					if made.iter().any(|m| k == *m || k.starts_with(&format!("{m}/"))) {
						continue;
					}
					let name = file_name_of(Path::new(path));
					let (now, open) = (self.lsp.doc_version(path), self.doc_at(path));
					let unsaved = open.is_some_and(|i| self.doc_dirty(i));
					let same = match version {
						Some(0) => !unsaved,                // the server read it from the disk
						Some(v) => now == Some(*v),
						None => now.is_some() || !unsaved,
					};
					if !same {
						return Err(format!("{name} changed since the server looked at it, so nothing was done. Try again"));
					}
					if open.is_none() && !Path::new(path).is_file() {
						return Err(format!("{name} is to be changed, but there is no such file"));
					}
					self.show_file(path)?;
					if self.ed.readonly || self.ed.buf.read_only() || self.ed.buf.large() {
						return Err(format!("{name} is to be changed too, but it is too large or cannot be edited, so nothing was done"));
					}
				}
				FileOp::Create { path, may_exist } => {
					if !may_exist && (Path::new(path).exists() || self.doc_at(path).is_some()) {
						return Err(format!("{path} exists already, so nothing was done"));
					}
					made.push(lsp::key(path));
				}
				FileOp::Rename { from, to } => {
					// on Windows a name that only changes its case is still the same file
					if lsp::key(from) != lsp::key(to) && (Path::new(to).exists() || self.doc_at(to).is_some()) {
						return Err(format!("{to} exists already, so nothing was done"));
					}
					if !Path::new(from).exists() && self.doc_at(from).is_none() {
						return Err(format!("{from} is to be renamed, but there is no such file"));
					}
					made.push(lsp::key(to));
				}
			}
		}
		Ok(())
	}

	fn do_ops(&mut self, ops: Vec<lsp::FileOp>) -> Result<String, String> {
		use lsp::FileOp;
		let folder_for = |path: &str| Path::new(path).parent().map_or(Ok(()), fs::create_dir_all).map_err(|e| format!("cannot create the folder of {path}: {e}"));
		let (mut count, mut files, mut moved) = (0, Vec::new(), Vec::new());
		for op in ops {
			match op {
				FileOp::Edit { path, edits, .. } => {
					self.show_file(&path)?;
					let list = edits.iter().map(|e| {
						let b = &self.ed.buf;
						(b.idx_from_lsp(e.start.0, e.start.1), b.idx_from_lsp(e.end.0, e.end.1), self.ed.fit_newlines(&e.text))
					}).collect();
					if self.ed.apply_edits(list) {
						count += edits.len();
						if !files.contains(&self.edit_id) {
							files.push(self.edit_id);
						}
						self.text_changed();
					}
				}
				FileOp::Create { path, .. } => {
					if !Path::new(&path).exists() && self.doc_at(&path).is_none() {
						folder_for(&path)?;
						self.show_file(&path)?;
						files.push(self.edit_id);
						self.text_changed();             // :wa is to write it, even if it stays empty
					}
				}
				FileOp::Rename { from, to } => {
					if Path::new(&from).exists() {
						folder_for(&to)?;
						fs::rename(&from, &to).map_err(|e| format!("cannot rename {from}: {e}"))?;
					}
					let (k, inside) = (lsp::key(&from), format!("{}/", lsp::key(&from)));
					for i in 0..self.docs.len() {
						let old = self.doc_path(i);
						if lsp::key(&old) == k || lsp::key(&old).starts_with(&inside) {
							self.switch_to(i);
							self.drop_swap();                  // it has the old name
							self.filename = format!("{to}{}", old.get(from.len()..).unwrap_or(""));
							self.swap_stale = self.dirty;
						}
					}
					moved.push(format!("{} is now {}", file_name_of(Path::new(&from)), file_name_of(Path::new(&to))));
				}
			}
		}
		let s = |n: usize| if n == 1 { "" } else { "s" };
		let mut said = Vec::new();
		if !files.is_empty() {
			said.push(format!("{count} change{} in {} file{}, :wa saves {}", s(count), files.len(), s(files.len()), if files.len() == 1 { "it" } else { "them" }));
		}
		said.extend(moved);
		Ok(said.join(", "))
	}

	// the current buffer was edited, and not by typing
	fn text_changed(&mut self) {
		self.cancel_search();
		self.ed.changed = false;      // taken care of here: this buffer may not be on the screen again until it is saved
		self.dirty = true;
		self.swap_stale = true;
	}

	fn show_file(&mut self, path: &str) -> Result<(), String> {
		self.open_file(Path::new(path), false);
		if lsp::key(&self.filename) == lsp::key(path) { Ok(()) } else { Err(std::mem::take(&mut self.cmd)) }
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
		} else {
			self.open_output(":diag");
			self.ed.append(&format!("{}\n", lines.join("\n")));
		}
	}

	fn diag_step(&mut self, forward: bool) {
		self.cmd = self.ed.goto_diagnostic(forward).unwrap_or_else(|| "no diagnostics".to_owned());
	}

	// :lsp [status|restart|reload|log]
	fn lsp_cmd(&mut self, arg: &str) {
		match arg.trim() {
			"" | "status" => self.cmd = if self.lsp_on { self.lsp.status(&self.filename) } else { "off (set lsp)".to_owned() },
			"restart" => {
				self.lsp.restart();
				self.clear_diagnostics();
				self.cmd = "language servers stopped, they start again when a file needs one".to_owned();
			}
			"log" => match self.lsp.log(&self.filename) {
				Some(log) => {
					self.open_output(":lsp log");
					self.ed.append(&format!("{log}\n"));
				}
				None => self.cmd = "no running language server for this file".to_owned(),
			},
			"reload" => {
				match self.load_servers() {
					Ok(n) => {
						self.clear_diagnostics();
						self.cmd = format!("{n} language server{} in {}", if n == 1 { "" } else { "s" }, lsp::SERVERS_FILE);
					}
					Err(e) => self.cmd = e,        // the servers from before stay
				}
			}
			other => self.wrong_argument(other, "lsp"),
		}
	}

	// ---------------------------------------------------------------- the output buffer

	// The buffer that shows the output, as long as it is still unnamed (saved with :w <name> it is an ordinary file).
	fn output_index(&self) -> Option<usize> {
		let id = self.output_id?;
		(0..self.docs.len()).find(|&i| self.doc_id(i) == id && self.doc_path(i) == NO_NAME)
	}

	// show the output buffer, empty, with the command on its first line
	fn open_output(&mut self, cmd: &str) {
		match self.output_index() {
			Some(i) => self.switch_to(i),
			None => {
				// the empty unnamed buffer you start with is used, otherwise a buffer of its own
				if !self.pristine() {
					self.add_doc(Doc { ed: Editor::new(), id: new_id(), filename: NO_NAME.to_owned(), dirty: false, loading: None, full: None });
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

	// ---------------------------------------------------------------- :r !

	// The output goes below the caret's line when the command ends.
	//  a command that starts others and exits leaves them running (Esc does not reach them), and one that
	// waits for input gets none (stdin is closed). A job object (Windows) or a process group (Unix) would fix the first.
	fn insert_output(&mut self, cmd: &str) {
		if !self.source_stack.is_empty() {
			return self.error_log(Error::ShellInSource);
		}
		if self.shell_job.is_some() {
			return self.error_log(Error::ShellBusy);
		}
		let cmd = if cmd == "!" { self.last_shell.clone() } else { cmd.to_owned() };
		if cmd.is_empty() {
			return self.error_log(Error::ShellUsage);
		}
		if self.ed.buf.read_only() || self.ed.readonly {
			return;
		}
		#[cfg(windows)]                 // else PowerShell writes in the code page of the system, with colors for its errors
		let (program, args) = terminal::shell(&format!("[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false\n{cmd}"));
		#[cfg(not(windows))]
		let (program, args) = terminal::shell(&cmd);
		let spawn = || {
			let (out, to) = io::pipe()?;           // one for both, so that errors come in their place
			let mut c = Command::new(program);
			c.args(args).current_dir(&self.work_dir).stdin(Stdio::null()).stdout(to.try_clone()?).stderr(to);
			#[cfg(windows)]
			std::os::windows::process::CommandExt::creation_flags(c.env("TERM", "dumb").env("NO_COLOR", "1"), 0x0800_0000);   // no console window
			Ok::<_, io::Error>((c.spawn()?, out))      // `c` ends here and its side of the pipe with it, so reading can end
		};
		let (child, out) = match spawn() {
			Ok(started) => started,
			Err(e) => return self.error_log(Error::ShellFailed(e.to_string())),
		};
		let child = Arc::new(Mutex::new(child));
		let (tx, rx) = mpsc::channel();
		let c2 = child.clone();
		std::thread::spawn(move || read_shell(out, &c2, &tx));
		self.last_shell = cmd.clone();
		self.cmd = format!("!{cmd} (running, Esc stops)");
		self.shell_job = Some(ShellJob { rx, child, cmd, insert_into: self.edit_id, collected: String::new() });
	}

	fn cancel_shell(&mut self) {
		if let Some(job) = self.shell_job.take() {
			let _ = job.child.lock().unwrap().kill();   // its thread ends when the pipe closes or its next send fails
		}
	}

	// take what arrived from a running command (called every frame)
	fn poll_shell(&mut self, ctx: &Wake) {
		let Some(job) = &mut self.shell_job else { return };
		let mut done = None;
		loop {
			match job.rx.try_recv() {
				Ok(ShellMsg::Out(t)) => job.collected += &t,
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
		if done.is_none() {
			ctx.after(Duration::from_millis(50));
		}
		if let Some((code, cut)) = done {
			let job = self.shell_job.take().expect("checked above");
			self.finish_shell(job, code, cut);
		}
	}

	fn finish_shell(&mut self, job: ShellJob, code: Option<i32>, cut: bool) {
		let failed = match code {
			_ if cut => format!(" (cut at {} MB)", SHELL_MAX >> 20),
			Some(0) => String::new(),
			Some(c) => format!(" (exit code {c})"),
			None => " (it was stopped)".to_owned(),
		};
		if job.insert_into != self.edit_id {
			return self.error_log(Error::ShellBufferChanged);
		}
		let text = job.collected.trim_end_matches('\n');
		if !text.is_empty() {
			let line = self.ed.buf.line_col(self.ed.caret).0;
			self.ed.jump_to(self.ed.buf.line_end(line));
			self.ed.insert(&format!("\n{text}"));
		}
		self.cmd = format!("!{}: {} lines inserted{failed}", job.cmd, text.lines().count());
	}

	// stop a running background search (the document is about to change, or the user asked)
	fn cancel_search(&mut self) {
		if let Some(inc) = &mut self.inc {
			inc.found = None;
		}
		if let Some(job) = self.search_job.take() {
			job.stop.store(true, Ordering::Relaxed);
		}
	}

	// pick up the result of a background search, if it is ready
	fn poll_search(&mut self) {
		let Some(job) = &self.search_job else { return; };
		let (forward, inc) = (job.forward, job.inc);
		match job.rx.try_recv() {
			Ok(found) => {
				self.search_job = None;
				if inc { self.inc_found(found) } else { self.finish_search(found, forward) }
			}
			Err(mpsc::TryRecvError::Empty) => {}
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
			return self.search(pat, true);
		}
		if let Some(pat) = line.strip_prefix('?') {
			return self.search(pat, false);
		}

		let Some(rest) = line.strip_prefix(':') else {
			self.set_mode(Mode::Edit);             // else the error would be text to edit
			self.error_log(Error::NotACommand);
			return;
		};
		
		let rest = rest.trim();
		let (name, arg) = rest.split_once(' ').unwrap_or((rest, ""));
		if name == "mode" {
			return self.mode_cmd(arg.trim());      // before the command bar is left: it may be where to stay
		}
		self.set_mode(Mode::Edit);

		if let Some(shell) = rest.strip_prefix('!') {
			return self.terminal_cmd(shell.trim());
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
		
		if matches!(name, "w" | "w!" | "wq" | "wq!" | "wa" | "wa!" | "wqa" | "wqa!" | "xa" | "xa!") && self.before_save(line, name, arg) {
			return;
		}
		self.run_command(name, arg);
	}

	fn run_command(&mut self, name: &str, arg: &str) {
		let force = name.ends_with('!');
		match name {
			"w" | "w!" => { self.write_cmd(arg, force); },
			"wq" | "wq!" if self.output_index() == Some(self.cur) || self.in_folder() || self.term().is_some() => self.close_buffer(true, true),   // nothing to write: it just closes
			"wq" | "wq!" => if self.write_from(arg, None, force) { self.close_buffer(false, true); },
			"wa" | "wa!" => { self.write_all(force); },
			"wqa" | "xa" | "wqa!" | "xa!" => if self.write_all(force) { self.close = true; },
			"q" | "q!" => self.close_buffer(force, true),
			"qa" | "qa!" => self.quit_all(force),
			"recover" | "recover!" => self.recover(force),
			"e" | "e!" => self.edit(arg, force),
			"r" => match arg.trim().strip_prefix('!') {
				Some(cmd) => self.insert_output(cmd.trim()),
				None => self.error_log(Error::ShellUsage),
			},
			"cd" => self.change_dir(arg),
			"pwd" => self.message_log(Message::WorkDir),
			"ls" | "buffers" | "files" => self.show_ls = true,
			"b" | "buffer" => self.buffer_cmd(arg),
			"bn" | "bnext" => self.buffer_step(1),
			"bp" | "bprevious" | "bN" => self.buffer_step(-1),
			"bd" | "bdelete" | "bd!" | "bdelete!" => self.delete_cmd(arg, force),
			"term" | "terminal" => self.term_cmd(arg),
			"kill" => self.kill_cmd(arg),

			"match" => if !self.ed.jump_to_partner() { self.error_log(Error::NoMatch) },
			"noh" | "nohlsearch" => self.hl_off = true,
			"comment" | "gc" => self.toggle_comment(),
			"moveup" | "mu" => self.move_lines(false),
			"movedown" | "md" => self.move_lines(true),

			"set" => self.set(arg),
			"syntax" => self.syntax_cmd(arg),
			"color" => self.color(arg),
			"theme" if arg.trim().is_empty() => self.error_log(Error::ThemeUsage),
			"theme" => self.theme(&self.resolve_for_source(arg.trim())),
			"source" if arg.trim().is_empty() => self.error_log(Error::SourceUsage),
			"source" => self.source_cmd(arg.trim()),
			"map" => self.map_cmd(arg),
			"unmap" => self.unmap(arg.trim()),
			"mapclear" => self.keymap.clear(),
			"plugin" | "plugins" => self.plugin_cmd(arg),
			"tutor" | "help" => self.help(arg),
			"follow" => self.follow_link(),
			"back" => self.back_link(),
			_ if self.lsp_command(name, arg) => {}
			_ if self.plugins.has_command(name) => self.call_lua(("command", name, arg.trim())),
			_ => self.error_log(Error::UnknownCommand(name.to_owned())),
		}
	}

	// the commands about language servers; false: it is another one
	fn lsp_command(&mut self, name: &str, arg: &str) -> bool {
		match name {
			"def" | "definition" | "gd" => self.lsp_ask(lsp::Req::Definition),
			"hover" => self.lsp_ask(lsp::Req::Hover { full: false }),
			"hover!" => self.lsp_ask(lsp::Req::Hover { full: true }),
			"fmt" | "format" => self.lsp_ask(lsp::Req::Format { size: self.indent.level(), spaces: self.indent.expandtab }),
			"rename" | "rn" => self.rename_cmd(arg.trim()),
			"action" | "ca" => self.action_cmd(),
			"complete" => self.ed.comp_request = Some(true),
			"diag" => self.diag_list(),
			"dn" => self.diag_step(true),
			"dp" => self.diag_step(false),
			"lsp" => self.lsp_cmd(arg),
			_ => return false,
		}
		true
	}

	fn quit_all(&mut self, force: bool) {
		self.poll_save(true);
		if !force && self.any_dirty() {
			return self.message_log(Message::UnsavedProgress);
		}
		for i in 0..self.docs.len() {      // thrown away on purpose: no recovery files either
			self.delete_swap(self.swap_path(&self.doc_path(i), self.doc_id(i)));
		}
		self.close = true;
	}

	fn toggle_comment(&mut self) {
		let Some(token) = self.comment_token().map(str::to_owned) else {
			return self.error_log(Error::NoCommentToken(self.doc_name(self.cur)));
		};
		if self.ed.toggle_comment_lines(&token) {
			self.cancel_search();
			self.dirty = true;
			self.swap_stale = true;
		}
	}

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
		if self.splash && (self.full.is_some() || self.ed.buf.len_chars() > 0 || self.filename != NO_NAME || self.docs.len() > 1) {
			self.splash = false;
		}
	}
}

// Runs on a thread: what the command of `:r !` writes, and then how it ended.
fn read_shell(mut out: io::PipeReader, child: &Mutex<Child>, tx: &mpsc::Sender<ShellMsg>) {
	let (mut buf, mut pending, mut total) = ([0u8; 8192], Vec::new(), 0u64);
	let mut cut = false;
	while !cut && let Ok(n @ 1..) = out.read(&mut buf) {
		let n = n.min((SHELL_MAX - total) as usize);
		total += n as u64;
		pending.extend_from_slice(&buf[..n]);
		let text = take_text(&mut pending, false);
		if !text.is_empty() && tx.send(ShellMsg::Out(text)).is_err() {
			return;                    // nobody is listening any more (Esc, or the buffer was closed)
		}
		if total >= SHELL_MAX {
			cut = true;
			let _ = child.lock().unwrap().kill();
		}
	}
	let text = take_text(&mut pending, true);
	if !text.is_empty() {
		let _ = tx.send(ShellMsg::Out(text));
	}
	let code = child.lock().unwrap().wait().ok().and_then(|s| s.code());
	let _ = tx.send(ShellMsg::Done { code, cut });
}

// The shortcuts a fresh Jot starts with.  :unmap removes one, :mapclear all of them; there is no
// "back to the defaults" other than restarting, since settings.lua is run on every start.
const DEFAULT_KEYS: &[(&str, &str)] = &[
	("ctrl+s", ":w<CR>"),
	("ctrl+w", ":q<CR>"),
	("ctrl+f", "/"),
	("ctrl+g", ":"),
	("ctrl+h", ":%s/"),
	("ctrl+o", ":e "),
	("ctrl+pageup", ":bp<CR>"),
	("ctrl+pagedown", ":bn<CR>"),
	("ctrl+7", ":comment<CR>"),
	("alt+up", ":mu<CR>"),
	("alt+down", ":md<CR>"),
	("ctrl+backslash", ":term<CR>"),
	("alt+e", ":mode edit<CR>"),
	("alt+c", ":mode command<CR>"),
	("alt+t", ":mode terminal<CR>"),
	("alt+w", ":mode window<CR>"),
];

fn default_keymap() -> Vec<(Vec<Keystroke>, String)> {
	DEFAULT_KEYS.iter().filter_map(|(k, t)| Some((parse_key(k)?, (*t).to_owned()))).collect()
}

// "ctrl+shift+tab", "alt+x", "f5", "ctrl+pagedown", or a chord: "ctrl+k a" is ctrl+k and then a.
// The first step needs ctrl, alt or cmd, unless it is an F key: a bare letter is typing.
fn parse_key(spec: &str) -> Option<Vec<Keystroke>> {
	let steps = spec.split_whitespace().map(parse_step).collect::<Option<Vec<_>>>()?;
	let first = steps.first()?;
	let m = first.modifiers;
	(m.control || m.alt || m.platform || is_f_key(&first.key)).then_some(steps)
}

fn is_f_key(name: &str) -> bool {
	name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=35).contains(&n))
}

fn parse_step(spec: &str) -> Option<Keystroke> {
	let spec = spec.to_lowercase();
	let mut parts: Vec<&str> = spec.split('+').collect();
	let name = parts.pop().filter(|n| !n.is_empty())?;
	let mut m = Modifiers::none();
	for p in parts {
		match p {
			"ctrl" => m.control = true,
			"shift" => m.shift = true,
			"alt" => m.alt = true,
			"cmd" if cfg!(target_os = "macos") => m.platform = true,
			"cmd" => m.control = true,
			_ => return None,
		}
	}
	let key = match KEY_NAMES.iter().find(|(names, _)| names.contains(&name)) {
		Some((_, key)) => *key,
		None if is_f_key(name) || name.chars().count() == 1 => name,
		None => return None,
	};
	Some(Keystroke { modifiers: m, key: key.to_owned(), key_char: None })
}

// "ctrl+shift+g+a" is no key, but "ctrl+shift+g a" may be what was meant
fn chord_form(spec: &str) -> Option<String> {
	let mut out = String::new();
	for part in spec.to_lowercase().split('+') {
		out += part;
		out.push(if matches!(part, "ctrl" | "shift" | "alt" | "cmd") { '+' } else { ' ' });
	}
	Some(out.trim_end().to_owned()).filter(|c| parse_key(c).is_some())
}

// The names a key can be written with in :map (the first is the one Jot shows), and what gpui calls it.
// Letters, digits, other single characters and the F keys are written as they are.
const KEY_NAMES: &[(&[&str], &str)] = &[
	(&["pageup", "pgup"], "pageup"), (&["pagedown", "pgdn"], "pagedown"), (&["up", "arrowup"], "up"), (&["down", "arrowdown"], "down"),
	(&["left", "arrowleft"], "left"), (&["right", "arrowright"], "right"), (&["home"], "home"), (&["end"], "end"),
	(&["escape", "esc"], "escape"), (&["tab"], "tab"), (&["backspace"], "backspace"), (&["enter", "return"], "enter"),
	(&["insert"], "insert"), (&["delete"], "delete"), (&["space"], "space"), (&["plus"], "+"), (&["minus"], "-"), (&["equals", "equal"], "="),
	(&["colon"], ":"), (&["comma"], ","), (&["period"], "."), (&["semicolon"], ";"), (&["backslash"], "\\"), (&["slash"], "/"),
	(&["pipe"], "|"), (&["questionmark"], "?"), (&["exclamationmark"], "!"), (&["openbracket"], "["), (&["closebracket"], "]"),
	(&["opencurlybracket"], "{"), (&["closecurlybracket"], "}"), (&["backtick", "backquote", "grave"], "`"), (&["quote"], "'"),
];

fn key_label(steps: &[Keystroke]) -> String {
	steps.iter().map(step_label).collect::<Vec<_>>().join(" ")
}

fn step_label(k: &Keystroke) -> String {
	let m = k.modifiers;
	let mut s = String::new();
	for (on, name) in [(m.control || m.platform, "ctrl+"), (m.alt, "alt+"), (m.shift, "shift+")] {
		if on {
			s += name;
		}
	}
	s + KEY_NAMES.iter().find(|(_, key)| *key == k.key).map_or(k.key.as_str(), |(names, _)| names[0])
}

fn new_jot() -> Jot {
	Jot {
		// the current buffer, and the others
		ed: Editor::new(), edit_id: new_id(), filename: NO_NAME.to_owned(), dirty: false, loading: None, full: None,
		docs: vec![None], cur: 0, show_ls: false, before_list: 0, output_id: None,
		mode: Mode::Edit,
		close: false,
		inbox: None,
		wake: Wake::default(),
		// the folders; the configuration can change the first two
		work_dir: default_work_dir(), home_dir: default_home_dir(), config_dir: default_config_dir(),
		// the configuration files and plugins
		lua: config::new_lua(), plugins: plugins::Plugins::default(), source_stack: Vec::new(), converted: false,
		keymap: default_keymap(), pending: Vec::new(),
		comments: Vec::new(),
		// the command bar
		cmd: String::new(), history: Vec::new(), hist_pos: None, hist_draft: String::new(),
		hits: Vec::new(), hit_i: None, head: String::new(), show_hits: false, wild_start: 0,
		// how it looks
		theme: Theme::default(),
		font_family: view::DEFAULT_FONT.into(), ligatures: true, font_name: String::new(), font_file: None,
		font_px: 16.0, cmd_font_px: 16.0, status_font_px: 16.0,
		block_caret: true, line_numbers: true, relative: false, relative_range: None, wrap: false,
		matchbracket: false, cursorline: false, scrolloff: 0, showtabs: false,
		splash_on: true, splash: false, splash_text: DEFAULT_SPLASH.to_owned(),
		syntax_on: true, syntax_only: Vec::new(), registry: syntax::Registry::default(),
		// typing
		autoindent: false, indent: editor::Indent::default(),
		autopair: false, pairs: parse_pairs(DEFAULT_PAIRS).unwrap_or_default(),
		// searching
		search_pat: String::new(), search_re: None, preview_re: None, search_fwd: true, search_job: None,
		hl_search: true, hl_count: None, hl_off: false, inc_search: false, inc: None,
		ignore_case: false, smart_case: false,
		// saving; the swap files are off, :set swap turns them on (settings.lua to keep it)
		autosave: None, last_auto: Instant::now(), save_job: None,
		swap: None, last_swap: Instant::now(), swap_stale: false, disk: Disk::default(),
		// terminals, and programs
		panel: Panel::default(), shell_job: None, last_shell: String::new(),
		// language servers
		lsp: lsp::Lsp::default(), lsp_on: true, lsp_log: false,
		comp_seq: 0, comp_for: None, actions_for: None, actions: None,
		// the tutor
		link_back: Vec::new(),
	}
}

fn main() {
	println!("Starting Jot - Rust edition");

	// Files to open (a double click or "Open with" passes them), as absolute paths: the Jot that gets them
	// may have another working folder. A Jot that is already running takes them and this one ends here.
	let files: Vec<PathBuf> = std::env::args_os().skip(1).map(|a| std::path::absolute(&a).unwrap_or_else(|_| a.into())).collect();
	let server = match instance::claim(&default_config_dir(), &files) {
		instance::Claim::Forwarded => return,
		instance::Claim::Server(listener, token) => Some((listener, token)),
		instance::Claim::Alone => None,
	};

	let mut jot = new_jot();
	
	println!("config: {}", jot.config_dir.display());   // so you can find the folder
	jot.load_config();
	let note = (jot.cmd.starts_with("E:") || jot.converted).then(|| jot.cmd.clone());
	for f in &files {
		jot.edit(&f.to_string_lossy(), false);
	}
	if let Some(n) = note {
		jot.cmd = n;         // opening a file has something to say too, but this is said only once
	}
	jot.start_screen(files.is_empty());
	jot.check_swaps();       // after the files: its message about leftover swap files is the one to see
	
	view::open(jot, server);
}

#[cfg(test)]
mod tests;