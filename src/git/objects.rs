//! Commits and trees out of `objects/`: loose files and packs, zlib and deltas.

use super::{hex, there, Oid};
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};

/// Past these git runs: it has the caches for it, and a longer look here would cost more than its start.
const MAX_PACKS: usize = 40;
const MAX_OBJECT: usize = 16 << 20;
const MAX_CHAIN: usize = 250;

pub(super) struct Objects {
    dir: PathBuf,
    packs: Vec<Pack>,
    /// Commits a shallow clone ends at: their parents are not here.
    shallow: Vec<Oid>,
    abbrev_len: usize,
}

struct Pack {
    index: File,
    data: File,
    len: u64,
    /// How many objects have a first byte up to this one.
    fan: Vec<u32>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Kind {
    Commit,
    Tree,
    Other,
}

pub(super) struct Commit {
    pub tree: Oid,
    pub parents: Vec<Oid>,
    pub date: u64,
    message: String,
}

impl Commit {
    fn parse(text: &[u8]) -> Option<Commit> {
        let text = String::from_utf8(text.to_vec()).ok()?;
        let (head, message) = text.split_once("\n\n")?;
        let mut lines = head.lines();
        let tree = super::unhex(lines.next()?.strip_prefix("tree ")?)?;
        let (mut parents, mut date) = (Vec::new(), None);
        for line in lines {
            match line.split_once(' ')? {
                ("parent", oid) => parents.push(super::unhex(oid)?),
                ("committer", who) => date = who.rsplit_once("> ")?.1.split(' ').next()?.parse().ok(),
                // The message is in another encoding, which git would turn into UTF-8.
                ("encoding", _) => return None,
                _ => {}
            }
        }
        Some(Commit { tree, parents, date: date?, message: message.to_string() })
    }

    /// The first paragraph on one line. `None` for text a terminal would act on, and for no subject at all.
    pub(super) fn subject(&self) -> Option<String> {
        let space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r');
        let lines = self.message.split('\n').map(|l| l.trim_end_matches(space));
        let first: Vec<&str> = lines.skip_while(|l| l.is_empty()).take_while(|l| !l.is_empty()).collect();
        let subject = first.join(" ");
        (!subject.is_empty() && !subject.chars().any(char::is_control)).then_some(subject)
    }
}

impl Objects {
    pub(super) fn open(common: &Path) -> Option<Objects> {
        let dir = common.join("objects");
        let info = dir.join("info");
        // Other folders of objects, grafts and replacements change what an object says.
        if there(info.join("alternates")) || there(common.join("info").join("grafts")) || there(common.join("refs").join("replace")) {
            return None;
        }
        let shallow = match super::read_if_there(&common.join("shallow")).ok()? {
            Some(list) => std::str::from_utf8(&list).ok()?.lines().map(super::unhex).collect::<Option<Vec<Oid>>>()?,
            None => Vec::new(),
        };
        let mut packs = Vec::new();
        if there(dir.join("pack")) {
            for e in std::fs::read_dir(dir.join("pack")).ok()? {
                let path = e.ok()?.path();
                if path.extension().is_some_and(|x| x == "idx") {
                    if packs.len() == MAX_PACKS {
                        return None;
                    }
                    packs.push(Pack::open(&path)?);
                }
            }
        }
        let packed: u64 = packs.iter().map(|p| u64::from(p.count())).sum();
        // How long a short name is depends on how many objects git believes there are. Newer versions also
        // guess the loose ones, from one of their 256 folders: where the two disagree, git decides.
        let loose = std::fs::read_dir(dir.join("17")).map_or(0, |d| d.count()) as u64;
        let len = |n: u64| ((64 - n.leading_zeros() as usize).div_ceil(2)).max(7);
        let around = [packed, packed + loose * 256, packed + (loose + 8) * 512];
        let abbrev_len = len(around[0]);
        around.iter().all(|n| len(*n) == abbrev_len).then_some(Objects { dir, packs, shallow, abbrev_len })
    }

    pub(super) fn commit(&self, oid: &Oid) -> Option<Commit> {
        let (Kind::Commit, text) = self.read(oid, 0)? else { return None };
        let mut commit = Commit::parse(&text)?;
        if self.shallow.contains(oid) {
            commit.parents.clear();
        }
        Some(commit)
    }

