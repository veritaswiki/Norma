#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

pub struct SimdKernels;

#[rustfmt::skip]
impl SimdKernels {
    pub fn dot_i8_exact(a: &[i8], b: &[i8]) -> i32 {
        assert_eq!(a.len(), b.len());
        #[cfg(target_arch = "x86_64")]
        if a.len() >= 768 && is_x86_feature_detected!("avx512bw") {
            // SAFETY: Runtime feature check confirmed avx512bw/avx512f support.
            return unsafe { dot_exact_512(a, b) };
        } else if a.len() >= 16 && is_x86_feature_detected!("avx2") {
            // SAFETY: Runtime feature check confirmed avx2 support.
            return unsafe { dot_exact_256(a, b) };
        }
        dot_scalar(a, b)
    }

    pub fn dot_i8_clamped127(a: &[i8], b: &[i8]) -> i32 {
        assert_eq!(a.len(), b.len());
        #[cfg(target_arch = "x86_64")]
        if a.len() >= 768 && is_x86_feature_detected!("avx512bw") {
            // SAFETY: Runtime feature check confirmed avx512bw/avx512f support.
            return unsafe { dot_clamp_512(a, b) };
        } else if a.len() >= 32 && is_x86_feature_detected!("avx2") {
            // SAFETY: Runtime feature check confirmed avx2 support.
            return unsafe { dot_clamp_256(a, b) };
        }
        dot_scalar(a, b)
    }

    pub fn fastscan_4bit_lut_batch(packed: &[u8], luts: &[i8], num_sub: usize, out: &mut [i32]) {
        if out.is_empty() || num_sub == 0 { out.fill(0); return; }
        assert!(luts.len() >= num_sub.saturating_mul(16));
        assert!(packed.len() >= out.len().div_ceil(32).saturating_mul(num_sub).saturating_mul(16));
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") {
            // SAFETY: Runtime feature check confirmed avx2 support.
            unsafe { fastscan_avx2(packed, luts, num_sub, out) };
            return;
        }
        fastscan_scalar(packed, luts, num_sub, out);
    }

    pub fn intersect_sorted_u32(a: &[u32], b: &[u32], out: &mut Vec<u32>) {
        out.clear();
        if a.is_empty() || b.is_empty() {
            return;
        }
        let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
        if small.len().saturating_mul(8) <= large.len() {
            intersect_gallop_u32(small, large, out);
            return;
        }
        #[cfg(target_arch = "x86_64")]
        if small.len() >= 8 && is_x86_feature_detected!("avx2") {
            // SAFETY: Runtime feature check confirmed avx2 support.
            unsafe { intersect_avx2_u32(small, large, out) };
            return;
        }
        intersect_scalar_u32(small, large, out);
    }

    pub fn bitset_and_into(a: &[u64], b: &[u64], out: &mut [u64]) {
        let n = a.len().min(b.len()).min(out.len());
        if n == 0 {
            return;
        }
        #[cfg(target_arch = "x86_64")]
        if n >= 4
            && is_x86_feature_detected!("avx2")
            && let (Some(sa), Some(sb), Some(sout)) = (a.get(..n), b.get(..n), out.get_mut(..n))
        {
            // SAFETY: Runtime feature check confirmed avx2 support and slices have >= n elements.
            unsafe { bitset_and_avx2(sa, sb, sout) };
            return;
        }
        for i in 0..n {
            out[i] = a[i] & b[i];
        }
    }

    pub fn bitset_popcount(bits: &[u64]) -> u32 {
        let mut total = 0u32;
        for &w in bits {
            total = total.saturating_add(w.count_ones());
        }
        total
    }

    pub fn bm25_score_batch_q16(
        tfs: &[u16],
        doc_lens: &[u16],
        avg_doc_len_q8: u32,
        idf_q8: u32,
        q_w: u16,
        out: &mut [u32],
    ) {
        let n = tfs.len().min(doc_lens.len()).min(out.len());
        if n == 0 {
            return;
        }
        if q_w == 0 {
            if let Some(dst) = out.get_mut(..n) {
                dst.fill(0);
            }
            return;
        }
        let avg_q8 = u64::from(avg_doc_len_q8.max(256));
        let idf = u64::from(idf_q8);
        let qw = u64::from(q_w);
        for i in 0..n {
            let tf = u64::from(tfs[i]);
            if tf == 0 {
                out[i] = 0;
                continue;
            }
            let dl = u64::from(doc_lens[i]);
            let len_norm = if dl == 0 {
                64u64
            } else {
                64 + (192 * dl * 256) / avg_q8
            };
            let tf_norm = (tf * 563 * 256) / (tf * 256 + ((307 * len_norm) >> 8)).max(1);
            let raw = idf.saturating_mul(tf_norm);
            out[i] = ((raw * qw) >> 16).min(u64::from(u32::MAX)) as u32;
        }
    }
}

