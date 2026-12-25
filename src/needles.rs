//! Many short words looked for at once: a text that holds none of them costs one pass, whatever their number.

/// A word of three bytes or more. `exact`: in this spelling only, not in any mix of ASCII case.
#[derive(Clone, Copy)]
pub(crate) struct Word {
    pub(crate) text: &'static str,
    pub(crate) exact: bool,
}

pub(crate) struct Needles<const N: usize> {
    words: [Word; N],
    /// Per position 0, 1 and 2 and per byte: which words have that byte there. Word `n` is bit `n % 64`, so where
    /// all three agree a word may start, and only there is one compared.
    has: [[u64; 256]; 3],
}

impl<const N: usize> Needles<N> {
    /// Built by the compiler: no start of qx pays for it.
    pub(crate) const fn new(words: [Word; N]) -> Self {
        let mut has = [[0u64; 256]; 3];
        let mut n = 0;
        while n < N {
            let text = words[n].text.as_bytes();
            assert!(text.len() >= 3);
            let mut i = 0;
            while i < 3 {
                has[i][text[i] as usize] |= 1 << (n % 64);
                if !words[n].exact {
                    has[i][text[i].to_ascii_lowercase() as usize] |= 1 << (n % 64);
                    has[i][text[i].to_ascii_uppercase() as usize] |= 1 << (n % 64);
                }
                i += 1;
            }
            n += 1;
        }
        Needles { words, has }
    }

    /// Whether a word stands in `text` that `counts(its number, where it starts)` agrees to.
    pub(crate) fn any(&self, text: &[u8], counts: impl Fn(usize, usize) -> bool) -> bool {
        let [first, second, third] = &self.has;
        for (i, w) in text.windows(3).enumerate() {
            let mut bits = first[w[0] as usize] & second[w[1] as usize] & third[w[2] as usize];
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if (bit..N).step_by(64).any(|n| self.stands_at(n, &text[i..]) && counts(n, i)) {
                    return true;
                }
            }
        }
        false
    }

    fn stands_at(&self, n: usize, text: &[u8]) -> bool {
        let word = self.words[n].text.as_bytes();
        text.get(..word.len()).is_some_and(|t| if self.words[n].exact { t == word } else { t.eq_ignore_ascii_case(word) })
    }
}
