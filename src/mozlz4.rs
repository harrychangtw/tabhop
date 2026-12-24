//! Reads one member out of a Mozilla `mozLz40` JSON file without holding the rest: Zen's
//! session file is megabytes, most of it closed tabs and cookies that come after the part
//! wanted. The file is decoded as it is read, and only until that part is complete.

use std::io::BufRead;
use std::ops::Range;

/// The JSON text of top-level member `key` of the `mozLz40` file `src`: a magic, the decoded
/// size, then one LZ4 block. `None` if the member is not there or the file is malformed or
/// cut short before its end, or larger than `MOST`; what follows it is not checked.
pub fn member(mut src: impl BufRead, key: &str) -> Option<Vec<u8>> {
    let mut head = [0u8; 12];
    src.read_exact(&mut head).ok()?;
    let size = u32::from_le_bytes(head.strip_prefix(b"mozLz40\0")?.try_into().ok()?);
    let mut find = Find::new(key);
    let mut at = None;
    let mut json = lz4_block(src, (size as usize).min(MOST), |out| {
        at = find.advance(out);
        at.is_some()
    })?;
    let at = at?;
    json.truncate(at.end);
    json.drain(..at.start);
    Some(json)
}

/// The most decoded: a damaged file can claim, and grow to, any size. Session files are a
/// few megabytes.
const MOST: usize = 128 << 20;

/// How much more is decoded between two looks at it.
const STEP: usize = 64 * 1024;

/// Decodes one LZ4 block of `size` bytes, or as much of it as it takes for `enough` to be
/// true of the output so far. `None` if it is malformed.
fn lz4_block(
    mut src: impl BufRead,
    size: usize,
    mut enough: impl FnMut(&[u8]) -> bool,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut seen = 0;
    while let Some(token) = byte(&mut src) {
        let lit = length(&mut src, token >> 4)?;
        if out.len() + lit > size {
            return None;
        }
        copy(&mut src, lit, &mut out)?;
        let Some(low) = byte(&mut src) else {
            // The last sequence has no match.
            break;
        };
        let off = u16::from_le_bytes([low, byte(&mut src)?]) as usize;
        let len = length(&mut src, token & 15)? + 4;
        let start = out.len().checked_sub(off).filter(|_| off > 0)?;
        if out.len() + len > size {
            return None;
        }
        if len <= off {
            out.extend_from_within(start..start + len);
        } else {
            // The match overlaps what it writes, so copy byte by byte.
            for k in 0..len {
                out.push(out[start + k]);
            }
        }
        if out.len() - seen >= STEP {
            seen = out.len();
            if enough(&out) {
                return Some(out);
            }
        }
    }
    (enough(&out) || out.len() == size).then_some(out)
}

/// The next byte, `None` at the end.
fn byte(src: &mut impl BufRead) -> Option<u8> {
    let b = *src.fill_buf().ok()?.first()?;
    src.consume(1);
    Some(b)
}

/// A length that starts as a nibble: 15 continues in bytes of 255 until a smaller one.
fn length(src: &mut impl BufRead, nibble: u8) -> Option<usize> {
    let mut n = nibble as usize;
    if n == 15 {
        loop {
            let b = byte(src)?;
            n += b as usize;
            if b != 255 {
                break;
            }
        }
    }
    Some(n)
}

/// Appends the next `n` bytes of `src` to `out`; `None` if there are fewer.
fn copy(src: &mut impl BufRead, mut n: usize, out: &mut Vec<u8>) -> Option<()> {
    while n > 0 {
        let buf = src.fill_buf().ok()?;
        if buf.is_empty() {
            return None;
        }
        let take = n.min(buf.len());
        out.extend_from_slice(&buf[..take]);
        src.consume(take);
        n -= take;
    }
    Some(())
}

/// Finds a top-level member of a JSON object that is still being read. Nothing is parsed
/// but strings and nesting.
struct Find<'a> {
    key: &'a str,
    /// How far it has looked.
    at: usize,
    depth: usize,
    in_string: bool,
    escaped: bool,
    /// Where the current member's name or value started, and whether its name is `key`.
    start: usize,
    wanted: bool,
}

