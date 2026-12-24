//! What Zen keeps on disk about its open tabs: Accessibility gives neither their favicons nor
//! their pages. The session file Zen saves every few seconds
//! (`sessionstore-backups/recovery.jsonlz4`) has each tab's `zenSyncId`, the DOM id the tab
//! has in the AX tree, its favicon as a data URI, when it was last used, whether its page is
//! loaded, and its URL. That URL names the image Zen may have saved of the page for its own
//! Ctrl+Tab panel. Read only when a tab list opens, and the session parsed again only once
//! the file changed. Nothing of Zen's is written.

use crate::ffi::CC_MD5;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSJSONReadingOptions, NSJSONSerialization, NSNumber, NSString,
};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// A tab in the session file.
#[derive(Debug, Default, PartialEq)]
struct Saved {
    /// Its favicon, a data URI.
    icon: Option<String>,
    /// The page it shows.
    url: Option<String>,
    /// Its page is loaded, going by `requestedIndex`: Zen writes that only with a history
    /// read from a live page, and a tab restored but not yet opened has none. Wrong for a
    /// tab loaded and later discarded to save memory, which keeps it.
    loaded: bool,
    pinned: bool,
    /// When it was last shown, in ms since 1970.
    used: Option<f64>,
}

/// The session file as it was at `saved`.
pub struct Session {
    path: PathBuf,
    saved: SystemTime,
    /// Where Zen saves page images for this session's profile.
    thumbs: PathBuf,
    tabs: HashMap<String, Saved>,
}

static LAST: Mutex<Option<Arc<Session>>> = Mutex::new(None);

/// How a tab stands: what decides whether it is listed, and where.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    /// Its page is loaded.
    pub loaded: bool,
    pub pinned: bool,
    /// When it was last shown, in ms since 1970.
    pub used: Option<f64>,
}

/// The newest session file of any Zen profile, parsed again only if it changed. `None` if
/// there is none or it cannot be read.
pub fn session() -> Option<Arc<Session>> {
    let library = Path::new(&std::env::var_os("HOME")?).join("Library");
    let (path, saved) = newest_session(&library)?;
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let fresh = last
        .as_ref()
        .is_some_and(|s| s.path == path && s.saved == saved);
    if !fresh {
        // The old one goes first, so two are never held.
        *last = None;
        let json = mozlz4(&std::fs::read(&path).ok()?)?;
        *last = Some(Arc::new(Session {
            thumbs: thumbnails_dir(&library, &path)?,
            tabs: tabs_by_id(&json),
            path,
            saved,
        }));
    }
    last.clone()
}

impl Session {
    /// How the tab with this `zenSyncId` stands, as far as the file knows it.
    pub fn state(&self, id: &str) -> State {
        self.tabs
            .get(id)
            .map(|t| State {
                loaded: t.loaded,
                pinned: t.pinned,
                used: t.used,
            })
            .unwrap_or_default()
    }

    /// The encoded bytes of a tab's favicon.
    pub fn icon(&self, id: &str) -> Option<Vec<u8>> {
        data_uri(self.tabs.get(id)?.icon.as_ref()?)
    }

    /// The image of the page a tab shows, if Zen saved one.
    pub fn thumb(&self, id: &str) -> Option<PathBuf> {
        let url = self.tabs.get(id)?.url.as_ref()?;
        let path = self.thumbs.join(thumbnail_name(url));
        path.is_file().then_some(path)
    }
}

/// The most recently saved `recovery.jsonlz4` under Zen's profiles, with its time.
fn newest_session(library: &Path) -> Option<(PathBuf, SystemTime)> {
    std::fs::read_dir(library.join("Application Support/zen/Profiles"))
        .ok()?
        .filter_map(|e| {
            let path = e.ok()?.path().join("sessionstore-backups/recovery.jsonlz4");
            let saved = std::fs::metadata(&path).ok()?.modified().ok()?;
            Some((path, saved))
        })
        .max_by_key(|(_, saved)| *saved)
}

/// Where Zen saves page images for the profile that `session` belongs to: a folder of the
/// same name under Caches.
fn thumbnails_dir(library: &Path, session: &Path) -> Option<PathBuf> {
    let profile: &OsStr = session.parent()?.parent()?.file_name()?;
    Some(
        library
            .join("Caches/zen/Profiles")
            .join(profile)
            .join("thumbnails"),
    )
}