    /// The entries of a tree: mode, name, object.
    pub(super) fn tree(&self, oid: &Oid) -> Option<Vec<(u32, String, Oid)>> {
        let (Kind::Tree, bytes) = self.read(oid, 0)? else { return None };
        let (mut rest, mut out) = (&bytes[..], Vec::new());
        while !rest.is_empty() {
            let end = rest.iter().position(|b| *b == 0)?;
            let (mode, name) = std::str::from_utf8(&rest[..end]).ok()?.split_once(' ')?;
            let oid = rest.get(end + 1..end + 21)?.try_into().ok()?;
            out.push((u32::from_str_radix(mode, 8).ok()?, name.to_string(), oid));
            rest = &rest[end + 21..];
        }
        Some(out)
    }

    fn read(&self, oid: &Oid, chain: usize) -> Option<(Kind, Vec<u8>)> {
        if chain > MAX_CHAIN {
            return None;
        }
        let name = hex(oid);
        if let Some(raw) = super::read_if_there(&self.dir.join(&name[..2]).join(&name[2..])).ok()? {
            let all = inflate(&raw, None)?;
            let head = all.iter().position(|b| *b == 0)?;
            let (kind, len) = std::str::from_utf8(&all[..head]).ok()?.split_once(' ')?;
            let body = all[head + 1..].to_vec();
            let kind = match kind {
                "commit" => Kind::Commit,
                "tree" => Kind::Tree,
                _ => Kind::Other,
            };
            return (body.len() == len.parse::<usize>().ok()?).then_some((kind, body));
        }
        for pack in &self.packs {
            if let Some(at) = pack.find(oid)? {
                return self.packed(pack, at, chain);
            }
        }
        None
    }

    fn packed(&self, pack: &Pack, at: u64, chain: usize) -> Option<(Kind, Vec<u8>)> {
        if chain > MAX_CHAIN {
            return None;
        }
        // Most objects fit in one read.
        let head = pack.data_at(at, 4096)?;
        let mut it = head.iter();
        let mut b = *it.next()?;
        let kind = (b >> 4) & 7;
        let (mut size, mut shift) = (u64::from(b & 15), 4);
        while b & 0x80 != 0 {
            b = *it.next()?;
            size |= u64::from(b & 0x7f).checked_shl(shift)?;
            shift += 7;
        }
        let base = match kind {
            6 => {
                b = *it.next()?;
                let mut back = u64::from(b & 0x7f);
                while b & 0x80 != 0 {
                    b = *it.next()?;
                    back = ((back + 1) << 7) | u64::from(b & 0x7f);
                }
                Some(Ok(at.checked_sub(back)?))
            }
            7 => {
                let oid: Oid = it.as_slice().get(..20)?.try_into().ok()?;
                it = it.as_slice()[20..].iter();
                Some(Err(oid))
            }
            _ => None,
        };
        let size = usize::try_from(size).ok().filter(|s| *s <= MAX_OBJECT)?;
        let from = at + (head.len() - it.as_slice().len()) as u64;
        // zlib never makes data longer than this.
        let most = size + size / 1000 + 64;
        let body = if it.as_slice().len() >= most || head.len() < 4096 {
            inflate(it.as_slice(), Some(size))?
        } else {
            inflate(&pack.data_at(from, most)?, Some(size))?
        };
        Some(match (kind, base) {
            (1, _) => (Kind::Commit, body),
            (2, _) => (Kind::Tree, body),
            (3 | 4, _) => (Kind::Other, body),
            (_, Some(base)) => {
                let (kind, base) = match base {
                    Ok(at) => self.packed(pack, at, chain + 1)?,
                    Err(oid) => self.read(&oid, chain + 1)?,
                };
                (kind, patched(&base, &body)?)
            }
            _ => return None,
        })
    }

