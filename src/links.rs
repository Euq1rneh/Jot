//! Help-page links: `[[Heading]]` jumps to the line whose trimmed text equals Heading (case-insensitive).
//! Columns are in chars, lines 0-based. Link spans cover the whole `[[...]]`.

pub struct Link {
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub target: usize,
}

pub fn find_links(text: &str) -> Vec<Link> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = vec![];
    for (i, l) in lines.iter().enumerate() {
        let mut from = 0;
        while let Some(a) = l[from..].find("[[") {
            let a = from + a;
            let Some(b) = l[a + 2..].find("]]") else { break };
            let end = a + 2 + b + 2;
            let label = l[a + 2..end - 2].trim();
            from = end;
            // first match wins; lines containing a link never count as headings
            if let Some(target) = lines.iter().position(|h| !h.contains("[[") && h.trim().eq_ignore_ascii_case(label)) {
                out.push(Link { line: i, start: l[..a].chars().count(), end: l[..end].chars().count(), target });
            }
        }
    }
    out
}

pub fn link_at(links: &[Link], line: usize, col: usize) -> Option<&Link> {
    links.iter().find(|k| k.line == line && (k.start..k.end).contains(&col))
}