/// The file name Zen saves the image of the page at `url` under: the MD5 of the URL, in hex.
fn thumbnail_name(url: &str) -> String {
    let mut digest = [0u8; 16];
    unsafe { CC_MD5(url.as_ptr().cast(), url.len() as u32, digest.as_mut_ptr()) };
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    hex + ".png"
}

/// Every open tab with a `zenSyncId`, by it, from session JSON. Zen can show one tab in
/// several windows, each with a copy under the same id: the loaded one counts, or else the
/// one used last.
fn tabs_by_id(json: &[u8]) -> HashMap<String, Saved> {
    let mut out: HashMap<String, Saved> = HashMap::new();
    // Closed windows and tabs and the cookies are most of the file, and not wanted.
    let Some(windows) = member(json, "windows") else {
        return out;
    };
    let data = NSData::with_bytes(windows);
    let Ok(windows) =
        NSJSONSerialization::JSONObjectWithData_options_error(&data, NSJSONReadingOptions::empty())
    else {
        return out;
    };
    for window in list(Some(&windows)) {
        for tab in list(get(&window, "tabs").as_deref()) {
            let Some(id) = text(get(&tab, "zenSyncId")) else {
                continue;
            };
            let number = |key| Some(get(&tab, key)?.downcast_ref::<NSNumber>()?.doubleValue());
            let saved = Saved {
                icon: text(get(&tab, "image")),
                url: current_url(&tab),
                loaded: get(&tab, "requestedIndex").is_some(),
                pinned: number("pinned") == Some(1.0),
                used: number("lastAccessed"),
            };
            let rank = |s: &Saved| (s.loaded, s.used);
            if out.get(&id).is_none_or(|old| rank(&saved) > rank(old)) {
                out.insert(id, saved);
            }
        }
    }
    out
}

/// The JSON text of member `key` of the object `json`, which is not parsed beyond finding
/// it. `None` if it is not there or cut short.
fn member<'a>(json: &'a [u8], key: &str) -> Option<&'a [u8]> {
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    // Where the current member's name or value started, and whether its name is `key`.
    let (mut start, mut wanted) = (0, false);
    for (i, &b) in json.iter().enumerate() {
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth == 1 {
                    start = i + 1;
                }
            }
            b':' if depth == 1 => {
                let name = json[start..i].trim_ascii();
                wanted = name.strip_prefix(b"\"").and_then(|n| n.strip_suffix(b"\""))
                    == Some(key.as_bytes());
                start = i + 1;
            }
            b',' | b'}' | b']' if depth == 1 => {
                if wanted {
                    return Some(json[start..i].trim_ascii());
                }
                start = i + 1;
                depth -= usize::from(b != b',');
            }
            b'}' | b']' => depth = depth.checked_sub(1)?,
            _ => {}
        }
    }
    None
}

