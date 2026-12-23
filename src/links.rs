//! Links in the tutor and in the help pages of plugins, the way Neovim's tutor does them. Nothing is stored: the text holds the markup, and
//! everything (what is hidden, what is underlined, where a link goes) is worked out from the text when needed,
//! so editing the tutor never leaves a stale list behind.
//!
//!   [label](*anchor*)     a link to the line that ends in *anchor*
//!   [label](:command)     a link that types the command into the command bar (it does not run it)
//!   ... heading *anchor*  an anchor: the last thing on a line, hidden like the link's brackets
//!
//! Columns are in chars, like everywhere in the editor.

use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

pub struct Link {
    pub whole: Range<usize>,   // `[label](target)`
    pub label: Range<usize>,   // `label`
    pub target: String,
}

#[derive(Default)]
pub struct Scan {
    pub links: Vec<Link>,
    pub anchor: Option<(Range<usize>, String)>,   // `*name*` ending the line, and name
}

impl Scan {
    // what is not drawn: the `[` and the `](target)` of every link, and the anchor
    pub fn hidden(&self) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        for l in &self.links {
            out.push(l.whole.start..l.label.start);
            out.push(l.label.end..l.whole.end);
        }
        out.extend(self.anchor.iter().map(|a| a.0.clone()));
        out.retain(|r| r.start < r.end);
        out.sort_by_key(|r| r.start);
        out
    }
}

fn link_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[(.*?)\]\((.*?)\)").expect("a fixed pattern"))   // Neovim: \[.\{-}\](.\{-})
}

fn anchor_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\*([A-Za-z0-9-]+)\*\s*$").expect("a fixed pattern"))   // Neovim: \*[[:alnum:]-]\+\*
}

pub fn scan(line: &str) -> Scan {
    let mut out = Scan::default();
    if !line.contains("](") && !line.contains('*') {
        return out;      // nearly every line
    }
    let col = |byte: usize| line[..byte].chars().count();
    for c in link_re().captures_iter(line) {
        let (whole, label, target) = (c.get(0).unwrap(), c.get(1).unwrap(), c.get(2).unwrap());
        out.links.push(Link { whole: col(whole.start())..col(whole.end()), label: col(label.start())..col(label.end()), target: target.as_str().to_owned() });
    }
    if let Some(c) = anchor_re().captures(line) {
        let (all, name) = (c.get(0).unwrap(), c.get(1).unwrap());
        let start = col(all.start());
        // not when it is inside a link (`[x](*a*)` ends in `)`, so this only happens for odd text)
        if !out.links.iter().any(|l| l.whole.contains(&start)) {
            out.anchor = Some((start..start + name.as_str().chars().count() + 2, name.as_str().to_owned()));
        }
    }
    out
}

// the link whose text holds column `col`; `whole` false: only its visible label (and the edges of it), for the mouse
pub fn link_at(line: &str, col: usize, whole: bool) -> Option<String> {
    scan(line).links.into_iter()
        .find(|l| if whole { l.whole.contains(&col) } else { l.label.start <= col && col <= l.label.end })
        .map(|l| l.target)
}

pub enum Target {
    Anchor(String),
    Command(String),
    Unknown(String),
}

pub fn parse_target(t: &str) -> Target {
    let t = t.trim();
    if let Some(name) = t.strip_prefix('*').and_then(|r| r.strip_suffix('*')) {
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Target::Anchor(name.to_owned());
        }
    }
    if t.starts_with(':') && t.len() > 1 {
        return Target::Command(t.to_owned());
    }
    Target::Unknown(t.to_owned())
}