    /// The shortest name git gives this object: `abbrev_len` digits, or more where another object starts alike.
    pub(super) fn abbrev(&self, oid: &Oid) -> Option<String> {
        let name = hex(oid);
        let mut len = self.abbrev_len;
        let mut other = |o: &str| {
            let same = name.bytes().zip(o.bytes()).take_while(|(a, b)| a == b).count();
            if same < 40 {
                len = len.max(same + 1);
            }
        };
        for pack in &self.packs {
            let (_, names) = pack.names(oid[0])?;
            let at = names.partition_point(|n| n < oid);
            for near in names[at.saturating_sub(1)..].iter().take(3) {
                other(&hex(near));
            }
        }
        let folder = self.dir.join(&name[..2]);
        if there(folder.clone()) {
            for e in std::fs::read_dir(folder).ok()? {
                let file = e.ok()?.file_name();
                let file = file.to_str()?;
                if file.len() == 38 {
                    other(&format!("{}{file}", &name[..2]));
                }
            }
        }
        Some(name[..len].to_string())
    }
}

impl Pack {
    fn open(idx: &Path) -> Option<Pack> {
        let index = File::open(idx).ok()?;
        let data = File::open(idx.with_extension("pack")).ok()?;
        let len = data.metadata().ok()?.len();
        let head = read_at(&index, 0, 8 + 1024)?;
        if head[..8] != [0xff, b't', b'O', b'c', 0, 0, 0, 2] {
            return None;
        }
        let fan = head[8..].chunks_exact(4).map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect();
        Some(Pack { index, data, len, fan })
    }

    fn count(&self) -> u32 {
        self.fan[255]
    }

    /// The sorted names that start with this byte, and the place of the first of them.
    fn names(&self, first: u8) -> Option<(u64, Vec<Oid>)> {
        let low = if first == 0 { 0 } else { self.fan[usize::from(first) - 1] };
        let n = self.fan[usize::from(first)].checked_sub(low)?;
        let bytes = read_at(&self.index, 8 + 1024 + u64::from(low) * 20, n as usize * 20)?;
        Some((u64::from(low), bytes.chunks_exact(20).map(|c| c.try_into().unwrap()).collect()))
    }

    /// Where the object is in the pack; `Some(None)` when this pack does not hold it.
    fn find(&self, oid: &Oid) -> Option<Option<u64>> {
        let (low, names) = self.names(oid[0])?;
        let Ok(at) = names.binary_search(oid) else { return Some(None) };
        let (at, n) = (low + at as u64, u64::from(self.count()));
        let small = read_at(&self.index, 8 + 1024 + n * 24 + at * 4, 4)?;
        let small = u32::from_be_bytes(small.try_into().ok()?);
        if small & 0x8000_0000 == 0 {
            return Some(Some(u64::from(small)));
        }
        let big = read_at(&self.index, 8 + 1024 + n * 28 + u64::from(small & 0x7fff_ffff) * 8, 8)?;
        Some(Some(u64::from_be_bytes(big.try_into().ok()?)))
    }

    /// Up to `n` bytes of the pack from `at`; fewer at its end.
    fn data_at(&self, at: u64, n: usize) -> Option<Vec<u8>> {
        let left = usize::try_from(self.len.checked_sub(at)?).ok()?;
        read_at(&self.data, at, n.min(left))
    }
}

fn read_at(f: &File, mut at: u64, n: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0; n];
    let mut done = 0;
    while done < n {
        let got = f.seek_read(&mut buf[done..], at).ok().filter(|g| *g > 0)?;
        (done, at) = (done + got, at + got as u64);
    }
    Some(buf)
}

/// `base` changed by a pack's delta: copies out of it and new text.
fn patched(base: &[u8], delta: &[u8]) -> Option<Vec<u8>> {
    let mut it = delta.iter();
    let mut size = || {
        let (mut n, mut shift) = (0usize, 0);
        loop {
            let b = *it.next()?;
            n |= usize::from(b & 0x7f).checked_shl(shift)?;
            shift += 7;
            if b & 0x80 == 0 {
                return Some(n);
            }
        }
    };
    let (from, to) = (size()?, size()?);
    if from != base.len() || to > MAX_OBJECT {
        return None;
    }
    let mut out = Vec::with_capacity(to);
    while let Some(&op) = it.next() {
        if op & 0x80 == 0 {
            let n = usize::from(op);
            out.extend_from_slice(it.as_slice().get(..n).filter(|_| n > 0)?);
            it = it.as_slice()[n..].iter();
            continue;
        }
        let mut part = |bits: std::ops::Range<u32>| {
            let mut v = 0usize;
            for (i, bit) in bits.enumerate() {
                if op & (1 << bit) != 0 {
                    v |= usize::from(*it.next()?) << (8 * i);
                }
            }
            Some(v)
        };
        let (at, n) = (part(0..4)?, part(4..7)?);
        let n = if n == 0 { 0x10000 } else { n };
        out.extend_from_slice(base.get(at..at.checked_add(n)?)?);
    }
    (out.len() == to).then_some(out)
}