/// The URL of the page a tab shows: of its history `entries`, the one at its 1-based
/// `index`, or the last if it has no index.
fn current_url(tab: &AnyObject) -> Option<String> {
    let entries = list(get(tab, "entries").as_deref());
    let at = match get(tab, "index") {
        Some(i) => usize::try_from(i.downcast_ref::<NSNumber>()?.integerValue()).ok()?,
        None => entries.len(),
    };
    text(get(entries.get(at.checked_sub(1)?)?, "url"))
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
        if len <= off {
            out.extend_from_within(start..start + len);
        } else {
            // The match overlaps what it writes, so copy byte by byte.
            for k in 0..len {
                out.push(out[start + k]);
            }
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
    fn tabs_by_id_reads_every_open_window() {
        let json = br#"{"windows":[
            {"tabs":[{"zenSyncId":"a","image":"data:x;base64,aGk="},{"zenSyncId":"b"}]},
            {"tabs":[{"image":"data:y;base64,aGk="},{"zenSyncId":"c","pinned":true,"requestedIndex":1,"lastAccessed":1798088517045,"index":1,"entries":[{"url":"https://c.example/"}]}]}
        ],"_closedWindows":[{"tabs":[{"zenSyncId":"d","image":"data:w;base64,aGk="}]}]}"#;
        let tabs = tabs_by_id(json);
        let mut ids: Vec<&str> = tabs.keys().map(String::as_str).collect();
        ids.sort();
        assert_eq!(ids, ["a", "b", "c"]);
        assert_eq!(tabs["a"].icon.as_deref(), Some("data:x;base64,aGk="));
        assert_eq!(tabs["b"], Saved::default());
        assert_eq!(tabs["c"].url.as_deref(), Some("https://c.example/"));
        assert!(tabs["c"].loaded && !tabs["a"].loaded);
        assert!(tabs["c"].pinned && !tabs["a"].pinned);
        assert_eq!(tabs["c"].used, Some(1_798_088_517_045.0));
        assert!(tabs_by_id(b"not json").is_empty());
    }

    #[test]
    fn of_a_tab_in_two_windows_the_loaded_copy_counts() {
        let loaded = r#"{"zenSyncId":"a","requestedIndex":1,"lastAccessed":1,"image":"x"}"#;
        let pending = r#"{"zenSyncId":"a","lastAccessed":2,"image":"y"}"#;
        let later = r#"{"zenSyncId":"a","lastAccessed":3,"image":"z"}"#;
        let icon = |first: &str, second: &str| {
            let json = format!(r#"{{"windows":[{{"tabs":[{first}]}},{{"tabs":[{second}]}}]}}"#);
            tabs_by_id(json.as_bytes()).remove("a").unwrap().icon
        };
        assert_eq!(icon(loaded, pending).as_deref(), Some("x"));
        assert_eq!(icon(pending, loaded).as_deref(), Some("x"));
        assert_eq!(icon(pending, later).as_deref(), Some("z"));
        assert_eq!(icon(later, pending).as_deref(), Some("z"));
    }

    #[test]
    fn member_finds_a_top_level_value() {
        let json = br#"{"v":["a",1], "x":{"windows":"no"}, "s":"\"windows\":[", "windows" : [{"t":"]}\\"}] ,"z":1}"#;
        assert_eq!(member(json, "windows"), Some(&br#"[{"t":"]}\\"}]"#[..]));
        assert_eq!(member(json, "v"), Some(&br#"["a",1]"#[..]));
        assert_eq!(member(json, "z"), Some(&b"1"[..]));
        assert_eq!(member(json, "t"), None);
        // Cut short, empty, and not an object.
        assert_eq!(member(br#"{"windows":[{"#, "windows"), None);
        assert_eq!(member(b"{}", "windows"), None);
        assert_eq!(member(b"]", "windows"), None);
    }

    #[test]
    fn current_url_is_the_entry_at_index() {
        let url = |index: &str| {
            let json = format!(
                r#"{{"windows":[{{"tabs":[{{"zenSyncId":"a",{index}
                "entries":[{{"url":"1"}},{{"url":"2"}},{{"url":"3"}}]}}]}}]}}"#
            );
            tabs_by_id(json.as_bytes()).remove("a")?.url
        };
        // After going back once: not the last entry.
        assert_eq!(url(r#""index":2,"#).as_deref(), Some("2"));
        assert_eq!(url(r#""index":1,"#).as_deref(), Some("1"));
        assert_eq!(url("").as_deref(), Some("3"));
        // Out of range either way, or not a number.
        assert_eq!(url(r#""index":0,"#), None);
        assert_eq!(url(r#""index":-1,"#), None);
        assert_eq!(url(r#""index":4,"#), None);
        assert_eq!(url(r#""index":"2","#), None);
    }

    #[test]
    fn thumbnail_name_is_the_md5_of_the_url() {
        // From `md5 -s`.
        assert_eq!(
            thumbnail_name("https://example.com/"),
            "182ccedb33a9e03fbf1079b209da1a31.png"
        );
        assert_eq!(thumbnail_name(""), "d41d8cd98f00b204e9800998ecf8427e.png");
        assert_eq!(
            thumbnail_name("https://example.com/é"),
            "4f84a472496ed6a903146a372c0bb22b.png"
        );
    }

    #[test]
    fn thumbnails_are_in_the_session_files_own_profile() {
        let session = Path::new(
            "/L/Application Support/zen/Profiles/ab.Default (release)/sessionstore-backups/recovery.jsonlz4",
        );
        assert_eq!(
            thumbnails_dir(Path::new("/L"), session).as_deref(),
            Some(Path::new(
                "/L/Caches/zen/Profiles/ab.Default (release)/thumbnails"
            ))
        );
    }
}
