// Fuzzy search for the lists of plugins. How good a match is is worked out as in fzy, which Telescope uses too: letters
// that follow each other are best, then the ones at the start of a name or of a word in it.

const NONE: i32 = -1_000_000_000;
const RUN: i32 = 1000;                   // right behind the letter before
const LONGEST: usize = 1024;             // characters; a longer line is only searched from left to right

// "view !test ^src .rs$ 'exact": all of them have to fit
pub struct Pattern(Vec<Word>);

struct Word {
	text: Vec<char>,
	exact: bool,                 // the letters stand together: ' ^ $ and !
	start: bool,
	end: bool,
	not: bool,
	case: bool,                  // it has a capital letter, so capitals count
}

// what is needed for each line, kept so that it is not made anew each time
#[derive(Default)]
pub struct Room {
	line: Vec<char>,
	small: Vec<char>,
	bonus: Vec<i32>,
	last: Vec<i32>,              // the best score when this letter is matched right here
	best: Vec<i32>,              // ... or anywhere up to here
}

impl Pattern {
	pub fn new(text: &str) -> Self {
		Self(text.split_whitespace().filter_map(|w| {
			let not = w.starts_with('!');
			let w = &w[not as usize..];
			let quote = w.starts_with('\'');
			let w = &w[quote as usize..];
			let start = w.starts_with('^');
			let w = &w[start as usize..];
			let end = w.ends_with('$');
			let w = &w[..w.len() - end as usize];
			(!w.is_empty()).then(|| Word { text: w.chars().collect(), exact: not || quote || start || end, start, end, not, case: w.chars().any(char::is_uppercase) })
		}).collect())
	}

	pub fn is_empty(&self) -> bool {
		self.0.is_empty()
	}

	// None: it does not match. `at` gets the characters that do, from 0 and in no order.
	pub fn score(&self, line: &str, room: &mut Room, mut at: Option<&mut Vec<usize>>) -> Option<i32> {
		room.line.clear();
		room.line.extend(line.chars());
		room.small.clear();
		room.small.extend(room.line.iter().map(|&c| small(c)));
		room.bonus.clear();
		let mut total = 0;
		for w in &self.0 {
			let found = if w.exact { w.exact(room, at.as_deref_mut()) } else { w.fuzzy(room, at.as_deref_mut()) };
			total += if w.not { found.is_none().then_some(0)? } else { found? };
		}
		Some(total)
	}
}

fn small(c: char) -> char {
	if c.is_ascii() { c.to_ascii_lowercase() } else { c.to_lowercase().next().unwrap_or(c) }
}

fn bonus(line: &[char], j: usize) -> i32 {
	match if j == 0 { '/' } else { line[j - 1] } {
		'/' | '\\' => 900,
		'-' | '_' | ' ' => 800,
		'.' => 600,
		c if c.is_lowercase() && line[j].is_uppercase() => 700,
		_ => 0,
	}
}

impl Word {
	fn exact(&self, room: &Room, at: Option<&mut Vec<usize>>) -> Option<i32> {
		let hay = if self.case { &room.line } else { &room.small };
		let (n, len) = (self.text.len(), hay.len());
		let last = len.checked_sub(n)?;
		let places = if self.end { last..=last } else if self.start { 0..=0 } else { 0..=last };
		let fits = places.filter(|&j| (!self.start || j == 0) && hay[j..j + n] == self.text[..]);
		let (score, j) = fits.map(|j| (bonus(&room.line, j), j)).max_by_key(|&(b, j)| (b, std::cmp::Reverse(j)))?;
		if !self.not && let Some(at) = at {
			at.extend(j..j + n);
		}
		Some(score + RUN * (n as i32 - 1))
	}

	fn fuzzy(&self, room: &mut Room, at: Option<&mut Vec<usize>>) -> Option<i32> {
		let hay = if self.case { &room.line } else { &room.small };
		let (n, len) = (self.text.len(), hay.len());
		// most lines do not even have the letters
		let mut from = 0;
		let mut simple = Vec::new();
		for c in &self.text {
			from += hay[from..].iter().position(|h| h == c)? + 1;
			if len > LONGEST {
				simple.push(from - 1);
			}
		}
		if len > LONGEST {
			if let Some(at) = at {
				at.append(&mut simple);
			}
			return Some(0);
		}
		if room.bonus.is_empty() {
			room.bonus.extend((0..len).map(|j| bonus(&room.line, j)));
		}
		let (last, best) = (&mut room.last, &mut room.best);
		last.clear();
		last.resize(n * len, NONE);
		best.clear();
		best.resize(n * len, NONE);
		for (i, c) in self.text.iter().enumerate() {
			let gap = if i == n - 1 { 5 } else { 10 };
			let mut before = NONE;
			for j in 0..len {
				let mut here = NONE;
				if hay[j] == *c {
					if i == 0 {
						here = room.bonus[j] - 5 * j as i32;
					} else if j > 0 {
						let k = (i - 1) * len + j - 1;
						here = (best[k] + room.bonus[j]).max(last[k] + RUN);
					}
				}
				before = here.max(before - gap);
				last[i * len + j] = here;
				best[i * len + j] = before;
			}
		}
		if let Some(at) = at {
			let (mut j, mut run) = (len, false);
			for i in (0..n).rev() {
				while j > 0 {
					j -= 1;
					let k = i * len + j;
					if last[k] > NONE / 2 && (run || last[k] == best[k]) {
						run = i > 0 && j > 0 && last[k] == last[k - len - 1] + RUN;
						at.push(j);
						break;
					}
				}
			}
		}
		Some(best[n * len - 1])
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_letters_that_make_the_best_match_are_named() {
		let at = |text: &str, line: &str| {
			let mut at = Vec::new();
			Pattern::new(text).score(line, &mut Room::default(), Some(&mut at)).map(|_| {
				at.sort();
				at
			})
		};
		assert_eq!(at("vwrs", "src/view.rs"), Some(vec![4, 7, 9, 10]));
		assert_eq!(at("vr", "cover/view.rs"), Some(vec![6, 11]));
		assert_eq!(at("wr", "view.rs"), Some(vec![3, 5]));
		assert_eq!(at("ČAJ", "x/čaj"), None);
		assert_eq!(at("čaj", "x/ČAJ"), Some(vec![2, 3, 4]));
		assert_eq!(at("^src .rs$", "src/a.rs"), Some(vec![0, 1, 2, 5, 6, 7]));
		assert_eq!(at("^a.rs$", "ba.rs"), None);
		assert_eq!(at("'iew", "i/view"), Some(vec![3, 4, 5]));
		assert_eq!(at("^src", "a/src"), None);
		assert_eq!(at("a !b", "ab"), None);
		assert_eq!(at("! ^ $ '", "ab"), Some(vec![]));
		assert_eq!(at("ab", &("x".repeat(2000) + "aob")), Some(vec![2000, 2002]));
	}
}
