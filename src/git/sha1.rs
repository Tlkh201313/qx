//! SHA-1, for the name git gives a file's content.

use super::Oid;

/// The object name of a blob with this content.
pub(super) fn blob(content: &[u8]) -> Oid {
    let head = format!("blob {}\0", content.len());
    let mut state = [0x6745_2301u32, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut block = [0u8; 64];
    let mut filled = 0;
    let bits = ((head.len() + content.len()) as u64) * 8;
    // The header ends in the first block; whole blocks of the content are then read where they lie.
    let mut feed = |mut part: &[u8]| {
        while !part.is_empty() {
            if filled == 0 && part.len() >= 64 {
                let (whole, rest) = part.split_at(64);
                compress(&mut state, whole);
                part = rest;
                continue;
            }
            let n = part.len().min(64 - filled);
            block[filled..filled + n].copy_from_slice(&part[..n]);
            (filled, part) = (filled + n, &part[n..]);
            if filled == 64 {
                compress(&mut state, &block);
                filled = 0;
            }
        }
        filled
    };
    feed(head.as_bytes());
    let used = feed(content);
    let mut tail = vec![0x80u8];
    tail.resize(1 + (119 - used) % 64, 0);
    tail.extend(bits.to_be_bytes());
    feed(&tail);
    let mut oid = [0; 20];
    for (out, word) in oid.chunks_exact_mut(4).zip(state) {
        out.copy_from_slice(&word.to_be_bytes());
    }
    oid
}

fn compress(state: &mut [u32; 5], block: &[u8]) {
    let mut w = [0u32; 80];
    for (word, bytes) in w.iter_mut().zip(block.chunks_exact(4)) {
        *word = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    }
    for i in 16..80 {
        w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *state;
    for (i, word) in w.iter().enumerate() {
        let (f, k) = match i / 20 {
            0 => ((b & c) | (!b & d), 0x5A82_7999),
            1 => (b ^ c ^ d, 0x6ED9_EBA1),
            2 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
            _ => (b ^ c ^ d, 0xCA62_C1D6),
        };
        let next = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*word);
        (e, d, c, b, a) = (d, c, b.rotate_left(30), a, next);
    }
    for (s, v) in state.iter_mut().zip([a, b, c, d, e]) {
        *s = s.wrapping_add(v);
    }
}

#[test]
fn a_blob_gets_the_name_git_gives_it() {
    let name = |n: usize| super::hex(&blob(&vec![b'a'; n]));
    assert_eq!(super::hex(&blob(b"")), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
    assert_eq!(super::hex(&blob(b"hello\n")), "ce013625030ba8dba906f756967f9e9ca394464a");
    // Every length around a block's end pads differently; none may repeat or panic.
    let names: std::collections::HashSet<String> = (0..200).map(name).collect();
    assert_eq!(names.len(), 200);
}