/// The bits of a deflate stream, lowest first.
struct Bits<'a> {
    from: &'a [u8],
    at: usize,
    held: u64,
    n: u32,
}

impl Bits<'_> {
    fn fill(&mut self) {
        while self.n <= 48 && self.at < self.from.len() {
            self.held |= u64::from(self.from[self.at]) << self.n;
            (self.at, self.n) = (self.at + 1, self.n + 8);
        }
    }

    fn take(&mut self, n: u32) -> Option<usize> {
        self.fill();
        if self.n < n {
            return None;
        }
        let v = self.held & ((1u64 << n) - 1);
        self.held >>= n;
        self.n -= n;
        Some(v as usize)
    }
}

/// A Huffman code: `table[next 15 bits]` is the symbol and the length of its code.
struct Code {
    table: Vec<(u16, u8)>,
    bits: u32,
}

impl Code {
    fn of(lens: &[u8]) -> Option<Code> {
        let bits = u32::from(lens.iter().copied().max().filter(|m| *m > 0).unwrap_or(1));
        let mut table = vec![(0u16, 0u8); 1 << bits];
        let mut code = 0u32;
        for len in 1..=bits {
            for (symbol, _) in lens.iter().enumerate().filter(|(_, l)| u32::from(**l) == len) {
                if code >= 1 << len {
                    return None;
                }
                let first = (code.reverse_bits() >> (32 - len)) as usize;
                for slot in (first..1 << bits).step_by(1 << len) {
                    table[slot] = (symbol as u16, len as u8);
                }
                code += 1;
            }
            code <<= 1;
        }
        Some(Code { table, bits })
    }

    fn next(&self, from: &mut Bits) -> Option<usize> {
        from.fill();
        let (symbol, len) = self.table[(from.held & ((1 << self.bits) - 1)) as usize];
        if len == 0 || u32::from(len) > from.n {
            return None;
        }
        from.held >>= len;
        from.n -= u32::from(len);
        Some(usize::from(symbol))
    }
}