// The first line, going on from line `from` and wrapping round, that ends in `*name*`.
pub fn find_anchor<S: AsRef<str>>(lines: &[S], from: usize, name: &str) -> Option<usize> {
    let n = lines.len();
    (1..=n).map(|k| (from + k) % n.max(1)).find(|&i| scan(lines[i].as_ref()).anchor.is_some_and(|a| a.1 == name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TUTOR: &str = include_str!("tutor.txt");

    #[test]
    fn scan_hides_the_markup_and_keeps_the_label() {
        let s = scan("see [Find](*find*) and [set](:set number)");
        assert_eq!(s.links.len(), 2);
        assert_eq!(s.links[0].label, 5..9);
        assert_eq!(s.links[0].whole, 4..18);
        assert_eq!(s.links[0].target, "*find*");
        assert_eq!(s.hidden(), vec![4..5, 9..18, 23..24, 27..41]);
        assert!(scan("plain text, a[1] and (b)").links.is_empty());
    }

    #[test]
    fn anchor_is_the_end_of_a_line() {
        let s = scan("FIND COMMAND *find*");
        assert_eq!(s.anchor, Some((13..19, "find".to_owned())));
        assert_eq!(s.hidden(), vec![13..19]);
        assert!(scan("a *bold* word").anchor.is_none());
        assert!(scan("[x](*find*)").anchor.is_none());
    }

    #[test]
    fn columns_are_chars_not_bytes() {
        let s = scan("é [ü](*a*)");
        assert_eq!(s.links[0].whole, 2..10);
        assert_eq!(s.links[0].label, 3..4);
    }

    #[test]
    fn link_at_uses_the_whole_link_or_only_the_label() {
        let line = "go [here](*a*) now";
        assert_eq!(link_at(line, 3, true).as_deref(), Some("*a*"));     // the hidden [
        assert_eq!(link_at(line, 3, false), None);
        assert_eq!(link_at(line, 4, false).as_deref(), Some("*a*"));
        assert_eq!(link_at(line, 8, false).as_deref(), Some("*a*"));    // the edge after the label
        assert_eq!(link_at(line, 14, true), None);                      // the blank after the link
    }

    #[test]
    fn targets() {
        assert!(matches!(parse_target("*a-b1*"), Target::Anchor(n) if n == "a-b1"));
        assert!(matches!(parse_target(":set number"), Target::Command(_)));
        assert!(matches!(parse_target("**"), Target::Unknown(_)));
        assert!(matches!(parse_target("nothing"), Target::Unknown(_)));
    }

    #[test]
    fn find_anchor_goes_on_from_the_link_and_wraps() {
        let lines = ["top *a*", "link", "mid *b*", "end *a*"];
        assert_eq!(find_anchor(&lines, 1, "a"), Some(3));
        assert_eq!(find_anchor(&lines, 3, "a"), Some(0));
        assert_eq!(find_anchor(&lines, 0, "b"), Some(2));
        assert_eq!(find_anchor(&lines, 0, "zzz"), None);
    }

    // The tutor is edited by hand: this fails when a link points at nothing, an anchor is defined twice,
    // or a section lost its link.
    #[test]
    fn every_link_of_the_tutor_has_its_anchor_exactly_once() {
        let lines: Vec<&str> = TUTOR.lines().collect();
        let mut anchors: Vec<String> = Vec::new();
        let mut targets: Vec<(usize, String)> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            let s = scan(l);
            anchors.extend(s.anchor.map(|a| a.1));
            targets.extend(s.links.into_iter().map(|k| (i + 1, k.target)));
        }
        assert!(targets.len() >= 19, "the index should be links, found only {}", targets.len());
        for (i, a) in anchors.iter().enumerate() {
            assert!(!anchors[..i].contains(a), "anchor *{a}* is defined twice");
        }
        for (line, t) in &targets {
            match parse_target(t) {
                Target::Anchor(name) => assert!(anchors.contains(&name), "line {line}: no anchor *{name}*"),
                Target::Command(_) => {}
                Target::Unknown(t) => panic!("line {line}: a link to '{t}' goes nowhere"),
            }
        }
        for a in &anchors {
            assert!(targets.iter().any(|(_, t)| t.trim() == format!("*{a}*")), "nothing links to *{a}*");
        }
    }
}