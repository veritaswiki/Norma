use std::cell::RefCell;

use crate::types::CoreError;

use super::{LsbBitReader, inv};

const ALPHABET: usize = 256;
const MAX_BITS: usize = 15;
const TABLE_BITS: usize = 12;
const TABLE_SIZE: usize = 1 << TABLE_BITS;
const MODE_SINGLE: u8 = 0;
const MODE_SPARSE: u8 = 1;
const MODE_DENSE: u8 = 2;
const SPARSE_LIMIT: usize = 63;

thread_local! {
    static HUFF_TABLE: RefCell<Vec<(u8, u8)>> = RefCell::new(vec![(0u8, 0u8); TABLE_SIZE]);
}

pub(super) fn get_or<T: Copy>(s: &[T], i: usize, d: T) -> T {
    s.get(i).copied().unwrap_or(d)
}

pub(super) fn set<T>(s: &mut [T], i: usize, v: T) {
    if let Some(x) = s.get_mut(i) {
        *x = v;
    }
}

pub(super) fn inc<T: Copy + std::ops::AddAssign>(s: &mut [T], i: usize, v: T) {
    if let Some(x) = s.get_mut(i) {
        *x += v;
    }
}

struct BitWriter {
    buf: u64,
    bits: u8,
}

impl BitWriter {
    #[inline]
    fn write(&mut self, out: &mut Vec<u8>, code: u16, len: u8) {
        self.buf = (self.buf << len) | u64::from(code);
        self.bits += len;
        if self.bits >= 32 {
            self.bits -= 32;
            let word = (self.buf >> self.bits) as u32;
            out.extend_from_slice(&word.to_be_bytes());
        }
    }

    fn finish(mut self, out: &mut Vec<u8>) {
        while self.bits >= 8 {
            self.bits -= 8;
            out.push((self.buf >> self.bits) as u8);
        }
        if self.bits > 0 {
            let mask = (1u64 << self.bits) - 1;
            out.push(((self.buf & mask) << (8 - self.bits)) as u8);
        }
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u8,
}

impl<'a> BitReader<'a> {
    #[inline]
    fn refill(&mut self) {
        while self.bits <= 32 {
            let Some(chunk) = self.data.get(self.pos..self.pos + 4) else {
                break;
            };
            let Ok(arr) = <[u8; 4]>::try_from(chunk) else {
                break;
            };
            self.buf |= u64::from(u32::from_be_bytes(arr)) << (32 - self.bits);
            self.bits += 32;
            self.pos += 4;
        }
        while self.bits <= 56 {
            let Some(&b) = self.data.get(self.pos) else {
                break;
            };
            self.buf |= u64::from(b) << (56 - self.bits);
            self.bits += 8;
            self.pos += 1;
        }
    }

    #[inline]
    fn consume(&mut self, len: u8) -> Result<(), CoreError> {
        if len == 0 || len > self.bits {
            return Err(inv("truncated huffman bitstream"));
        }
        self.buf <<= len;
        self.bits -= len;
        Ok(())
    }

