use super::FIXED_SEED;

#[derive(Clone, Debug)]
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        let state = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        Self { state }
    }

    #[must_use]
    pub const fn for_gate(gate_num: u64) -> Self {
        let mixed = FIXED_SEED ^ gate_num.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        Self::new(mixed)
    }

    #[must_use]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    #[must_use]
    pub fn next_usize(&mut self, upper_exclusive: usize) -> usize {
        if upper_exclusive <= 1 {
            return 0;
        }
        let bound = u64::try_from(upper_exclusive).unwrap_or(u64::MAX);
        usize::try_from(self.next_u64() % bound).unwrap_or(0)
    }

    #[must_use]
    pub fn next_range(&mut self, lo: usize, hi_exclusive: usize) -> usize {
        if hi_exclusive <= lo {
            return lo;
        }
        lo + self.next_usize(hi_exclusive - lo)
    }

    #[must_use]
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        let idx = self.next_usize(items.len());
        // SLICE-SAFE: caller passes non-empty slice; idx < items.len()
        &items[idx]
    }

    #[must_use]
    pub fn chars_from(&mut self, alphabet: &[u8], len: usize) -> String {
        if alphabet.is_empty() {
            return String::new();
        }
        let mut out = String::with_capacity(len);
        for _ in 0..len {
            let idx = self.next_usize(alphabet.len());
            if let Some(&b) = alphabet.get(idx) {
                out.push(char::from(b));
            }
        }
        out
    }

    #[must_use]
    pub fn hex(&mut self, len: usize) -> String {
        self.chars_from(b"0123456789abcdef", len)
    }

    #[must_use]
    pub fn upper_alnum(&mut self, len: usize) -> String {
        self.chars_from(b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ", len)
    }

    #[must_use]
    pub fn alnum(&mut self, len: usize) -> String {
        self.chars_from(
            b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz",
            len,
        )
    }

    #[must_use]
    pub fn base64url(&mut self, len: usize) -> String {
        self.chars_from(
            b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz_-",
            len,
        )
    }
}
