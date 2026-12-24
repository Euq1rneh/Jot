// How a file on disk becomes text and goes back: the 'fileencoding' and 'bomb' of Neovim. The text in a Buffer is
// always Unicode. Whatever decode() accepts, encode() turns into the same bytes again.

use std::io;

use memchr::memchr;
use ropey::Rope;

const BOM: char = '\u{feff}';

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Encoding {
	#[default]
	Utf8,
	Utf16Le,
	Utf16Be,
	Cp1252,
}

use Encoding::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Format {
	pub encoding: Encoding,
	pub bom: bool,            // the file starts with the invisible marker (never with Cp1252, which has none)
}

// 0x80..=0x9F of Windows-1252. The five bytes that mean nothing there stay the control characters of the same number,
// so that they survive a save.
const HIGH: [char; 32] = [
	'€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
	'\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

fn to_cp1252(c: char) -> Option<u8> {
	match c as u32 {
		n @ (0..=0x7f | 0xa0..=0xff) => Some(n as u8),
		_ => HIGH.iter().position(|h| *h == c).map(|i| 0x80 + i as u8),
	}
}

impl Encoding {
	pub fn name(self) -> &'static str {
		match self {
			Utf8 => "utf-8",
			Utf16Le => "utf-16le",
			Utf16Be => "utf-16be",
			Cp1252 => "cp1252",
		}
	}

	// for the command bar: Notepad and other Windows programs call it ANSI
	pub fn label(self) -> &'static str {
		if self == Cp1252 { "cp1252 (ANSI)" } else { self.name() }
	}

	pub fn parse(name: &str) -> Option<Self> {
		match name.to_lowercase().as_str() {
			"utf-8" | "utf8" => Some(Utf8),
			"utf-16le" => Some(Utf16Le),
			"utf-16be" => Some(Utf16Be),
			"cp1252" | "windows-1252" | "ansi" => Some(Cp1252),
			_ => None,
		}
	}
}

impl Format {
	// For the first line of a recovery file: nothing for plain UTF-8, as it was before there were others.
	pub fn tag(self) -> String {
		if self == Self::default() { String::new() } else { format!(" {}{}", self.encoding.name(), if self.bom { " bom" } else { "" }) }
	}

	pub fn from_tag(tag: &str) -> Option<Self> {
		let mut words = tag.split_whitespace();
		let encoding = words.next().map_or(Some(Utf8), Encoding::parse)?;
		Some(Self { encoding, bom: words.next() == Some("bom") })
	}

	// The bytes of the file. An error, before anything is written, when the encoding lacks a character of the text.
	pub fn encode(self, text: &Rope) -> io::Result<Vec<u8>> {
		let mut out = Vec::with_capacity(text.len_bytes() + 3);
		let bom = if self.bom { BOM.encode_utf8(&mut [0; 4]).to_owned() } else { String::new() };
		for s in std::iter::once(bom.as_str()).chain(text.chunks()) {
			match self.encoding {
				Utf8 => out.extend_from_slice(s.as_bytes()),
				Utf16Le => out.extend(s.encode_utf16().flat_map(u16::to_le_bytes)),
				Utf16Be => out.extend(s.encode_utf16().flat_map(u16::to_be_bytes)),
				Cp1252 => for c in s.chars() {
					let Some(b) = to_cp1252(c) else {
						let line = text.byte_to_line(text.chars().take_while(|x| *x != c).map(char::len_utf8).sum()) + 1;
						return Err(io::Error::new(io::ErrorKind::InvalidData, format!("not saved, cp1252 has no '{c}' (line {line}). :set fenc=utf-8 can save it")));
					};
					out.push(b);
				},
			}
		}
		Ok(out)
	}
}

