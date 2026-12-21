use crate::epistemic::isqrt_u128;
use crate::tokenize::for_each_embed_feature;

pub const QUANTIZED_DIM: usize = 64;

pub const ZERO_EMBEDDING_RUNTIME_ENFORCED: bool = true;

#[must_use]
pub fn assert_zero_neural_embedder(model_id: &str) -> bool {
    let trimmed = model_id.trim();
    trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("norma-hashchar-v1")
}

pub type QuantizedVec64 = [i8; QUANTIZED_DIM];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbedderError {
    Failed(String),
}

impl std::fmt::Display for EmbedderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(msg) => write!(f, "embedder error: {msg}"),
        }
    }
}

impl std::error::Error for EmbedderError {}

pub trait Embedder: Send + Sync {
    fn model_id(&self) -> &str;

    fn dims(&self) -> usize;

    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedderError>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NoopEmbedder;

impl Embedder for NoopEmbedder {
    fn model_id(&self) -> &str {
        "none"
    }

    fn dims(&self) -> usize {
        0
    }

    fn embed_batch(&self, _texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedderError> {
        Ok(Vec::new())
    }
}

pub fn cosine_similarity_milli(a: &[f32], b: &[f32]) -> i64 {
    if a.is_empty() || a.len() != b.len() {
        return 0;
    }

    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;

    for (&x, &y) in a.iter().zip(b.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return 0;
        }
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }

    let denom = (norm_a * norm_b).sqrt();
    if denom == 0.0 || !denom.is_finite() {
        return 0;
    }

    let cos = (dot / denom).clamp(-1.0, 1.0);
    let scaled = (cos * 1000.0).round();
    if !scaled.is_finite() {
        return 0;
    }

    (scaled as i64).clamp(-1000, 1000)
}

pub fn pack_f32_le(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len().saturating_mul(4));
    for &x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HashCharEmbedder;

impl HashCharEmbedder {
    #[must_use]
    pub fn embed_f32(text: &str) -> [f32; QUANTIZED_DIM] {
        let mut acc = [0.0_f32; QUANTIZED_DIM];
        if text.is_empty() {
            return acc;
        }

        for_each_embed_feature(text, |feat_hash, weight| {
            let bucket = (feat_hash as usize) & (QUANTIZED_DIM - 1);
            let sign = if (feat_hash >> 63) == 0 {
                1.0_f32
            } else {
                -1.0_f32
            };
            acc[bucket] += sign * weight;
        });

        let mut norm_sq = 0.0_f64;
        for &v in &acc {
            let vf = f64::from(v);
            norm_sq += vf * vf;
        }
        if norm_sq <= 1e-12 || !norm_sq.is_finite() {
            return [0.0_f32; QUANTIZED_DIM];
        }

        let inv_norm = (1.0 / norm_sq.sqrt()) as f32;
        for v in &mut acc {
            *v *= inv_norm;
        }
        acc
    }

    #[must_use]
    pub fn embed_i8(text: &str) -> QuantizedVec64 {
        let fvec = Self::embed_f32(text);
        quantize_f32_to_i8(&fvec)
    }
}

impl Embedder for HashCharEmbedder {
    fn model_id(&self) -> &str {
        "norma-hashchar-v1"
    }

