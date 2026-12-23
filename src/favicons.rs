//! Zen tabs' favicons, from the session file Zen saves every few seconds
//! (`sessionstore-backups/recovery.jsonlz4`): Accessibility does not show them. Each tab
//! there has its `zenSyncId`, the DOM id the tab has in the AX tree, and its favicon as a
//! data URI. Read only when a tab list opens, and parsed again only once the file changed.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSJSONReadingOptions, NSJSONSerialization, NSString,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// Favicon data URIs by tab id, from the session file as it was at `saved`.
struct Session {
    path: PathBuf,
    saved: SystemTime,
    icons: HashMap<String, String>,
}

static LAST: Mutex<Option<Session>> = Mutex::new(None);

/// The image bytes of each tab in `ids` that has a favicon, from the newest session file
/// of any Zen profile. Empty if there is none or it cannot be read.
pub fn for_tabs(ids: &[String]) -> Vec<(String, Vec<u8>)> {
    let Some((path, saved)) = newest_session() else {
        return Vec::new();
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let fresh = last
        .as_ref()
        .is_some_and(|s| s.path == path && s.saved == saved);
    if !fresh {
        *last = std::fs::read(&path)
            .ok()
            .and_then(|f| mozlz4(&f))
            .map(|json| Session {
                icons: icons_by_id(&json),
                path,
                saved,
            });
    }
    let Some(session) = last.as_ref() else {
        return Vec::new();
    };
    ids.iter()
        .filter_map(|id| {
            let bytes = data_uri(session.icons.get(id)?)?;
            Some((id.clone(), bytes))
        })
        .collect()
}

/// The most recently saved `recovery.jsonlz4` under Zen's profiles, with its time.
fn newest_session() -> Option<(PathBuf, SystemTime)> {
    let home = std::env::var_os("HOME")?;
    let profiles = Path::new(&home).join("Library/Application Support/zen/Profiles");
    std::fs::read_dir(profiles)
        .ok()?
        .filter_map(|e| {
            let path = e.ok()?.path().join("sessionstore-backups/recovery.jsonlz4");
            let saved = std::fs::metadata(&path).ok()?.modified().ok()?;
            Some((path, saved))
        })
        .max_by_key(|(_, saved)| *saved)
}

/// Every open tab's favicon data URI by its `zenSyncId`, from session JSON.
fn icons_by_id(json: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let data = NSData::with_bytes(json);
    let Ok(root) =
        NSJSONSerialization::JSONObjectWithData_options_error(&data, NSJSONReadingOptions::empty())
    else {
        return out;
    };
    for window in list(get(&root, "windows").as_deref()) {
        for tab in list(get(&window, "tabs").as_deref()) {
            if let (Some(id), Some(image)) =
                (text(get(&tab, "zenSyncId")), text(get(&tab, "image")))
            {
                out.insert(id, image);
            }
        }
    }
    out
}

/// `obj[key]`, if `obj` is a JSON object.
fn get(obj: &AnyObject, key: &str) -> Option<Retained<AnyObject>> {
    let dict = obj.downcast_ref::<NSDictionary>()?;
    dict.objectForKey(&NSString::from_str(key))
}

/// The items of a JSON array; none for anything else.
fn list(obj: Option<&AnyObject>) -> Vec<Retained<AnyObject>> {
    obj.and_then(|o| o.downcast_ref::<NSArray>())
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

/// A JSON string's value.
fn text(obj: Option<Retained<AnyObject>>) -> Option<String> {
    Some(obj?.downcast_ref::<NSString>()?.to_string())
}

/// Decodes Mozilla's `mozLz40` format: a magic, the decoded size, then one LZ4 block.
fn mozlz4(file: &[u8]) -> Option<Vec<u8>> {
    let body = file.strip_prefix(b"mozLz40\0")?;
    let size = u32::from_le_bytes(body.get(..4)?.try_into().ok()?) as usize;
    lz4_block(body.get(4..)?, size)
}

/// Decodes one LZ4 block of `size` bytes; `None` if it is malformed.
fn lz4_block(src: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(size);
    let mut i = 0;
    // A length nibble of 15 continues in bytes of 255 until a smaller one.
    let more = |i: &mut usize, mut n: usize| -> Option<usize> {
        if n == 15 {
            loop {
                let b = *src.get(*i)?;
                *i += 1;
                n += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        Some(n)
    };
    while i < src.len() {
        let token = src[i];
        i += 1;
        let lit = more(&mut i, (token >> 4) as usize)?;
        out.extend_from_slice(src.get(i..i.checked_add(lit)?)?);
        i += lit;
        if i == src.len() {
            break;
        }
        let off = u16::from_le_bytes([*src.get(i)?, *src.get(i + 1)?]) as usize;
        i += 2;
        let len = more(&mut i, (token & 15) as usize)? + 4;
        let start = out.len().checked_sub(off).filter(|_| off > 0)?;
        if out.len() + len > size {
            return None;
        }
        // The match may overlap what it writes, so copy byte by byte.
        for k in 0..len {
            out.push(out[start + k]);
        }
    }
    (out.len() == size).then_some(out)
}

/// The bytes of a base64 `data:` URI; `None` for any other URI.
fn data_uri(uri: &str) -> Option<Vec<u8>> {
    let rest = uri.strip_prefix("data:")?;
    let (meta, body) = rest.split_once(',')?;
    meta.ends_with(";base64").then(|| base64(body))?
}

/// Decodes standard base64, padding optional.
fn base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().take_while(|&c| c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lz4_literals_only() {
        // One token: 5 literals, no match (the last sequence).
        assert_eq!(lz4_block(b"\x50hello", 5).as_deref(), Some(&b"hello"[..]));
    }

    #[test]
    fn lz4_overlapping_match_and_long_lengths() {
        // "ab", then a match at offset 2 of 4 + 15 + 1 = 20 bytes, then literal "!".
        let block = [0x2f, b'a', b'b', 2, 0, 1, 0x10, b'!'];
        let mut want = b"ab".repeat(11);
        want.push(b'!');
        assert_eq!(lz4_block(&block, 23), Some(want));
    }

    #[test]
    fn lz4_rejects_bad_offsets_and_sizes() {
        // Offset 0, and an offset before the start.
        assert!(lz4_block(&[0x10, b'a', 0, 0, 0x00], 6).is_none());
        assert!(lz4_block(&[0x10, b'a', 5, 0, 0x00], 6).is_none());
        // Truncated literals, and a size that does not match.
        assert!(lz4_block(b"\x50hel", 5).is_none());
        assert!(lz4_block(b"\x50hello", 6).is_none());
    }

    #[test]
    fn mozlz4_needs_its_magic() {
        let mut file = b"mozLz40\0".to_vec();
        file.extend_from_slice(&5u32.to_le_bytes());
        file.extend_from_slice(b"\x50hello");
        assert_eq!(mozlz4(&file).as_deref(), Some(&b"hello"[..]));
        assert!(mozlz4(&file[1..]).is_none());
    }

    #[test]
    fn base64_decodes_with_and_without_padding() {
        assert_eq!(base64("aGVsbG8=").as_deref(), Some(&b"hello"[..]));
        assert_eq!(base64("aGVsbG8").as_deref(), Some(&b"hello"[..]));
        assert_eq!(base64("+/8=").as_deref(), Some(&[0xfb, 0xff][..]));
        assert!(base64("a b").is_none());
    }

    #[test]
    fn data_uri_takes_base64_data_only() {
        assert_eq!(
            data_uri("data:image/png;base64,aGk=").as_deref(),
            Some(&b"hi"[..])
        );
        assert!(data_uri("data:image/svg+xml,<svg/>").is_none());
        assert!(data_uri("https://example.com/favicon.ico").is_none());
    }

    #[test]
    fn icons_by_id_reads_every_window_and_skips_tabs_without_either() {
        let json = br#"{"windows":[
            {"tabs":[{"zenSyncId":"a","image":"data:x;base64,aGk="},{"zenSyncId":"b"}]},
            {"tabs":[{"image":"data:y;base64,aGk="},{"zenSyncId":"c","image":"data:z;base64,aGk="}]}
        ],"_closedWindows":[{"tabs":[{"zenSyncId":"d","image":"data:w;base64,aGk="}]}]}"#;
        let icons = icons_by_id(json);
        let mut ids: Vec<&str> = icons.keys().map(String::as_str).collect();
        ids.sort();
        assert_eq!(ids, ["a", "c"]);
        assert!(icons_by_id(b"not json").is_empty());
    }
}