    fn finish(&self) -> Result<(), CoreError> {
        if self.pos != self.data.len() || self.bits >= 8 || self.buf != 0 {
            return Err(inv("trailing data in huffman bitstream"));
        }
        Ok(())
    }
}

pub(super) fn compute_limited_code_lengths(freqs: &[u64], max_bits: usize, out: &mut [u8]) {
    out.fill(0);
    let mut leaves: Vec<(u64, u16)> = freqs
        .iter()
        .enumerate()
        .filter_map(|(s, &f)| {
            if f > 0 {
                u16::try_from(s).ok().map(|sym| (f, sym))
            } else {
                None
            }
        })
        .collect();
    if leaves.is_empty() || max_bits == 0 {
        return;
    }
    if leaves.len() == 1 {
        if let Some(&(_, sym)) = leaves.first() {
            set(out, usize::from(sym), 1);
        }
        return;
    }
    leaves.sort_unstable_by_key(|&(w, s)| (w, s));
    let n = leaves.len();
    let max_syms = 1usize.checked_shl(max_bits as u32).unwrap_or(usize::MAX);
    if n > max_syms {
        return;
    }
    let mut leaf_prefix: Vec<Vec<u16>> = Vec::with_capacity(max_bits);
    let mut prev: Vec<u64> = Vec::new();
    for _ in 0..max_bits {
        let pkgs: Vec<u64> = (0..prev.len() / 2)
            .map(|i| get_or(&prev, i * 2, 0).saturating_add(get_or(&prev, i * 2 + 1, 0)))
            .collect();
        let (mut curr, mut prefix) = (
            Vec::with_capacity(n + pkgs.len()),
            Vec::with_capacity(n + pkgs.len() + 1),
        );
        prefix.push(0);
        let (mut li, mut pi) = (0usize, 0usize);
        while li < n || pi < pkgs.len() {
            let lw = leaves.get(li).map_or(u64::MAX, |x| x.0);
            let pw = get_or(&pkgs, pi, u64::MAX);
            if pi >= pkgs.len() || (li < n && lw <= pw) {
                curr.push(lw);
                li += 1;
            } else {
                curr.push(pw);
                pi += 1;
            }
            prefix.push(li as u16);
        }
        leaf_prefix.push(prefix);
        prev = curr;
    }
    let mut need = 2 * n - 2;
    for level in (0..max_bits).rev() {
        let num_leaves = usize::from(leaf_prefix.get(level).map_or(0, |p| get_or(p, need, 0)));
        for &(_, sym) in leaves.iter().take(num_leaves) {
            inc(out, usize::from(sym), 1);
        }
        need = need.saturating_sub(num_leaves).saturating_mul(2);
        if need == 0 {
            break;
        }
    }
}

struct Canonical {
    codes: [u16; ALPHABET],
    first_code: [u32; MAX_BITS + 1],
    bl_count: [u32; MAX_BITS + 1],
}

fn build_canonical(lengths: &[u8; ALPHABET]) -> Result<Canonical, CoreError> {
    let mut bl_count = [0u32; MAX_BITS + 1];
    for &len in lengths {
        if usize::from(len) > MAX_BITS {
            return Err(inv("huffman code length exceeds 15 bits"));
        }
        if len > 0 {
            inc(&mut bl_count, usize::from(len), 1);
        }
    }
    let kraft = bl_count
        .iter()
        .enumerate()
        .skip(1)
        .fold(0u32, |a, (b, &c)| a.saturating_add(c << (MAX_BITS - b)));
    if kraft != (1u32 << MAX_BITS) {
        return Err(inv("invalid huffman kraft sum"));
    }
    let (mut first_code, mut code) = ([0u32; MAX_BITS + 1], 0u32);
    for bits in 1..=MAX_BITS {
        code = (code + get_or(&bl_count, bits - 1, 0)) << 1;
        set(&mut first_code, bits, code);
    }
    let (mut next_code, mut codes) = (first_code, [0u16; ALPHABET]);
    for (sym, &len) in lengths.iter().enumerate() {
        if len > 0 {
            let b = usize::from(len);
            let nc = get_or(&next_code, b, 0);
            set(&mut codes, sym, nc as u16);
            set(&mut next_code, b, nc + 1);
        }
    }
    Ok(Canonical {
        codes,
        first_code,
        bl_count,
    })
}

struct Decoder<'t> {
    table: &'t [(u8, u8)],
    first_code: [u32; MAX_BITS + 1],
    bl_count: [u32; MAX_BITS + 1],
    first_sym: [usize; MAX_BITS + 1],
    sorted_syms: [u8; ALPHABET],
    sym_count: usize,
}

impl<'t> Decoder<'t> {
    fn from_lengths(
        lengths: &[u8; ALPHABET],
        table: &'t mut [(u8, u8)],
    ) -> Result<Self, CoreError> {
        let can = build_canonical(lengths)?;
        let (mut first_sym, mut sym_offset) = ([0usize; MAX_BITS + 1], 0usize);
        for bits in 1..=MAX_BITS {
            set(&mut first_sym, bits, sym_offset);
            sym_offset += get_or(&can.bl_count, bits, 0) as usize;
        }
        table.fill((0u8, 0u8));
        let (mut sorted_syms, mut cursors) = ([0u8; ALPHABET], first_sym);
        for (sym, (&len, &c)) in lengths.iter().zip(can.codes.iter()).enumerate() {
            if len == 0 {
                continue;
            }
            let len_u = usize::from(len);
            let cur = get_or(&cursors, len_u, 0);
            set(&mut sorted_syms, cur, sym as u8);
            set(&mut cursors, len_u, cur + 1);
            if len_u <= TABLE_BITS {
                let shift = TABLE_BITS - len_u;
                let start = usize::from(c) << shift;
                if let Some(slice) = table.get_mut(start..start + (1usize << shift)) {
                    slice.fill((sym as u8, len));
                }
            }
        }
        Ok(Self {
            table,
            first_code: can.first_code,
            bl_count: can.bl_count,
            first_sym,
            sorted_syms,
            sym_count: sym_offset,
        })
    }