    fn dims(&self) -> usize {
        QUANTIZED_DIM
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedderError> {
        Ok(texts.iter().map(|t| Self::embed_f32(t).to_vec()).collect())
    }
}

#[inline]
#[must_use]
pub fn quantize_f32_to_i8(vec: &[f32; QUANTIZED_DIM]) -> QuantizedVec64 {
    let mut out = [0_i8; QUANTIZED_DIM];
    let mut i = 0;
    while i < QUANTIZED_DIM {
        let v = vec[i];
        let q = if v.is_finite() {
            (v * 127.0_f32).round().clamp(-127.0_f32, 127.0_f32) as i8
        } else {
            0
        };
        out[i] = q;
        i += 1;
    }
    out
}

#[inline]
#[must_use]
pub fn dot_i8(a: &QuantizedVec64, b: &QuantizedVec64) -> i32 {
    let mut sum = 0_i32;
    let mut i = 0;
    while i < QUANTIZED_DIM {
        sum += i32::from(a[i]) * i32::from(b[i]);
        i += 1;
    }
    sum
}

#[inline]
#[must_use]
pub fn cosine_i8_milli(a: &QuantizedVec64, b: &QuantizedVec64) -> i32 {
    let mut dot = 0_i64;
    let mut norm_a = 0_u64;
    let mut norm_b = 0_u64;
    let mut i = 0;
    while i < QUANTIZED_DIM {
        let x = i64::from(a[i]);
        let y = i64::from(b[i]);
        dot += x * y;
        norm_a += (x * x) as u64;
        norm_b += (y * y) as u64;
        i += 1;
    }

    if norm_a == 0 || norm_b == 0 {
        return 0;
    }

    let denom = isqrt_u128(u128::from(norm_a) * u128::from(norm_b));
    if denom == 0 {
        return 0;
    }

    let neg = dot < 0;
    let abs_dot = dot.unsigned_abs();
    let scaled = (u128::from(abs_dot) * 1_000 + (denom / 2)) / denom;
    let clamped = i32::try_from(scaled.min(1_000)).unwrap_or(1_000);
    if neg { -clamped } else { clamped }
}

pub fn unpack_f32_le(bytes: &[u8]) -> Option<Vec<f32>> {
    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(chunks.len());
    for &chunk in chunks {
        out.push(f32::from_le_bytes(chunk));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noop_embedder_contract() {
        let emb = NoopEmbedder;
        assert_eq!(emb.model_id(), "none");
        assert_eq!(emb.dims(), 0);
        let res = emb
            .embed_batch(&["alpha", "beta"])
            .expect("noop embedder must succeed");
        assert!(res.is_empty());
    }

    #[test]
    fn cosine_similarity_standard_cases() {
        assert_eq!(cosine_similarity_milli(&[1.0, 0.0], &[1.0, 0.0]), 1000);
        assert_eq!(cosine_similarity_milli(&[1.0, 0.0], &[-1.0, 0.0]), -1000);
        assert_eq!(cosine_similarity_milli(&[1.0, 0.0], &[0.0, 1.0]), 0);
        assert_eq!(cosine_similarity_milli(&[3.0, 4.0], &[6.0, 8.0]), 1000);

        assert_eq!(cosine_similarity_milli(&[1.0, 0.0], &[1.0, 1.0]), 707);
    }

    #[test]
    fn cosine_similarity_edge_cases() {
        assert_eq!(cosine_similarity_milli(&[], &[]), 0);
        assert_eq!(cosine_similarity_milli(&[1.0], &[1.0, 2.0]), 0);
        assert_eq!(cosine_similarity_milli(&[0.0, 0.0], &[1.0, 2.0]), 0);
        assert_eq!(cosine_similarity_milli(&[1.0, 2.0], &[0.0, 0.0]), 0);
        assert_eq!(cosine_similarity_milli(&[f32::NAN, 1.0], &[1.0, 1.0]), 0);
        assert_eq!(
            cosine_similarity_milli(&[f32::INFINITY, 1.0], &[1.0, 1.0]),
            0
        );
    }

    #[test]
    fn pack_unpack_f32_roundtrip() {
        let original = vec![0.0_f32, -1.5, 3.25, f32::MIN_POSITIVE, 123_456.75];
        let packed = pack_f32_le(&original);
        assert_eq!(packed.len(), original.len() * 4);
        let unpacked = unpack_f32_le(&packed).expect("valid 4-byte aligned buffer");
        assert_eq!(unpacked, original);

        assert_eq!(unpack_f32_le(&[]), Some(Vec::new()));
        assert_eq!(unpack_f32_le(&[1, 2, 3]), None);
        assert_eq!(unpack_f32_le(&[1, 2, 3, 4, 5]), None);
    }

    #[test]
    fn hash_char_embedder_determinism_quantized_dot_and_bilingual_similarity() {
        let emb = HashCharEmbedder;
        assert_eq!(emb.model_id(), "norma-hashchar-v1");
        assert_eq!(emb.dims(), QUANTIZED_DIM);

        let batch = emb
            .embed_batch(&["观测站节点", "127.0.0.1:19420"])
            .expect("hash char embedder batch must succeed");
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].len(), QUANTIZED_DIM);
        assert_eq!(batch[1].len(), QUANTIZED_DIM);

        let v_cjk_1 = HashCharEmbedder::embed_i8("观测站节点天文图像自动化处理");
        let v_cjk_2 = HashCharEmbedder::embed_i8("观测站节点天文图像自动化处理");
        assert_eq!(v_cjk_1, v_cjk_2);
        assert_eq!(cosine_i8_milli(&v_cjk_1, &v_cjk_2), 1_000);
        assert!(dot_i8(&v_cjk_1, &v_cjk_2) > 15_000);

        let neg: QuantizedVec64 = v_cjk_1.map(|x| -x);
        assert_eq!(cosine_i8_milli(&v_cjk_1, &neg), -1_000);

        let zero = HashCharEmbedder::embed_i8("");
        assert_eq!(zero, [0_i8; QUANTIZED_DIM]);
        assert_eq!(dot_i8(&zero, &v_cjk_1), 0);
        assert_eq!(cosine_i8_milli(&zero, &v_cjk_1), 0);

        let v_cjk_q = HashCharEmbedder::embed_i8("观测站天文图像");
        let v_unrel = HashCharEmbedder::embed_i8("banana elephant guitar orchestra");
        let sim_cjk = cosine_i8_milli(&v_cjk_1, &v_cjk_q);
        let sim_unrel = cosine_i8_milli(&v_cjk_1, &v_unrel);
        assert!(
            sim_cjk > 400 && sim_cjk > sim_unrel + 300,
            "expected strong CJK similarity ({sim_cjk}) >> unrelated ({sim_unrel})"
        );

        let v_kebab = HashCharEmbedder::embed_i8("norma-eval");
        let v_snake = HashCharEmbedder::embed_i8("norma_eval");
        let sim_sep = cosine_i8_milli(&v_kebab, &v_snake);
        assert!(
            sim_sep >= 600,
            "expected kebab/snake high similarity, got {sim_sep}"
        );

        let v_bind_a = HashCharEmbedder::embed_i8("svc:norma.bind_addr");
        let v_bind_b = HashCharEmbedder::embed_i8("bind_adr");
        let sim_typo = cosine_i8_milli(&v_bind_a, &v_bind_b);
        assert!(
            sim_typo > 150,
            "expected positive typo similarity via char 3-grams, got {sim_typo}"
        );
    }
}