fn dot_scalar(a: &[i8], b: &[i8]) -> i32 {
    a.iter()
        .zip(b.iter())
        .fold(0i32, |s, (&x, &y)| s.wrapping_add((x as i32) * (y as i32)))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn hsum256(v: __m256i) -> i32 {
    let s = _mm_add_epi32(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
    let s = _mm_add_epi32(s, _mm_shuffle_epi32::<0x4E>(s));
    _mm_cvtsi128_si32(_mm_add_epi32(s, _mm_shuffle_epi32::<0xB1>(s)))
}

#[rustfmt::skip]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn dot_exact_256(a: &[i8], b: &[i8]) -> i32 {
    let ((ca, ta), (cb, tb), mut acc) = (a.as_chunks::<16>(), b.as_chunks::<16>(), _mm256_setzero_si256());
    for (xa, xb) in ca.iter().zip(cb.iter()) {
        // SAFETY: as_chunks::<16> guarantees 16 readable bytes.
        let (pa, pb) = unsafe { (_mm_loadu_si128(xa.as_ptr().cast()), _mm_loadu_si128(xb.as_ptr().cast())) };
        acc = _mm256_add_epi32(acc, _mm256_madd_epi16(_mm256_cvtepi8_epi16(pa), _mm256_cvtepi8_epi16(pb)));
    }
    // SAFETY: AVX2 is active in this function.
    unsafe { hsum256(acc) }.wrapping_add(dot_scalar(ta, tb))
}

#[rustfmt::skip]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512bw,avx512f")]
unsafe fn dot_exact_512(a: &[i8], b: &[i8]) -> i32 {
    let ((ca, ta), (cb, tb), mut acc) = (a.as_chunks::<32>(), b.as_chunks::<32>(), _mm512_setzero_si512());
    for (xa, xb) in ca.iter().zip(cb.iter()) {
        // SAFETY: as_chunks::<32> guarantees 32 readable bytes.
        let (pa, pb) = unsafe { (_mm256_loadu_si256(xa.as_ptr().cast()), _mm256_loadu_si256(xb.as_ptr().cast())) };
        acc = _mm512_add_epi32(acc, _mm512_madd_epi16(_mm512_cvtepi8_epi16(pa), _mm512_cvtepi8_epi16(pb)));
    }
    _mm512_reduce_add_epi32(acc).wrapping_add(dot_scalar(ta, tb))
}

#[rustfmt::skip]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn dot_clamp_256(a: &[i8], b: &[i8]) -> i32 {
    let ((ca, ta), (cb, tb), mut acc, ones) = (a.as_chunks::<32>(), b.as_chunks::<32>(), _mm256_setzero_si256(), _mm256_set1_epi16(1));
    for (xa, xb) in ca.iter().zip(cb.iter()) {
        // SAFETY: as_chunks::<32> guarantees 32 readable bytes.
        let (va, vb) = unsafe { (_mm256_loadu_si256(xa.as_ptr().cast()), _mm256_loadu_si256(xb.as_ptr().cast())) };
        let p16 = _mm256_maddubs_epi16(_mm256_abs_epi8(va), _mm256_sign_epi8(vb, va));
        acc = _mm256_add_epi32(acc, _mm256_madd_epi16(p16, ones));
    }
    // SAFETY: AVX2 is active in this function.
    unsafe { hsum256(acc) }.wrapping_add(dot_scalar(ta, tb))
}

#[rustfmt::skip]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512bw,avx512f")]
unsafe fn dot_clamp_512(a: &[i8], b: &[i8]) -> i32 {
    let ((ca, ta), (cb, tb)) = (a.as_chunks::<64>(), b.as_chunks::<64>());
    let (mut acc, zero, ones) = (_mm512_setzero_si512(), _mm512_setzero_si512(), _mm512_set1_epi16(1));
    for (xa, xb) in ca.iter().zip(cb.iter()) {
        // SAFETY: as_chunks::<64> guarantees 64 readable bytes.
        let (va, vb) = unsafe { (_mm512_loadu_si512(xa.as_ptr().cast()), _mm512_loadu_si512(xb.as_ptr().cast())) };
        let sb = _mm512_mask_sub_epi8(vb, _mm512_movepi8_mask(va), zero, vb);
        acc = _mm512_add_epi32(acc, _mm512_madd_epi16(_mm512_maddubs_epi16(_mm512_abs_epi8(va), sb), ones));
    }
    _mm512_reduce_add_epi32(acc).wrapping_add(dot_scalar(ta, tb))
}

