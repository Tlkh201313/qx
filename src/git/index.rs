//! Git's index: the tracked files with the size and times they had when git last read them.

use super::Oid;
use std::io::Read;
use std::os::windows::fs::MetadataExt;
use std::path::Path;

/// Past this many files git, which looks at them from several threads, is as fast as this.
const MAX_FILES: usize = 6000;

/// Seconds since 1970 and the nanoseconds after them, cut to 32 bits as the index holds them.
pub(super) type Stamp = (u32, u32);

pub(super) struct Entry {
    pub path: String,
    pub mode: u32,
    pub oid: Oid,
    pub size: u32,
    pub created: Stamp,
    pub modified: Stamp,
}

/// The tree a folder had when it was last written as one; `files` is `None` once something in it changed.
pub(super) struct CachedTree {
    pub files: Option<(usize, Oid)>,
    pub below: Vec<(String, CachedTree)>,
}

pub(super) struct Index {
    /// Sorted by path, byte by byte.
    pub entries: Vec<Entry>,
    pub tree: Option<CachedTree>,
    pub written: Stamp,
}

pub(super) fn stamp(filetime: u64) -> Stamp {
    let since_1970 = filetime.saturating_sub(116_444_736_000_000_000);
    ((since_1970 / 10_000_000) as u32, (since_1970 % 10_000_000) as u32 * 100)
}

impl Index {
    /// `None` for an index with anything in it that this file does not read: a merge in progress, a submodule,
    /// a link, a sparse or split index, version 4.
    pub(super) fn read(file: &Path) -> Option<Index> {
        let mut f = std::fs::File::open(file).ok()?;
        let md = f.metadata().ok()?;
        let mut bytes = Vec::with_capacity(md.len() as usize + 1);
        f.read_to_end(&mut bytes).ok()?;
        // Replaced or rewritten while it was read; git writes a new file, others may not.
        if bytes.len() as u64 != md.len() {
            return None;
        }
        let end = bytes.len().checked_sub(20)?;
        let body = &bytes[..end];
        let word = |at: usize| Some(u32::from_be_bytes(body.get(at..at + 4)?.try_into().ok()?));
        if body.get(..4)? != b"DIRC" || !matches!(word(4)?, 2 | 3) {
            return None;
        }
        let count = word(8)? as usize;
        if count > MAX_FILES {
            return None;
        }
        let mut entries: Vec<Entry> = Vec::with_capacity(count.min(body.len() / 62));
        let mut at = 12;
        for _ in 0..count {
            let flags = u16::from_be_bytes(body.get(at + 60..at + 62)?.try_into().ok()?);
            let mode = word(at + 24)?;
            // The high bits: "assume unchanged", more flags (sparse, intent to add), a side of a merge.
            if flags & 0xf000 != 0 || !matches!(mode, 0o100644 | 0o100755) {
                return None;
            }
            let name = &body[at + 62..];
            let len = name.iter().position(|b| *b == 0)?;
            let path = std::str::from_utf8(&name[..len]).ok()?;
            // Names Windows cannot have a file of.
            if path.is_empty() || path.len() > 230 || path.bytes().any(|b| b < 0x20 || matches!(b, b'\\' | b':' | b'"' | b'*' | b'?' | b'<' | b'>' | b'|' | 0x7f)) {
                return None;
            }
            if entries.last().is_some_and(|e| e.path.as_str() >= path) {
                return None;
            }
            entries.push(Entry {
                path: path.to_string(),
                mode,
                oid: body[at + 40..at + 60].try_into().ok()?,
                size: word(at + 36)?,
                created: (word(at)?, word(at + 4)?),
                modified: (word(at + 8)?, word(at + 12)?),
            });
            at += (62 + len + 8) / 8 * 8;
        }
        let mut tree = None;
        while at < end {
            let (kind, len) = (body.get(at..at + 4)?, word(at + 4)? as usize);
            let data = body.get(at + 8..(at + 8).checked_add(len)?)?;
            match kind {
                b"TREE" => tree = CachedTree::read(&mut &data[data.iter().position(|b| *b == 0)? + 1..], 0),
                // Untracked files git remembers: it answers from these, and may be behind.
                b"UNTR" => return None,
                // A capital first letter: a reader may skip it. The others change what the entries mean.
                [b'A'..=b'Z', ..] => {}
                _ => return None,
            }
            at += 8 + len;
        }
        Some(Index { entries, tree, written: stamp(md.last_write_time()) })
    }

    /// The entries of `among` that lie below `folder` (with a `/` at its end).
    pub(super) fn below(&self, among: std::ops::Range<usize>, folder: &str) -> std::ops::Range<usize> {
        let part = &self.entries[among.clone()];
        let from = part.partition_point(|e| e.path.as_str() < folder);
        let n = part[from..].partition_point(|e| e.path.starts_with(folder));
        among.start + from..among.start + from + n
    }
}

impl CachedTree {
    /// What follows a folder's name: `<files> <folders>\n`, the tree's object, then the folders.
    fn read(rest: &mut &[u8], depth: usize) -> Option<CachedTree> {
        let line = rest.iter().position(|b| *b == b'\n')?;
        let (files, folders) = std::str::from_utf8(&rest[..line]).ok()?.split_once(' ')?;
        let (files, folders): (i64, usize) = (files.parse().ok()?, folders.parse().ok()?);
        *rest = &rest[line + 1..];
        let files = match usize::try_from(files) {
            Ok(n) => {
                let oid = rest.get(..20)?.try_into().ok()?;
                *rest = &rest[20..];
                Some((n, oid))
            }
            Err(_) => None,
        };
        if depth > 200 {
            return None;
        }
        let mut below = Vec::new();
        for _ in 0..folders {
            let end = rest.iter().position(|b| *b == 0)?;
            let name = std::str::from_utf8(&rest[..end]).ok()?.to_string();
            *rest = &rest[end + 1..];
            below.push((name, CachedTree::read(rest, depth + 1)?));
        }
        Some(CachedTree { files, below })
    }
}
