// The words that open and close blocks in languages without braces, to put a line that starts with a closing word one
// level back while it is typed. Other languages can have an indents.scm for that (syntax/indent.rs).

pub struct Blocks {
	files: &'static str,      // extensions and whole file names, in lowercase
	first: &'static str,      // open a block as the first word of a line
	open: &'static str,       // open one anywhere in it
	close: &'static str,
}

const BLOCKS: &[Blocks] = &[
	Blocks { files: "lua", first: "", open: "then do else repeat function", close: "end else elseif until" },
	Blocks { files: "py pyi", first: "", open: "", close: "else elif except finally" },      // a : at the end opens
	Blocks {
		files: "rb rake gemspec gemfile rakefile cr", open: "do then",
		first: "def class module if unless while until for begin case when in else elsif rescue ensure",
		close: "end else elsif when rescue ensure",
	},
	Blocks { files: "sh bash zsh ksh bashrc zshrc profile", first: "", open: "then do else in", close: "fi done esac else elif" },
	Blocks { files: "fish", first: "if while for function switch case begin else", open: "", close: "end else" },
	Blocks { files: "ex exs", first: "else rescue catch after", open: "do fn", close: "end else rescue catch after" },
	Blocks {
		files: "jl", open: "do",
		first: "function macro if for while begin let module struct mutable try else elseif catch finally quote",
		close: "end else elseif catch finally",
	},
	Blocks {
		files: "vim vimrc", first: "if while for function try else elseif catch finally", open: "",
		close: "endif endwhile endfor endfunction endtry else elseif catch finally",
	},
];

fn has(list: &str, word: &str) -> bool {
	list.split(' ').any(|w| w == word)
}

pub fn of(path: &str) -> Option<&'static Blocks> {
	let file = path.rsplit(['/', '\\']).next().unwrap_or("").to_lowercase();
	let ext = file.rsplit('.').next().unwrap_or("");
	BLOCKS.iter().find(|b| has(b.files, ext))
}

impl Blocks {
	pub fn closes(&self, word: &str) -> bool {
		has(self.close, word)
	}

	// the block that this line opens goes on behind it
	pub fn opens(&self, line: &str) -> bool {
		let line = line.trim();
		let words: Vec<&str> = line.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).collect();
		let (Some(first), Some(last)) = (words.first(), words.last()) else { return line.ends_with(['{', '(', '[']) };
		line.ends_with(['{', '(', '[', ':'])
			|| (has(self.first, first) || words.iter().any(|w| has(self.open, w)))
				&& (!self.closes(last) || has(self.open, last) || has(self.first, last))       // "if x then y end" is closed
	}
}