    #[inline]
    fn decode_one(&self, reader: &mut BitReader<'_>) -> Result<u8, CoreError> {
        reader.refill();
        let (sym, len) = get_or(
            self.table,
            (reader.buf >> (64 - TABLE_BITS)) as usize,
            (0, 0),
        );
        if len > 0 {
            reader.consume(len)?;
            return Ok(sym);
        }
        let peek = (reader.buf >> (64 - MAX_BITS)) as u32;
        for bits in (TABLE_BITS + 1)..=MAX_BITS {
            let candidate = peek >> (MAX_BITS - bits);
            let fc = get_or(&self.first_code, bits, 0);
            if candidate >= fc && candidate - fc < get_or(&self.bl_count, bits, 0) {
                reader.consume(bits as u8)?;
                let idx = get_or(&self.first_sym, bits, 0) + (candidate - fc) as usize;
                return self
                    .sorted_syms
                    .get(..self.sym_count)
                    .and_then(|s| s.get(idx))
                    .copied()
                    .ok_or_else(|| inv("corrupt huffman table"));
            }
        }
        Err(inv("invalid huffman code"))
    }
}

pub(super) fn huff_compress(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() <= 2 {
        return None;
    }
    let mut freqs = [0u64; ALPHABET];
    for &b in raw {
        inc(&mut freqs, usize::from(b), 1);
    }
    let active_syms = freqs.iter().filter(|&&f| f > 0).count();
    if active_syms == 1 {
        let single_sym = freqs
            .iter()
            .position(|&f| f > 0)
            .and_then(|s| u8::try_from(s).ok())?;
        return Some(vec![MODE_SINGLE, single_sym]);
    }
    let mut lengths = [0u8; ALPHABET];
    compute_limited_code_lengths(&freqs, MAX_BITS, &mut lengths);
    let can = build_canonical(&lengths).ok()?;

    let mut out = Vec::with_capacity(raw.len());
    if active_syms <= SPARSE_LIMIT {
        out.extend_from_slice(&[MODE_SPARSE, active_syms as u8]);
        for (sym, &len) in lengths.iter().enumerate().filter(|&(_, &l)| l > 0) {
            out.extend_from_slice(&[sym as u8, len]);
        }
    } else {
        out.push(MODE_DENSE);
        for i in 0..(ALPHABET / 2) {
            out.push(
                (get_or(&lengths, i * 2, 0) & 0x0F)
                    | ((get_or(&lengths, i * 2 + 1, 0) & 0x0F) << 4),
            );
        }
    }

    let mut writer = BitWriter { buf: 0, bits: 0 };
    for &b in raw {
        let idx = usize::from(b);
        writer.write(
            &mut out,
            can.codes.get(idx).copied()?,
            lengths.get(idx).copied()?,
        );
        if out.len() >= raw.len() {
            return None;
        }
    }
    writer.finish(&mut out);
    (out.len() < raw.len()).then_some(out)
}