impl<'a> Find<'a> {
    fn new(key: &'a str) -> Find<'a> {
        Find {
            key,
            at: 0,
            depth: 0,
            in_string: false,
            escaped: false,
            start: 0,
            wanted: false,
        }
    }

    /// Goes on through `json`, which holds all it was given before and more. Where the
    /// member's value is, once it is complete.
    fn advance(&mut self, json: &[u8]) -> Option<Range<usize>> {
        while let Some(&b) = json.get(self.at) {
            let i = self.at;
            self.at += 1;
            if self.in_string {
                match b {
                    _ if self.escaped => self.escaped = false,
                    b'\\' => self.escaped = true,
                    b'"' => self.in_string = false,
                    _ => {}
                }
                continue;
            }
            match b {
                b'"' => self.in_string = true,
                b'{' | b'[' => {
                    self.depth += 1;
                    if self.depth == 1 {
                        self.start = i + 1;
                    }
                }
                b':' if self.depth == 1 => {
                    let name = json[self.start..i].trim_ascii();
                    self.wanted = name.strip_prefix(b"\"").and_then(|n| n.strip_suffix(b"\""))
                        == Some(self.key.as_bytes());
                    self.start = i + 1;
                }
                b',' | b'}' | b']' if self.depth == 1 => {
                    if self.wanted {
                        return Some(self.start..i);
                    }
                    self.start = i + 1;
                    self.depth -= usize::from(b != b',');
                }
                b'}' | b']' => self.depth = self.depth.saturating_sub(1),
                _ => {}
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole block, with nothing to stop it early.
    fn lz4(src: &[u8], size: usize) -> Option<Vec<u8>> {
        lz4_block(src, size, |_| false)
    }

    /// `text` as a `mozLz40` file of literals only, and its LZ4 block's length.
    fn file(text: &[u8]) -> Vec<u8> {
        let mut out = b"mozLz40\0".to_vec();
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        let mut n = text.len();
        out.push((n.min(15) as u8) << 4);
        if n >= 15 {
            n -= 15;
            while n >= 255 {
                out.push(255);
                n -= 255;
            }
            out.push(n as u8);
        }
        out.extend_from_slice(text);
        out
    }

    #[test]
    fn lz4_literals_only() {
        // One token: 5 literals, no match (the last sequence).
        assert_eq!(lz4(b"\x50hello", 5).as_deref(), Some(&b"hello"[..]));
    }

    #[test]
    fn lz4_overlapping_match_and_long_lengths() {
        // "ab", then a match at offset 2 of 4 + 15 + 1 = 20 bytes, then literal "!".
        let block = [0x2f, b'a', b'b', 2, 0, 1, 0x10, b'!'];
        let mut want = b"ab".repeat(11);
        want.push(b'!');
        assert_eq!(lz4(&block, 23), Some(want));
        // A match that does not overlap: "abcd" again.
        let block = [0x40, b'a', b'b', b'c', b'd', 4, 0, 0x10, b'!'];
        assert_eq!(lz4(&block, 9).as_deref(), Some(&b"abcdabcd!"[..]));
    }

    #[test]
    fn lz4_rejects_bad_offsets_and_sizes() {
        // Offset 0, and an offset before the start.
        assert!(lz4(&[0x10, b'a', 0, 0, 0x00], 6).is_none());
        assert!(lz4(&[0x10, b'a', 5, 0, 0x00], 6).is_none());
        // More literals than the size, then truncated ones, and a size that does not match.
        assert!(lz4(b"\x50hello", 4).is_none());
        assert!(lz4(b"\x50hel", 5).is_none());
        assert!(lz4(b"\x50hello", 6).is_none());
    }

    #[test]
    fn lz4_stops_once_it_has_enough() {
        // A match of 4 + 15 + 255 * 300 + 0 bytes passes a step; the rest is malformed.
        let mut block = vec![0x1f, b'a', 1, 0];
        block.extend(std::iter::repeat_n(255, 300));
        block.push(0);
        block.extend([0x10, b'b', 0, 0]);
        let out = lz4_block(&block[..], usize::MAX, |out| out.len() > 10);
        assert_eq!(out.map(|o| o.len()), Some(1 + 19 + 255 * 300));
        assert!(lz4(&block, usize::MAX).is_none());
    }

    #[test]
    fn member_needs_the_magic() {
        let whole = file(br#"{"a":1}"#);
        assert_eq!(member(&whole[..], "a").as_deref(), Some(&b"1"[..]));
        assert_eq!(member(&whole[1..], "a"), None);
        assert_eq!(member(&b""[..], "a"), None);
    }

    #[test]
    fn member_finds_a_top_level_value() {
        let json = br#"{"v":["a",1], "x":{"windows":"no"}, "s":"\"windows\":[", "windows" :[{"t":"]}\\"}],"z":1}"#;
        let get = |key| member(&file(json)[..], key);
        assert_eq!(get("windows").as_deref(), Some(&br#"[{"t":"]}\\"}]"#[..]));
        assert_eq!(get("v").as_deref(), Some(&br#"["a",1]"#[..]));
        assert_eq!(get("z").as_deref(), Some(&b"1"[..]));
        assert_eq!(get("t"), None);
        // Cut short, empty, and not an object.
        for json in [&br#"{"windows":[{"#[..], b"{}", b"]", b""] {
            assert_eq!(member(&file(json)[..], "windows"), None);
        }
    }

    #[test]
    fn find_goes_on_where_it_stopped() {
        let json = br#"{"a":"\"","windows":[1,2],"b":0}"#;
        for cut in 0..json.len() {
            let mut find = Find::new("windows");
            let found = find
                .advance(&json[..cut])
                .or_else(|| find.advance(json))
                .map(|r| &json[r]);
            assert_eq!(found, Some(&b"[1,2]"[..]), "cut at {cut}");
        }
    }
}
