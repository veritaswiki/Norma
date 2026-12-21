use crate::compact_codec::compress_frame_high;

#[must_use]
pub fn ncz2_compressed_len(data: &[u8]) -> usize {
    compress_frame_high(data).len()
}

#[must_use]
pub fn ncd_milli_precomputed(x: &[u8], cx: usize, y: &[u8], cy: usize) -> u32 {
    if x.is_empty() && y.is_empty() {
        return 0;
    }
    if x.is_empty() || y.is_empty() {
        return 1_000;
    }
    let mut xy = Vec::with_capacity(x.len() + y.len());
    xy.extend_from_slice(x);
    xy.extend_from_slice(y);
    let cxy = ncz2_compressed_len(&xy);
    let c_min = cx.min(cy);
    let c_max = cx.max(cy).max(1);
    let num = cxy.saturating_sub(c_min) as u64;
    let den = c_max as u64;
    u32::try_from(num.saturating_mul(1_000) / den)
        .unwrap_or(1_000)
        .min(1_000)
}

#[must_use]
pub fn ncd_milli(x: &[u8], y: &[u8]) -> u32 {
    if x.is_empty() && y.is_empty() {
        return 0;
    }
    if x.is_empty() || y.is_empty() {
        return 1_000;
    }
    let cx = ncz2_compressed_len(x);
    let cy = ncz2_compressed_len(y);
    ncd_milli_precomputed(x, cx, y, cy)
}

#[must_use]
pub fn symmetric_ncd_milli(x: &[u8], y: &[u8]) -> u32 {
    if x.is_empty() && y.is_empty() {
        return 0;
    }
    if x.is_empty() || y.is_empty() {
        return 1_000;
    }
    let cx = ncz2_compressed_len(x);
    let cy = ncz2_compressed_len(y);
    let forward = ncd_milli_precomputed(x, cx, y, cy);
    let backward = ncd_milli_precomputed(y, cy, x, cx);
    (forward + backward) / 2
}

#[must_use]
pub fn ncd_similarity_milli(x: &[u8], y: &[u8]) -> u32 {
    1_000u32.saturating_sub(ncd_milli(x, y))
}

#[must_use]
pub fn ncd_similarity_milli_precomputed(x: &[u8], cx: usize, y: &[u8], cy: usize) -> u32 {
    1_000u32.saturating_sub(ncd_milli_precomputed(x, cx, y, cy))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ncd_bounds_empty_and_related_texts() {
        assert_eq!(ncd_milli(b"", b""), 0);
        assert_eq!(ncd_milli(b"abc", b""), 1_000);
        assert_eq!(ncd_similarity_milli(b"", b""), 1_000);
        assert_eq!(ncd_similarity_milli(b"abc", b""), 0);

        let a = b"postgres connection pool replication lag failover primary replica alert";
        let b = b"postgres connection pool timeout primary replica failover recovery";
        let c = b"monthly invoice credit card billing refund subscription payment";

        let sim_ab = ncd_similarity_milli(a, b);
        let sim_ac = ncd_similarity_milli(a, c);
        assert!(sim_ab <= 1_000);
        assert!(sim_ac <= 1_000);
        assert!(
            sim_ab > sim_ac,
            "expected sim_ab={sim_ab} > sim_ac={sim_ac}"
        );

        let sym_ab = symmetric_ncd_milli(a, b);
        let sym_ba = symmetric_ncd_milli(b, a);
        assert_eq!(sym_ab, sym_ba);
        assert!(sym_ab <= 1_000);
    }
}