pub(super) fn huff_decompress(data: &[u8], expected_len: usize) -> Result<Vec<u8>, CoreError> {
    if expected_len == 0 {
        return if data.is_empty() {
            Ok(Vec::new())
        } else {
            Err(inv("unexpected bytes for empty stream"))
        };
    }
    let &mode = data.first().ok_or_else(|| inv("empty huffman header"))?;
    if mode == MODE_SINGLE {
        if data.len() != 2 {
            return Err(inv("invalid single-symbol huffman payload"));
        }
        return Ok(vec![
            *data
                .get(1)
                .ok_or_else(|| inv("missing single symbol"))?;
            expected_len
        ]);
    }
    let mut lengths = [0u8; ALPHABET];
    let payload_offset = match mode {
        MODE_SPARSE => {
            let count = usize::from(
                data.get(1)
                    .copied()
                    .ok_or_else(|| inv("truncated sparse header"))?,
            );
            let pairs = data
                .get(2..2 + count * 2)
                .ok_or_else(|| inv("truncated sparse table"))?;
            if count < 2 {
                return Err(inv("invalid sparse symbol count"));
            }
            for i in 0..count {
                let (sym, len) = (
                    usize::from(get_or(pairs, i * 2, 0)),
                    get_or(pairs, i * 2 + 1, 0),
                );
                if len == 0 || usize::from(len) > MAX_BITS || get_or(&lengths, sym, 0) != 0 {
                    return Err(inv("invalid or duplicate sparse huffman entry"));
                }
                set(&mut lengths, sym, len);
            }
            2 + count * 2
        }
        MODE_DENSE => {
            let packed = data
                .get(1..1 + ALPHABET / 2)
                .ok_or_else(|| inv("truncated dense table"))?;
            for (i, &byte) in packed.iter().enumerate() {
                set(&mut lengths, i * 2, byte & 0x0F);
                set(&mut lengths, i * 2 + 1, byte >> 4);
            }
            1 + ALPHABET / 2
        }
        _ => return Err(inv("unknown huffman header mode")),
    };
    let payload = data
        .get(payload_offset..)
        .ok_or_else(|| inv("missing huffman payload"))?;
    let decode_with = |table: &mut [(u8, u8)]| -> Result<Vec<u8>, CoreError> {
        let decoder = Decoder::from_lengths(&lengths, table)?;
        let mut reader = BitReader {
            data: payload,
            pos: 0,
            buf: 0,
            bits: 0,
        };
        let mut out = Vec::with_capacity(expected_len.min(1024 * 1024));
        for _ in 0..expected_len {
            out.push(decoder.decode_one(&mut reader)?);
        }
        reader.finish()?;
        Ok(out)
    };
    HUFF_TABLE.with(|cell| {
        if let Ok(mut tbl) = cell.try_borrow_mut() {
            decode_with(&mut tbl)
        } else {
            let mut fallback = vec![(0u8, 0u8); TABLE_SIZE];
            decode_with(&mut fallback)
        }
    })
}

const ROOT_BITS: usize = 10;
const ROOT_SIZE: usize = 1 << ROOT_BITS;
const ROOT_MASK: usize = ROOT_SIZE - 1;

#[inline]
fn bit_reverse(code: u16, len: u8) -> u16 {
    code.reverse_bits() >> (16 - len)
}

#[inline]
fn bit_reverse_15(bits: u16) -> u16 {
    bits.reverse_bits() >> 1
}

pub(super) fn build_lsb_canonical_codes(
    lengths: &[u8],
    max_bits: usize,
    rev_codes: &mut [u16],
) -> Result<(), CoreError> {
    let mut bl_count = [0u32; MAX_BITS + 1];
    let mut sym_count = 0usize;
    for &len in lengths {
        let l = usize::from(len);
        if l > max_bits {
            return Err(inv("ncz2 huffman code length exceeds limit"));
        }
        if l > 0 {
            sym_count += 1;
            inc(&mut bl_count, l, 1);
        }
    }
    if sym_count == 0 {
        rev_codes.fill(0);
        return Ok(());
    }
    let kraft = (1..=max_bits).fold(0u32, |acc, b| {
        acc.saturating_add(get_or(&bl_count, b, 0) << (max_bits - b))
    });
    if sym_count == 1 {
        if kraft != (1u32 << (max_bits - 1)) {
            return Err(inv("invalid single-symbol ncz2 huffman tree"));
        }
    } else if kraft != (1u32 << max_bits) {
        return Err(inv("invalid ncz2 huffman kraft sum"));
    }
    let (mut next_code, mut code) = ([0u32; MAX_BITS + 1], 0u32);
    for bits in 1..=max_bits {
        code = (code + get_or(&bl_count, bits - 1, 0)) << 1;
        set(&mut next_code, bits, code);
    }
    for (sym, &len) in lengths.iter().enumerate() {
        if len > 0 {
            let b = usize::from(len);
            let nc = get_or(&next_code, b, 0);
            set(rev_codes, sym, bit_reverse(nc as u16, len));
            set(&mut next_code, b, nc + 1);
        } else {
            set(rev_codes, sym, 0);
        }
    }
    Ok(())
}

pub(super) struct LsbHuffDecoder<const N: usize> {
    empty: bool,
    max_bits: usize,
    root: [u32; ROOT_SIZE],
    first_code: [u32; MAX_BITS + 1],
    bl_count: [u32; MAX_BITS + 1],
    first_sym: [usize; MAX_BITS + 1],
    sorted_syms: [u16; N],
}