// UTF-16 without a BOM: in most texts one half of nearly every pair of bytes is 0, and the other half never is
fn guess_utf16(bytes: &[u8]) -> Option<Encoding> {
	let head = &bytes[..bytes.len().min(8000) & !1];
	let zeros = |odd: usize| head.iter().skip(odd).step_by(2).filter(|b| **b == 0).count();
	match (zeros(0), zeros(1)) {
		(0, n) if n * 4 > head.len() => Some(Utf16Le),
		(n, 0) if n * 4 > head.len() => Some(Utf16Be),
		_ => None,
	}
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> Option<String> {
	if bytes.len() % 2 != 0 {
		return None;
	}
	char::decode_utf16(bytes.chunks_exact(2).map(|b| unit([b[0], b[1]]))).collect::<Result<_, _>>().ok()
}

// None: not a text, or one in an encoding that Jot does not know. As with the 'fileencodings' of Neovim, a BOM decides,
// then it is UTF-8 if it can be, and Windows-1252 is what is left. A 0 byte is never in that, but it is in most programs and
// pictures.
pub fn decode(bytes: Vec<u8>) -> Option<(String, Format)> {
	let with = |encoding, bom| Format { encoding, bom };
	let marked = match bytes.as_slice() {
		[0xff, 0xfe, 0, 0, ..] => return None,             // UTF-32
		[0xff, 0xfe, ..] => Some(Utf16Le),
		[0xfe, 0xff, ..] => Some(Utf16Be),
		_ => None,
	};
	if let Some(e) = marked.or_else(|| guess_utf16(&bytes)) {
		let body = &bytes[if marked.is_some() { 2 } else { 0 }..];
		let text = utf16(body, if e == Utf16Le { u16::from_le_bytes } else { u16::from_be_bytes });
		if marked.is_some() || text.is_some() {
			return Some((text?, with(e, marked.is_some())));
		}
	}
	match String::from_utf8(bytes) {
		Ok(mut s) => {
			let bom = s.starts_with(BOM);
			if bom {
				s.drain(..BOM.len_utf8());
			}
			Some((s, with(Utf8, bom)))
		}
		Err(e) => {
			let bytes = e.into_bytes();
			if memchr(0, &bytes).is_some() {
				return None;
			}
			let text = bytes.iter().map(|&b| if let 0x80..=0x9f = b { HIGH[b as usize - 0x80] } else { b as char }).collect();
			Some((text, with(Cp1252, false)))
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn files_come_back_byte_for_byte() {
		let units = |s: &str, f: fn(u16) -> [u8; 2]| s.encode_utf16().flat_map(f).collect::<Vec<u8>>();
		let (le, be) = (u16::to_le_bytes, u16::to_be_bytes);
		for (bytes, text, name, bom) in [
			(b"".to_vec(), "", "utf-8", false),
			("aç😀\r\n".as_bytes().to_vec(), "aç😀\r\n", "utf-8", false),
			("\u{feff}aç".as_bytes().to_vec(), "aç", "utf-8", true),
			(units("\u{feff}aç😀日\r\n", le), "aç😀日\r\n", "utf-16le", true),
			(units("\u{feff}aç😀日\r\n", be), "aç😀日\r\n", "utf-16be", true),
			(units("\u{feff}", le), "", "utf-16le", true),
			(units("São João\r\n", le), "São João\r\n", "utf-16le", false),
			(units("São João\r\n", be), "São João\r\n", "utf-16be", false),
			(b"S\xe3o \x80 \x93x\x94\r\n".to_vec(), "São € “x”\r\n", "cp1252", false),
			((1..=255).collect(), "", "cp1252", false),
		] {
			let (got, format) = decode(bytes.clone()).unwrap();
			if !text.is_empty() {
				assert_eq!(got, text);
			}
			assert_eq!((format.encoding.name(), format.bom), (name, bom), "{got:?}");
			assert_eq!(format.encode(&Rope::from_str(&got)).unwrap(), bytes, "{name}");
			assert_eq!((Format::from_tag(&format.tag()), Encoding::parse(name)), (Some(format), Some(format.encoding)));
		}
	}

	#[test]
	fn what_is_not_text_is_refused() {
		for bytes in [&b"\x7fELF\x02\x01\0\0\xff\xfe\x80"[..], b"\xff\xfe\0", b"\xff\xfe\0\0a\0\0\0", b"\xff\xfe\0\xd8"] {
			assert_eq!(decode(bytes.to_vec()), None, "{bytes:?}");
		}
		let cp = Format { encoding: Cp1252, bom: false };
		let e = cp.encode(&Rope::from_str("São\n\n日")).unwrap_err().to_string();
		assert!(e.contains("'日' (line 3)"), "{e}");
	}
}