#[rustfmt::skip]
fn fastscan_scalar(packed: &[u8], luts: &[i8], num_sub: usize, out: &mut [i32]) {
    let stride = num_sub * 16;
    for (b, chunk) in out.chunks_mut(32).enumerate() {
        chunk.fill(0);
        for s in 0..num_sub {
            let (lo, ro) = (s * 16, b * stride + s * 16);
            for (k, slot) in chunk.iter_mut().enumerate() {
                let byte = packed.get(ro + (k & 15)).copied().unwrap_or(0);
                let nib = if k < 16 { byte & 15 } else { byte >> 4 } as usize;
                *slot = slot.wrapping_add(luts.get(lo + nib).copied().unwrap_or(0) as i32);
            }
        }
    }
}

#[rustfmt::skip]
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn fastscan_avx2(packed: &[u8], luts: &[i8], num_sub: usize, out: &mut [i32]) {
    let (stride, m0f) = (num_sub * 16, _mm_set1_epi8(0x0F));
    for (b, chunk) in out.chunks_mut(32).enumerate() {
        let (mut acc, mut s) = ([0i32; 32], 0usize);
        while s < num_sub {
            let (end, mut slo, mut shi) = ((s + 128).min(num_sub), _mm256_setzero_si256(), _mm256_setzero_si256());
            while s < end {
                // SAFETY: s*16+16 <= luts.len() and b*stride+s*16+16 <= packed.len().
                let (lut, raw) = unsafe { (_mm_loadu_si128(luts.as_ptr().add(s * 16).cast()), _mm_loadu_si128(packed.as_ptr().add(b * stride + s * 16).cast())) };
                let idx = _mm256_set_m128i(_mm_and_si128(_mm_srli_epi16(raw, 4), m0f), _mm_and_si128(raw, m0f));
                let v = _mm256_shuffle_epi8(_mm256_set_m128i(lut, lut), idx);
                slo = _mm256_add_epi16(slo, _mm256_cvtepi8_epi16(_mm256_castsi256_si128(v)));
                shi = _mm256_add_epi16(shi, _mm256_cvtepi8_epi16(_mm256_extracti128_si256::<1>(v)));
                s += 1;
            }
            let mut t16 = [0i16; 32];
            // SAFETY: t16 is a 32-element stack buffer valid for two 256-bit stores.
            unsafe { _mm256_storeu_si256(t16.as_mut_ptr().cast(), slo); _mm256_storeu_si256(t16.as_mut_ptr().add(16).cast(), shi); }
            for (d, &v) in acc.iter_mut().zip(t16.iter()) { *d = d.wrapping_add(v as i32); }
        }
        if let Some(src) = acc.get(..chunk.len()) { chunk.copy_from_slice(src); }
    }
}

fn intersect_scalar_u32(a: &[u32], b: &[u32], out: &mut Vec<u32>) {
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
}