impl<const N: usize> LsbHuffDecoder<N> {
    pub(super) fn from_lengths(lengths: &[u8], max_bits: usize) -> Result<Self, CoreError> {
        let (mut bl_count, mut sym_count) = ([0u32; MAX_BITS + 1], 0usize);
        for &len in lengths {
            let l = usize::from(len);
            if l > max_bits {
                return Err(inv("ncz2 huffman code length exceeds limit"));
            }
            if l > 0 {
                sym_count += 1;
                inc(&mut bl_count, l, 1);
            }
        }
        if sym_count == 0 {
            return Ok(Self {
                empty: true,
                max_bits,
                root: [0u32; ROOT_SIZE],
                first_code: [0u32; MAX_BITS + 1],
                bl_count,
                first_sym: [0usize; MAX_BITS + 1],
                sorted_syms: [0u16; N],
            });
        }
        let kraft = (1..=max_bits).fold(0u32, |acc, b| {
            acc.saturating_add(get_or(&bl_count, b, 0) << (max_bits - b))
        });
        if sym_count == 1 {
            if kraft != (1u32 << (max_bits - 1)) {
                return Err(inv("invalid single-symbol ncz2 huffman tree"));
            }
        } else if kraft != (1u32 << max_bits) {
            return Err(inv("invalid ncz2 huffman kraft sum"));
        }
        let (mut first_code, mut first_sym, mut code, mut sym_off) =
            ([0u32; MAX_BITS + 1], [0usize; MAX_BITS + 1], 0u32, 0usize);
        for bits in 1..=max_bits {
            code = (code + get_or(&bl_count, bits - 1, 0)) << 1;
            set(&mut first_code, bits, code);
            set(&mut first_sym, bits, sym_off);
            sym_off += get_or(&bl_count, bits, 0) as usize;
        }
        let (mut next_code, mut cursors) = (first_code, first_sym);
        let (mut sorted_syms, mut root) = ([0u16; N], [0u32; ROOT_SIZE]);
        for (sym, &len) in lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let b = usize::from(len);
            let cur = get_or(&cursors, b, 0);
            set(&mut sorted_syms, cur, sym as u16);
            set(&mut cursors, b, cur + 1);
            let nc = get_or(&next_code, b, 0);
            set(&mut next_code, b, nc + 1);
            if b <= ROOT_BITS {
                let (rev, packed, step) = (
                    usize::from(bit_reverse(nc as u16, len)),
                    ((sym as u32) << 5) | u32::from(len),
                    1usize << b,
                );
                let mut idx = rev;
                while idx < ROOT_SIZE {
                    set(&mut root, idx, packed);
                    idx += step;
                }
            }
        }
        Ok(Self {
            empty: false,
            max_bits,
            root,
            first_code,
            bl_count,
            first_sym,
            sorted_syms,
        })
    }

    #[inline]
    pub(super) fn decode_one(&self, reader: &mut LsbBitReader<'_>) -> Result<u16, CoreError> {
        if self.empty {
            return Err(inv("empty ncz2 huffman tree"));
        }
        if usize::from(reader.bits) < self.max_bits {
            reader.refill();
        }
        let entry = get_or(&self.root, (reader.buf as usize) & ROOT_MASK, 0);
        let len = (entry & 0x1F) as u8;
        if len > 0 {
            if reader.bits < len {
                return Err(inv("truncated ncz2 huffman code"));
            }
            reader.buf >>= len;
            reader.bits -= len;
            return Ok((entry >> 5) as u16);
        }
        let rev15 = u32::from(bit_reverse_15((reader.buf & 0x7FFF) as u16));
        for bits in (ROOT_BITS + 1)..=self.max_bits {
            let candidate = rev15 >> (15 - bits);
            let fc = get_or(&self.first_code, bits, 0);
            let bl = get_or(&self.bl_count, bits, 0);
            if candidate >= fc && candidate - fc < bl {
                let b_u8 = bits as u8;
                if reader.bits < b_u8 {
                    return Err(inv("truncated ncz2 huffman code"));
                }
                reader.buf >>= b_u8;
                reader.bits -= b_u8;
                let idx = get_or(&self.first_sym, bits, 0) + (candidate - fc) as usize;
                return self
                    .sorted_syms
                    .get(idx)
                    .copied()
                    .ok_or_else(|| inv("corrupt ncz2 huffman table"));
            }
        }
        Err(inv("invalid ncz2 huffman code"))
    }
}
