// How far a line is indented, from the indents.scm of a language pack. The query files are those of nvim-treesitter,
// and this follows its lua/nvim-treesitter/indent.lua: from the node a line starts in up to the root, every captured
// node on the way adds or takes a level (@indent.begin, .branch, .dedent), says the column (@indent.align, .zero) or
// leaves the line to what is above it (@indent.auto).

use std::collections::{HashMap, HashSet};

use regex::Regex;
use ropey::Rope;
use streaming_iterator::StreamingIterator;
use tree_sitter::{Language, Node, Point, Query, QueryCursor, QueryMatch, QueryPredicate, QueryPredicateArg, QueryProperty, Tree};

use super::Chunks;
use crate::editor::{is_blank, Indent};

const AROUND: usize = 16 << 10;       // bytes looked at on each side of the line: this runs on a key press

// a condition of a pattern that the tree-sitter crate leaves to its user
struct Check {
	capture: u32,
	not: bool,
	what: What,
}

enum What {
	Kind(Vec<String>),
	Parent(Vec<String>),
	Text(Regex),
}

pub struct Indents {
	query: Query,
	src: String,
	checks: Vec<Option<Vec<Check>>>,      // of each pattern; None: it has a condition Jot does not know, and is not used
}

impl Check {
	fn new(p: &QueryPredicate) -> Option<Self> {
		let Some((QueryPredicateArg::Capture(capture), rest)) = p.args.split_first() else { return None };
		let words: Vec<String> = rest.iter().filter_map(|a| match a {
			QueryPredicateArg::String(s) => Some(s.to_string()),
			QueryPredicateArg::Capture(_) => None,
		}).collect();
		let name = p.operator.strip_prefix("not-");
		let what = match name.unwrap_or(&p.operator) {
			"kind-eq?" => What::Kind(words),
			"has-parent?" => What::Parent(words),
			"lua-match?" => What::Text(Regex::new(&words.first()?.replace('%', "\\")).ok()?),     // the patterns in use differ only in that
			_ => return None,
		};
		Some(Self { capture: *capture, not: name.is_some(), what })
	}

	fn holds(&self, m: &QueryMatch, r: &Rope) -> bool {
		m.captures().iter().filter(|c| c.index == self.capture).all(|c| self.not != match &self.what {
			What::Kind(kinds) => kinds.iter().any(|k| k == c.node.kind()),
			What::Parent(kinds) => c.node.parent().is_some_and(|p| kinds.iter().any(|k| k == p.kind())),
			What::Text(re) => re.is_match(&r.byte_slice(c.node.byte_range()).to_string()),
		})
	}
}

// the nodes with a capture of the query, by node id and capture name, and what #set! says there
type Marks<'a> = HashMap<(usize, &'a str), &'a [QueryProperty]>;

impl Indents {
	pub fn new(lang: &Language, src: &str) -> Result<Self, String> {
		let query = Query::new(lang, src).map_err(|e| e.to_string())?;
		let checks = (0..query.pattern_count()).map(|i| query.general_predicates(i).iter().map(Check::new).collect()).collect();
		Ok(Self { query, src: src.to_owned(), checks })
	}

	fn marks<'a>(&'a self, tree: &'a Tree, r: &Rope, row: usize) -> Marks<'a> {
		let (mut marks, mut cur, at) = (Marks::new(), QueryCursor::new(), r.line_to_byte(row));
		cur.set_byte_range(at.saturating_sub(AROUND)..(at + AROUND).min(r.len_bytes()));
		// captures, not matches, as Neovim does: the files count on also getting those of unfinished code
		let mut found = cur.captures(&self.query, tree.root_node(), Chunks(r));
		while let Some((m, i)) = found.next() {
			if self.checks[m.pattern_index].as_ref().is_some_and(|all| all.iter().all(|c| c.holds(m, r))) {
				let c = m.captures()[*i];
				marks.insert((c.node.id(), self.query.capture_names()[c.index as usize]), self.query.property_settings(m.pattern_index));
			}
		}
		marks
	}

	// The column where `row` is to start. None: where the line above it does.
	pub fn column(&self, tree: &Tree, r: &Rope, row: usize, indent: Indent) -> Option<usize> {
		let line = Line { r, row, indent, marks: self.marks(tree, r, row) };
		line.column(tree.root_node())
	}

	// The file may say something about this word: a cheap look, before a key press has the text parsed.
	pub fn names(&self, word: &str) -> bool {
		self.src.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|w| w == word)
	}

	// the same for a line that starts with a closing word, such as end or else; None when that is not what the word is there
	pub fn word_column(&self, tree: &Tree, r: &Rope, row: usize, indent: Indent) -> Option<usize> {
		let line = Line { r, row, indent, marks: self.marks(tree, r, row) };
		let mut node = line.start_node(tree.root_node());
		let at = node?.start_position();
		while let Some(n) = node.filter(|n| n.start_position() == at) {
			if at.row == row && line.mark(n, "indent.branch").is_some() {
				return line.column(tree.root_node());
			}
			node = n.parent();
		}
		None
	}
}

struct Line<'a> {
	r: &'a Rope,
	row: usize,
	indent: Indent,
	marks: Marks<'a>,
}

// what @indent.align says: a column, or so much more or less than the nodes around it
enum Align {
	At(usize),
	By(isize),
}

fn setting<'a>(set: &'a [QueryProperty], key: &str) -> Option<&'a str> {
	set.iter().find(|p| &*p.key == key).map(|p| p.value.as_deref().unwrap_or(""))
}