fn intersect_gallop_u32(small: &[u32], large: &[u32], out: &mut Vec<u32>) {
    let mut j = 0usize;
    let n = large.len();
    for &x in small {
        if j >= n {
            break;
        }
        if large[j] < x {
            let mut step = 1usize;
            while j + step < n && large[j + step] < x {
                j += step;
                step <<= 1;
            }
            let hi = (j + step + 1).min(n);
            let rel = large
                .get(j..hi)
                .map_or(0, |s| s.partition_point(|&v| v < x));
            j += rel;
        }
        if j < n && large[j] == x {
            out.push(x);
            j += 1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn intersect_avx2_u32(a: &[u32], b: &[u32], out: &mut Vec<u32>) {
    let (mut i, mut j) = (0usize, 0usize);
    while i + 8 <= a.len() && j + 8 <= b.len() {
        let a_max = a[i + 7];
        let b_max = b[j + 7];
        if a_max < b[j] {
            i += 8;
            continue;
        }
        if b_max < a[i] {
            j += 8;
            continue;
        }
        // SAFETY: i + 8 <= a.len() and j + 8 <= b.len() guarantee 32 readable bytes each.
        let va = unsafe { _mm256_loadu_si256(a.as_ptr().add(i).cast()) };
        // SAFETY: j + 8 <= b.len() guarantees 32 readable bytes.
        let vb = unsafe { _mm256_loadu_si256(b.as_ptr().add(j).cast()) };
        let mut mask = 0u32;
        let vb_rot0 = vb;
        let vb_rot1 = _mm256_shuffle_epi32::<0x39>(vb_rot0);
        let vb_rot2 = _mm256_shuffle_epi32::<0x4E>(vb_rot0);
        let vb_rot3 = _mm256_shuffle_epi32::<0x93>(vb_rot0);
        let vb_swap = _mm256_permute2x128_si256::<0x01>(vb_rot0, vb_rot0);
        let vb_srot1 = _mm256_shuffle_epi32::<0x39>(vb_swap);
        let vb_srot2 = _mm256_shuffle_epi32::<0x4E>(vb_swap);
        let vb_srot3 = _mm256_shuffle_epi32::<0x93>(vb_swap);
        let eq0 = _mm256_or_si256(
            _mm256_or_si256(
                _mm256_cmpeq_epi32(va, vb_rot0),
                _mm256_cmpeq_epi32(va, vb_rot1),
            ),
            _mm256_or_si256(
                _mm256_cmpeq_epi32(va, vb_rot2),
                _mm256_cmpeq_epi32(va, vb_rot3),
            ),
        );
        let eq1 = _mm256_or_si256(
            _mm256_or_si256(
                _mm256_cmpeq_epi32(va, vb_swap),
                _mm256_cmpeq_epi32(va, vb_srot1),
            ),
            _mm256_or_si256(
                _mm256_cmpeq_epi32(va, vb_srot2),
                _mm256_cmpeq_epi32(va, vb_srot3),
            ),
        );
        let eq = _mm256_or_si256(eq0, eq1);
        mask |= _mm256_movemask_ps(_mm256_castsi256_ps(eq)) as u32;
        let mut m = mask;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            out.push(a[i + bit]);
            m &= m - 1;
        }
        match a_max.cmp(&b_max) {
            std::cmp::Ordering::Less => i += 8,
            std::cmp::Ordering::Greater => j += 8,
            std::cmp::Ordering::Equal => {
                i += 8;
                j += 8;
            }
        }
    }
    if let (Some(sa), Some(sb)) = (a.get(i..), b.get(j..))
        && !sa.is_empty()
        && !sb.is_empty()
    {
        intersect_scalar_u32(sa, sb, out);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn bitset_and_avx2(a: &[u64], b: &[u64], out: &mut [u64]) {
    let mut i = 0usize;
    while i + 4 <= out.len() {
        // SAFETY: i + 4 <= a.len(), b.len(), out.len() guarantees 32 bytes each.
        unsafe {
            let va = _mm256_loadu_si256(a.as_ptr().add(i).cast());
            let vb = _mm256_loadu_si256(b.as_ptr().add(i).cast());
            _mm256_storeu_si256(out.as_mut_ptr().add(i).cast(), _mm256_and_si256(va, vb));
        }
        i += 4;
    }
    while i < out.len() {
        out[i] = a[i] & b[i];
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::{SimdKernels, dot_scalar, fastscan_scalar, intersect_scalar_u32};

    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn next_i8_full(&mut self) -> i8 {
            self.next_u64() as i8
        }
        fn next_i8_127(&mut self) -> i8 {
            ((self.next_u64() % 255) as i32 - 127) as i8
        }
    }

    #[test]
    fn scalar_vs_simd_dot_proptest_and_extremes() {
        let mut rng = Rng(0xDEAD_BEEF_CAFE_BABE);
        let mut big_a = vec![0i8; 2048];
        let mut big_b = vec![0i8; 2048];

        let mut dims: Vec<usize> = (1..=100).collect();
        dims.extend([
            127, 128, 129, 255, 256, 257, 263, 511, 512, 767, 768, 769, 1024, 1536,
        ]);

        for &d in &dims {
            for trial in 0..8 {
                let off_a = (trial * 7 + d) % 64;
                let off_b = (trial * 11 + d) % 64;
                for x in &mut big_a[off_a..off_a + d] {
                    *x = rng.next_i8_full();
                }
                for y in &mut big_b[off_b..off_b + d] {
                    *y = rng.next_i8_full();
                }
                let sa = &big_a[off_a..off_a + d];
                let sb = &big_b[off_b..off_b + d];
                assert_eq!(
                    SimdKernels::dot_i8_exact(sa, sb),
                    dot_scalar(sa, sb),
                    "exact mismatch D={d}"
                );

                for x in &mut big_a[off_a..off_a + d] {
                    *x = rng.next_i8_127();
                }
                for y in &mut big_b[off_b..off_b + d] {
                    *y = rng.next_i8_127();
                }
                let sa = &big_a[off_a..off_a + d];
                let sb = &big_b[off_b..off_b + d];
                assert_eq!(
                    SimdKernels::dot_i8_clamped127(sa, sb),
                    dot_scalar(sa, sb),
                    "clamped mismatch D={d}"
                );
            }
        }

        for d in [15usize, 16, 32, 263, 768, 1536] {
            let neg128 = vec![-128i8; d];
            let pos127 = vec![127i8; d];
            let neg127 = vec![-127i8; d];
            assert_eq!(
                SimdKernels::dot_i8_exact(&neg128, &neg128),
                dot_scalar(&neg128, &neg128)
            );
            assert_eq!(
                SimdKernels::dot_i8_exact(&neg128, &pos127),
                dot_scalar(&neg128, &pos127)
            );
            assert_eq!(
                SimdKernels::dot_i8_clamped127(&pos127, &neg127),
                dot_scalar(&pos127, &neg127)
            );
            assert_eq!(
                SimdKernels::dot_i8_clamped127(&neg127, &neg127),
                dot_scalar(&neg127, &neg127)
            );
        }
    }

    #[test]
    fn fastscan_4bit_lut_batch_parity() {
        let mut rng = Rng(0x1234_5678_9ABC_DEF0);
        for num_vecs in [0usize, 1, 7, 31, 32, 33, 64, 129, 257] {
            for num_sub in [0usize, 1, 15, 16, 127, 128, 129, 260] {
                let blocks = num_vecs.div_ceil(32);
                let mut packed = vec![0u8; 1 + blocks * num_sub * 16];
                let mut luts = vec![0i8; 1 + num_sub * 16];
                for p in &mut packed[1..] {
                    *p = rng.next_u64() as u8;
                }
                for l in &mut luts[1..] {
                    *l = rng.next_i8_full();
                }
                let mut got = vec![0i32; num_vecs];
                let mut exp = vec![0i32; num_vecs];
                SimdKernels::fastscan_4bit_lut_batch(&packed[1..], &luts[1..], num_sub, &mut got);
                fastscan_scalar(&packed[1..], &luts[1..], num_sub, &mut exp);
                assert_eq!(got, exp, "fastscan mismatch nv={num_vecs} ns={num_sub}");
            }
        }
    }

    #[test]
    fn intersect_sorted_u32_simd_gallop_and_scalar_parity() {
        let mut rng = Rng(0xCAFE_F00D_1234_5678);
        let mut got = Vec::new();
        let mut exp = Vec::new();
        for &(na, nb) in &[
            (0usize, 0usize),
            (0, 17),
            (1, 1),
            (3, 128),
            (128, 3),
            (8, 8),
            (15, 16),
            (32, 32),
            (64, 65),
            (129, 131),
        ] {
            let mut a = Vec::with_capacity(na);
            let mut b = Vec::with_capacity(nb);
            let mut acc = 0u32;
            for _ in 0..na {
                acc = acc.saturating_add(1 + (rng.next_u64() % 5) as u32);
                a.push(acc);
            }
            acc = 0;
            for _ in 0..nb {
                acc = acc.saturating_add(1 + (rng.next_u64() % 5) as u32);
                b.push(acc);
            }
            SimdKernels::intersect_sorted_u32(&a, &b, &mut got);
            exp.clear();
            intersect_scalar_u32(&a, &b, &mut exp);
            assert_eq!(got, exp, "intersect mismatch na={na} nb={nb}");
        }
    }

    #[test]
    fn bitset_and_popcount_and_bm25_batch_parity() {
        let a = [0xFFFF_0000_AAAA_5555u64, 0x0F0F_0F0F_F0F0_F0F0, 3, 7, 15];
        let b = [0x00FF_FF00_AAAA_0000u64, 0xFFFF_0000_0000_FFFF, 1, 5, 8];
        let mut out = [0u64; 5];
        SimdKernels::bitset_and_into(&a, &b, &mut out);
        for i in 0..5 {
            assert_eq!(out[i], a[i] & b[i]);
        }
        let expected_pop: u32 = out.iter().map(|w| w.count_ones()).sum();
        assert_eq!(SimdKernels::bitset_popcount(&out), expected_pop);

        let tfs = [0u16, 1, 3, 3];
        let dls = [0u16, 16, 16, 64];
        let mut scores = [0u32; 4];
        SimdKernels::bm25_score_batch_q16(&tfs, &dls, 16 * 256, 512, 256, &mut scores);
        assert_eq!(scores[0], 0);
        assert!(scores[1] > 0);
        assert!(scores[2] > scores[1]);
        assert!(scores[2] > scores[3]);
        assert!(scores[3] > 0);
    }
}