/// zlib. The checksum at the end is compared, so a mistake here is no answer and never a wrong one.
fn inflate(raw: &[u8], size: Option<usize>) -> Option<Vec<u8>> {
    const LEN: [(usize, u32); 29] = [
        (3, 0), (4, 0), (5, 0), (6, 0), (7, 0), (8, 0), (9, 0), (10, 0), (11, 1), (13, 1), (15, 1), (17, 1), (19, 2), (23, 2), (27, 2),
        (31, 2), (35, 3), (43, 3), (51, 3), (59, 3), (67, 4), (83, 4), (99, 4), (115, 4), (131, 5), (163, 5), (195, 5), (227, 5), (258, 0),
    ];
    const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let (a, b) = (*raw.first()?, *raw.get(1)?);
    if a & 15 != 8 || b & 0x20 != 0 || (u32::from(a) * 256 + u32::from(b)) % 31 != 0 {
        return None;
    }
    let mut bits = Bits { from: raw, at: 2, held: 0, n: 0 };
    let mut out = Vec::with_capacity(size.unwrap_or(raw.len() * 4));
    loop {
        let last = bits.take(1)? == 1;
        let (lit, dist) = match bits.take(2)? {
            0 => {
                bits.take(bits.n % 8)?;
                let (n, not) = (bits.take(16)?, bits.take(16)?);
                if n ^ 0xffff != not {
                    return None;
                }
                for _ in 0..n {
                    out.push(bits.take(8)? as u8);
                }
                if last {
                    break;
                }
                continue;
            }
            1 => {
                let lens: Vec<u8> = (0..288).map(|i| if i < 144 { 8 } else if i < 256 { 9 } else if i < 280 { 7 } else { 8 }).collect();
                (Code::of(&lens)?, Code::of(&[5; 30])?)
            }
            2 => {
                let (n_lit, n_dist, n_code) = (bits.take(5)? + 257, bits.take(5)? + 1, bits.take(4)? + 4);
                let mut lens = [0u8; 19];
                for at in &ORDER[..n_code] {
                    lens[*at] = bits.take(3)? as u8;
                }
                let code = Code::of(&lens)?;
                let mut lens: Vec<u8> = Vec::with_capacity(n_lit + n_dist);
                while lens.len() < n_lit + n_dist {
                    let (len, times) = match code.next(&mut bits)? {
                        16 => (*lens.last()?, 3 + bits.take(2)?),
                        17 => (0, 3 + bits.take(3)?),
                        18 => (0, 11 + bits.take(7)?),
                        len => (len as u8, 1),
                    };
                    lens.resize(lens.len() + times, len);
                }
                if lens.len() != n_lit + n_dist {
                    return None;
                }
                (Code::of(&lens[..n_lit])?, Code::of(&lens[n_lit..])?)
            }
            _ => return None,
        };
        loop {
            match lit.next(&mut bits)? {
                symbol @ 0..=255 => out.push(symbol as u8),
                256 => break,
                symbol => {
                    let (base, extra) = *LEN.get(symbol - 257)?;
                    let len = base + bits.take(extra)?;
                    let far = dist.next(&mut bits)?;
                    let back = match far {
                        0..=3 => far + 1,
                        4..=29 => {
                            let extra = (far as u32 - 2) / 2;
                            ((2 + far % 2) << extra) + 1 + bits.take(extra)?
                        }
                        _ => return None,
                    };
                    let from = out.len().checked_sub(back)?;
                    for at in from..from + len {
                        out.push(out[at]);
                    }
                }
            }
            if out.len() > MAX_OBJECT {
                return None;
            }
        }
        if last {
            break;
        }
    }
    bits.take(bits.n % 8)?;
    let mut sum = 0u32;
    for _ in 0..4 {
        sum = sum << 8 | bits.take(8)? as u32;
    }
    let (mut s1, mut s2) = (1u32, 0u32);
    for part in out.chunks(5552) {
        for byte in part {
            s1 += u32::from(*byte);
            s2 += s1;
        }
        (s1, s2) = (s1 % 65521, s2 % 65521);
    }
    (sum == (s2 << 16 | s1) && size.is_none_or(|n| n == out.len())).then_some(out)
}

#[test]
fn zlib_streams_of_every_block_kind_come_back_whole() {
    let bytes = |hex: &str| (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()).collect::<Vec<u8>>();
    let stored = bytes("7801010300fcff616263024d0127");
    assert_eq!(inflate(&stored, None).unwrap(), b"abc");
    let fixed = bytes("78dacb48cdc9c957c84027b90070be08bb");
    assert_eq!(inflate(&fixed, Some(24)).unwrap(), b"hello hello hello hello\n");
    let dynamic = bytes(concat!(
        "78da65923b6e04310c437b9e628e60fd2cfb401b20c02269b6c8f133ed3cb784443fd21ad7fbfbe775fd7e5d9fd7dfe71ab2a760caa7e0da4f2164f3a9a4bc9e4a",
        "29303395f0694d3cb5b440b315c01b726cd98ddc905ced90425452c1f0a5c9a9a98d70d60a622df580b465f0f2a1c2a29b369a7257f20f421ba89e4a7a953617a7",
        "0a5cde5a50962622fa96a3d3185a580c53e1c17039524768f184521379e23e1940c49471ea86475d71d353da4aa0e650802b4dc629174ffb6e1e35676a81344b8d",
        "8839d59c6a35bdd629ed63b1c6615f7640941fa815cc537984ae3aaaa97914587dd45cebf88cdafa0722b54d11"
    ));
    let text: String = (0..60).map(|i| format!("{} line of text {i}\n", i * i % 97)).collect();
    assert_eq!(inflate(&dynamic, Some(1121)).unwrap(), text.as_bytes());
    // One bit wrong anywhere is no answer.
    for at in 0..dynamic.len() {
        let mut bad = dynamic.clone();
        bad[at] ^= 4;
        assert!(inflate(&bad, Some(1121)).is_none_or(|t| t == text.as_bytes()), "byte {at}");
    }
}