// the smallest node around a byte of a row
fn node_at<'t>(root: Node<'t>, row: usize, col: usize) -> Option<Node<'t>> {
	root.descendant_for_point_range(Point::new(row, col), Point::new(row, col + 1))
}

impl Line<'_> {
	fn text(&self, row: usize) -> String {
		self.r.line(row).to_string().trim_end_matches(['\r', '\n']).to_owned()
	}

	fn mark(&self, n: Node, name: &str) -> Option<&[QueryProperty]> {
		self.marks.get(&(n.id(), name)).copied()
	}

	// the node the line starts in; for an empty line the one the text above it ends in
	fn start_node<'t>(&self, root: Node<'t>) -> Option<Node<'t>> {
		let first = |row: usize| {
			let text = self.text(row);
			node_at(root, row, text.len() - text.trim_start().len())
		};
		if !self.text(self.row).trim().is_empty() {
			return first(self.row);
		}
		let above = (0..self.row).rev().find(|&l| !self.text(l).trim().is_empty())?;
		let text = self.text(above);
		let mut node = node_at(root, above, text.trim_end().len() - 1)?;
		if node.kind().contains("comment") && node.start_position().row == above && first(above).is_some_and(|f| f.id() != node.id()) {
			let code = text[..node.start_position().column].trim_end().len();       // what is in front of the comment counts
			node = node_at(root, above, code.saturating_sub(1))?;
		}
		if self.mark(node, "indent.end").is_some() { first(self.row) } else { Some(node) }
	}

	fn column(&self, root: Node) -> Option<usize> {
		let mut next = self.start_node(root);
		if next.is_some_and(|n| self.mark(n, "indent.zero").is_some()) {
			return Some(0);
		}
		let (mut sum, level) = (0, self.indent.level() as isize);
		let mut done = HashSet::new();           // rows that gave a level: two brackets opened on one row are one level
		while let Some(n) = next {
			let (from, to) = (n.start_position().row, n.end_position().row);
			let has = |name| self.mark(n, name).is_some();
			if !has("indent.begin") && from < self.row && self.row <= to {
				if has("indent.auto") && !has("indent.align") {
					return None;
				}
				if has("indent.ignore") {
					return Some(0);
				}
			}
			let fresh = !done.contains(&from);
			if fresh && ((has("indent.branch") && from == self.row) || (has("indent.dedent") && from != self.row)) {
				sum -= level;
				done.insert(from);
			}
			let broken = fresh && n.parent().is_some_and(|p| p.has_error());
			if fresh && self.begins(n, broken) {
				sum += level;
				done.insert(from);
			}
			if fresh && from != self.row && (from != to || broken) {
				match self.align(n, broken, sum) {
					Some(Align::At(column)) => return Some(column),
					Some(Align::By(more)) => {
						sum = (sum + more).max(0);
						done.insert(from);
					}
					None => {}
				}
			}
			next = n.parent();
		}
		usize::try_from(sum).ok()
	}

	fn begins(&self, n: Node, broken: bool) -> bool {
		let Some(set) = self.mark(n, "indent.begin") else { return false };
		let (from, to) = (n.start_position().row, n.end_position().row);
		(from != to || broken || setting(set, "indent.immediate").is_some())
			&& (from != self.row || setting(set, "indent.start_at_same_line").is_some())
	}

	// the delimiter that #set! names among the children of a node (the node itself when it names none), and whether
	// nothing but more of them follows it on its row
	fn delimiter<'t>(&self, n: Node<'t>, name: Option<&str>) -> Option<(Node<'t>, bool)> {
		let Some(name) = name else { return Some((n, false)) };
		let d = (0..n.child_count() as u32).filter_map(|i| n.child(i)).find(|c| c.kind() == name)?;
		let end = d.end_position();
		let last = self.text(end.row)[end.column..].chars().all(|c| c.is_whitespace() || name.contains(c));
		Some((d, last))
	}

	// the width of the text in front of a byte of a row
	fn width(&self, row: usize, col: usize) -> usize {
		self.indent.width(&self.text(row)[..col])
	}

	fn align(&self, n: Node, broken: bool, sum: isize) -> Option<Align> {
		let inner = || (0..n.child_count() as u32).filter_map(|i| n.child(i)).find_map(|c| self.mark(c, "indent.align"));
		let set = self.mark(n, "indent.align").or_else(|| broken.then(inner).flatten())?;
		let (open, open_last) = self.delimiter(n, setting(set, "indent.open_delimiter"))?;
		let close = self.delimiter(n, setting(set, "indent.close_delimiter"));
		let level = self.indent.level() as isize;
		let (open, close_last) = (open.start_position(), close.is_some_and(|c| c.1));
		let close = close.map(|c| c.0.start_position().row);
		let closed = close_last && close.is_some_and(|c| c < self.row);      // the line is behind all of it
		let avoid = close == Some(self.row) && open.row != self.row && setting(set, "indent.avoid_last_matching_next").is_some();
		// one more level for a last line that would be as far in as the line after it
		let more = |column: isize| {
			let text = self.text(open.row);
			let start = self.width(open.row, text.len() - text.trim_start_matches(is_blank).len()) as isize;
			if avoid && column <= start + level { level } else { 0 }
		};
		if open_last {
			let by = if closed { 0 } else { level };
			return Some(Align::By(by + more(sum + by)));
		}
		if closed && close != Some(open.row) {
			return Some(Align::By(-level));
		}
		let extra = setting(set, "indent.increment").and_then(|v| v.parse().ok()).unwrap_or(1);
		let column = (self.width(open.row, open.column) + extra) as isize;
		Some(Align::At((column + more(column)) as usize))
	}
}
