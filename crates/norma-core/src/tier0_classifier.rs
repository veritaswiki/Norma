use std::cell::RefCell;
use std::collections::BTreeSet;

use crate::fxhash::FxHashMap;

use crate::tokenize::for_each_doc_token_hash;

const KNN_K: usize = 5;
const CHAR_NGRAM_CAP_PER_ORDER: usize = 32;
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolicSample {
    pub id: String,
    pub text: String,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier0Decision {
    DirectAnswer,
    Tier1TieBreak,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolicClassification {
    pub predicted_label: String,
    pub decision: Tier0Decision,
    pub confidence_milli: u32,
    pub margin_milli: u32,
    pub top_candidates: Vec<(String, i64)>,
}

impl SymbolicClassification {
    #[must_use]
    pub fn format_classification_task_block(&self) -> String {
        let mut out = String::from(
            "[CLASSIFICATION_TASK]\nClassification task: output ONLY the single best label supported by the candidates below.",
        );
        if !self.predicted_label.is_empty() {
            out.push_str(&format!("\nTop label: {}", self.predicted_label));
        }
        out.push_str(&format!(
            "\nConfidence milli: {} | Margin milli: {}",
            self.confidence_milli, self.margin_milli
        ));
        if !self.top_candidates.is_empty() {
            out.push_str("\nCandidates:");
            for (lbl, score) in &self.top_candidates {
                out.push_str(&format!("\n- label={lbl} score={score}"));
            }
        }
        out.push_str("\n[/CLASSIFICATION_TASK]");
        out
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct FeatureSlot {
    idf: f32,
    total_w_ln1p: f32,
    cent_off: u32,
    cent_len: u32,
    doc_off: u32,
    doc_len: u32,
    cnb_off: u32,
    cnb_len: u32,
}

#[derive(Clone, Debug, Default)]
pub struct SymbolicEnsembleClassifier {
    labels: Vec<String>,
    vocab: FxHashMap<u64, u32>,
    slots: Vec<FeatureSlot>,
    centroid_entries: Vec<(u32, f32)>,
    doc_entries: Vec<(u32, f32)>,
    cnb_delta_entries: Vec<(u32, f32)>,
    cnb_ln_denom: Vec<f32>,
    sample_classes: Vec<u32>,
}

#[derive(Default)]
struct ClassifierScratch {
    hashes: Vec<u64>,
    chars: Vec<char>,
    raw_counts: FxHashMap<u64, f32>,
    q_vec: Vec<(u32, f32)>,
    centroid_scores: Vec<f32>,
    cnb_raw: Vec<f32>,
    knn_scores: Vec<f32>,
    cnb_probs: Vec<f32>,
    ranked: Vec<(usize, i64)>,
    doc_gen: u32,
    doc_scores: Vec<(u32, f32)>,
    touched_docs: Vec<u32>,
}

impl ClassifierScratch {
    fn reset_docs(&mut self, n_docs: usize) {
        self.touched_docs.clear();
        if self.doc_scores.len() < n_docs {
            self.doc_scores.resize(n_docs, (0, 0.0));
        }
        self.doc_gen = self.doc_gen.wrapping_add(1);
        if self.doc_gen == 0 {
            self.doc_scores.fill((0, 0.0));
            self.doc_gen = 1;
        }
    }

    #[inline]
    fn add_doc_score(&mut self, doc_id: u32, delta: f32) {
        let di = doc_id as usize;
        let epoch = self.doc_gen;
        if let Some(slot) = self.doc_scores.get_mut(di) {
            if slot.0 != epoch {
                *slot = (epoch, delta);
                self.touched_docs.push(doc_id);
            } else {
                slot.1 += delta;
            }
        }
    }
}

thread_local! {
    static CLASSIFIER_SCRATCH: RefCell<ClassifierScratch> =
        RefCell::new(ClassifierScratch::default());
}

#[inline]
fn mix_hash(namespace: u64, a: u64, b: u64) -> u64 {
    let mut h = FNV_OFFSET_BASIS ^ namespace;
    h = (h ^ a).wrapping_mul(FNV_PRIME);
    h = (h ^ b).wrapping_mul(FNV_PRIME);
    h
}

fn push_char_ngrams(chars: &[char], n: usize, namespace: u64, counts: &mut FxHashMap<u64, f32>) {
    for win in chars.windows(n).take(CHAR_NGRAM_CAP_PER_ORDER) {
        let mut h = FNV_OFFSET_BASIS ^ namespace;
        for &ch in win {
            h = (h ^ u64::from(ch as u32)).wrapping_mul(FNV_PRIME);
        }
        *counts.entry(h).or_insert(0.0) += 0.5;
    }
}

fn extract_multiscale_features_into(
    text: &str,
    hashes: &mut Vec<u64>,
    chars: &mut Vec<char>,
    counts: &mut FxHashMap<u64, f32>,
) {
    hashes.clear();
    chars.clear();
    counts.clear();
    for_each_doc_token_hash(text, |h| hashes.push(h));

    for &h in hashes.iter() {
        *counts.entry(mix_hash(0x11, h, 0)).or_insert(0.0) += 1.0;
    }
    for win in hashes.windows(2) {
        if let [a, b] = *win {
            *counts.entry(mix_hash(0x22, a, b)).or_insert(0.0) += 1.2;
        }
    }
    for win in hashes.windows(3) {
        if let [a, b, c] = *win {
            let ab = mix_hash(0x33, a, b);
            *counts.entry(mix_hash(0x33, ab, c)).or_insert(0.0) += 1.3;
        }
    }

    let mut prev_space = true;
    for ch in text.chars() {
        if chars.len() >= 64 {
            break;
        }
        if ch.is_whitespace() {
            if !prev_space {
                chars.push(' ');
                prev_space = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                if chars.len() < 64 {
                    chars.push(lc);
                }
            }
            prev_space = false;
        }
    }

    push_char_ngrams(chars, 3, 0x43, counts);
    push_char_ngrams(chars, 4, 0x44, counts);
    push_char_ngrams(chars, 5, 0x45, counts);
}

#[inline]
fn range_of(off: u32, len: u32) -> std::ops::Range<usize> {
    let s = off as usize;
    s..s.saturating_add(len as usize)
}

impl SymbolicEnsembleClassifier {
    #[must_use]
    pub fn train(samples: &[SymbolicSample]) -> Self {
        if samples.is_empty() {
            return Self::default();
        }

        let mut label_set: BTreeSet<String> = BTreeSet::new();
        for s in samples {
            label_set.insert(s.label.clone());
        }
        let labels: Vec<String> = label_set.into_iter().collect();
        let num_classes = labels.len();
        let mut label_to_idx: FxHashMap<&str, usize> =
            FxHashMap::with_capacity_and_hasher(num_classes, Default::default());
        for (idx, lbl) in labels.iter().enumerate() {
            label_to_idx.insert(lbl.as_str(), idx);
        }

        let mut raw_docs: Vec<FxHashMap<u64, f32>> = Vec::with_capacity(samples.len());
        let mut df: FxHashMap<u64, u32> = FxHashMap::default();
        let mut sample_classes: Vec<u32> = Vec::with_capacity(samples.len());
        let (mut hashes_buf, mut chars_buf) = (Vec::new(), Vec::new());

        for s in samples {
            let mut feats = FxHashMap::default();
            extract_multiscale_features_into(&s.text, &mut hashes_buf, &mut chars_buf, &mut feats);
            for &feat in feats.keys() {
                *df.entry(feat).or_insert(0) += 1;
            }
            raw_docs.push(feats);
            let cls = label_to_idx.get(s.label.as_str()).copied().unwrap_or(0);
            sample_classes.push(u32::try_from(cls).unwrap_or(0));
        }

        let n_docs = samples.len() as f32;
        let vocab_len = df.len();
        let mut vocab: FxHashMap<u64, u32> =
            FxHashMap::with_capacity_and_hasher(vocab_len, Default::default());
        let mut idfs: Vec<f32> = Vec::with_capacity(vocab_len);
        for (feat, doc_freq) in df {
            let fid = u32::try_from(idfs.len()).unwrap_or(u32::MAX);
            vocab.insert(feat, fid);
            idfs.push(((n_docs + 1.0) / (doc_freq as f32 + 1.0)).ln() + 1.0);
        }

        let mut centroids: Vec<FxHashMap<u32, f32>> = vec![FxHashMap::default(); num_classes];
        let mut doc_buckets: Vec<Vec<(u32, f32)>> = vec![Vec::new(); vocab_len];
        let mut cnb_class_feat: Vec<FxHashMap<u32, f32>> = vec![FxHashMap::default(); num_classes];
        let mut cnb_total_feat: Vec<f32> = vec![0.0; vocab_len];
        let mut class_sum: Vec<f32> = vec![0.0; num_classes];
        let mut total_sum: f32 = 0.0;
        let mut norm_vec: Vec<(u32, f32)> = Vec::new();

        for (doc_idx, (raw, &cls_u32)) in raw_docs.iter().zip(sample_classes.iter()).enumerate() {
            let cls = cls_u32 as usize;
            norm_vec.clear();
            let mut norm_sq: f32 = 0.0;
            for (&feat, &tf) in raw {
                if let Some(&fid) = vocab.get(&feat)
                    && let Some(&idf_val) = idfs.get(fid as usize)
                {
                    let w = (1.0 + tf.max(0.0).ln_1p()) * idf_val;
                    norm_sq += w * w;
                    norm_vec.push((fid, w));
                }
            }
            let norm = norm_sq.sqrt();
            if norm > 0.0 {
                for (_, w) in &mut norm_vec {
                    *w /= norm;
                }
            }
            let doc_u32 = u32::try_from(doc_idx).unwrap_or(u32::MAX);
            for &(fid, w) in &norm_vec {
                let fi = fid as usize;
                if let Some(centroid) = centroids.get_mut(cls) {
                    *centroid.entry(fid).or_insert(0.0) += w;
                }
                if let Some(b) = doc_buckets.get_mut(fi) {
                    b.push((doc_u32, w));
                }
                if let Some(cf) = cnb_class_feat.get_mut(cls) {
                    *cf.entry(fid).or_insert(0.0) += w;
                }
                if let Some(tf_slot) = cnb_total_feat.get_mut(fi) {
                    *tf_slot += w;
                }
                if let Some(cs) = class_sum.get_mut(cls) {
                    *cs += w;
                }
                total_sum += w;
            }
        }

        let mut cent_buckets: Vec<Vec<(u32, f32)>> = vec![Vec::new(); vocab_len];
        for (cls, centroid) in centroids.iter_mut().enumerate() {
            let norm = centroid.values().map(|v| v * v).sum::<f32>().sqrt();
            let cls_u32 = u32::try_from(cls).unwrap_or(0);
            for (&fid, v) in centroid.iter_mut() {
                if norm > 0.0 {
                    *v /= norm;
                }
                if let Some(b) = cent_buckets.get_mut(fid as usize) {
                    b.push((cls_u32, *v));
                }
            }
        }

        let vocab_size = vocab_len.max(1) as f32;
        let mut cnb_ln_denom: Vec<f32> = Vec::with_capacity(num_classes);
        let mut cnb_delta_buckets: Vec<Vec<(u32, f32)>> = vec![Vec::new(); vocab_len];
        for cls in 0..num_classes {
            let c_sum = class_sum.get(cls).copied().unwrap_or(0.0);
            let denom = (total_sum - c_sum).max(0.0) + vocab_size;
            cnb_ln_denom.push(denom.ln());
            let cls_u32 = u32::try_from(cls).unwrap_or(0);
            if let Some(cf) = cnb_class_feat.get(cls) {
                for (&fid, &cw) in cf {
                    let fi = fid as usize;
                    let tw = cnb_total_feat.get(fi).copied().unwrap_or(cw);
                    let comp_w = (tw - cw).max(0.0);
                    let delta = (tw + 1.0).ln() - (comp_w + 1.0).ln();
                    if let Some(b) = cnb_delta_buckets.get_mut(fi) {
                        b.push((cls_u32, delta));
                    }
                }
            }
        }

        let total_cent: usize = cent_buckets.iter().map(Vec::len).sum();
        let total_docs: usize = doc_buckets.iter().map(Vec::len).sum();
        let total_cnb: usize = cnb_delta_buckets.iter().map(Vec::len).sum();
        let mut centroid_entries = Vec::with_capacity(total_cent);
        let mut doc_entries = Vec::with_capacity(total_docs);
        let mut cnb_delta_entries = Vec::with_capacity(total_cnb);
        let mut slots = Vec::with_capacity(vocab_len);

        for fi in 0..vocab_len {
            let cent_off = u32::try_from(centroid_entries.len()).unwrap_or(u32::MAX);
            if let Some(b) = cent_buckets.get(fi) {
                centroid_entries.extend_from_slice(b);
            }
            let cent_len = u32::try_from(centroid_entries.len())
                .unwrap_or(u32::MAX)
                .saturating_sub(cent_off);

            let doc_off = u32::try_from(doc_entries.len()).unwrap_or(u32::MAX);
            if let Some(b) = doc_buckets.get(fi) {
                doc_entries.extend_from_slice(b);
            }
            let doc_len = u32::try_from(doc_entries.len())
                .unwrap_or(u32::MAX)
                .saturating_sub(doc_off);

            let cnb_off = u32::try_from(cnb_delta_entries.len()).unwrap_or(u32::MAX);
            if let Some(b) = cnb_delta_buckets.get(fi) {
                cnb_delta_entries.extend_from_slice(b);
            }
            let cnb_len = u32::try_from(cnb_delta_entries.len())
                .unwrap_or(u32::MAX)
                .saturating_sub(cnb_off);

            let idf = idfs.get(fi).copied().unwrap_or(1.0);
            let tw = cnb_total_feat.get(fi).copied().unwrap_or(0.0);
            slots.push(FeatureSlot {
                idf,
                total_w_ln1p: (tw + 1.0).ln(),
                cent_off,
                cent_len,
                doc_off,
                doc_len,
                cnb_off,
                cnb_len,
            });
        }

        Self {
            labels,
            vocab,
            slots,
            centroid_entries,
            doc_entries,
            cnb_delta_entries,
            cnb_ln_denom,
            sample_classes,
        }
    }

    fn classify_with_scratch(
        &self,
        text: &str,
        margin_threshold_milli: u32,
        sc: &mut ClassifierScratch,
    ) -> SymbolicClassification {
        let num_classes = self.labels.len();
        if num_classes == 0 {
            return SymbolicClassification {
                predicted_label: String::new(),
                decision: Tier0Decision::Tier1TieBreak,
                confidence_milli: 0,
                margin_milli: 0,
                top_candidates: Vec::new(),
            };
        }

        extract_multiscale_features_into(text, &mut sc.hashes, &mut sc.chars, &mut sc.raw_counts);
        sc.q_vec.clear();
        let mut norm_sq: f32 = 0.0;
        for (&feat, &tf) in &sc.raw_counts {
            if let Some(&fid) = self.vocab.get(&feat)
                && let Some(slot) = self.slots.get(fid as usize)
            {
                let w = (1.0 + tf.max(0.0).ln_1p()) * slot.idf;
                norm_sq += w * w;
                sc.q_vec.push((fid, w));
            }
        }
        let norm = norm_sq.sqrt();
        if norm > 0.0 {
            for (_, w) in &mut sc.q_vec {
                *w /= norm;
            }
        }

        sc.centroid_scores.clear();
        sc.centroid_scores.resize(num_classes, 0.0);
        sc.cnb_raw.clear();
        sc.cnb_raw.resize(num_classes, 0.0);
        sc.reset_docs(self.sample_classes.len());

        let mut sum_qw: f32 = 0.0;
        let mut base_total_ln: f32 = 0.0;

        for i in 0..sc.q_vec.len() {
            let Some(&(fid, qw)) = sc.q_vec.get(i) else {
                continue;
            };
            let Some(slot) = self.slots.get(fid as usize) else {
                continue;
            };
            sum_qw += qw;
            base_total_ln += qw * slot.total_w_ln1p;
            if let Some(slice) = self
                .centroid_entries
                .get(range_of(slot.cent_off, slot.cent_len))
            {
                for &(cls, cw) in slice {
                    if let Some(acc) = sc.centroid_scores.get_mut(cls as usize) {
                        *acc += qw * cw;
                    }
                }
            }
            if let Some(slice) = self.doc_entries.get(range_of(slot.doc_off, slot.doc_len)) {
                for &(doc_id, dw) in slice {
                    sc.add_doc_score(doc_id, qw * dw);
                }
            }
            if let Some(slice) = self
                .cnb_delta_entries
                .get(range_of(slot.cnb_off, slot.cnb_len))
            {
                for &(cls, delta) in slice {
                    if let Some(acc) = sc.cnb_raw.get_mut(cls as usize) {
                        *acc += qw * delta;
                    }
                }
            }
        }

        for (cls, raw) in sc.cnb_raw.iter_mut().enumerate() {
            let ln_denom = self.cnb_ln_denom.get(cls).copied().unwrap_or(0.0);
            *raw += sum_qw * ln_denom - base_total_ln;
        }

        let mut top_k: [(u32, f32); KNN_K] = [(0, 0.0); KNN_K];
        let mut top_k_len = 0usize;
        for &doc_id in &sc.touched_docs {
            let sim = sc.doc_scores.get(doc_id as usize).map_or(0.0, |&(_, s)| s);
            if sim <= 0.0 {
                continue;
            }
            if top_k_len == KNN_K && top_k.get(KNN_K - 1).is_some_and(|&(_, min_s)| sim <= min_s) {
                continue;
            }
            let pos = top_k
                .get(..top_k_len)
                .and_then(|s| s.iter().position(|&(_, s)| sim > s))
                .unwrap_or(top_k_len);
            if pos < KNN_K {
                let end = top_k_len.min(KNN_K - 1);
                for j in (pos..end).rev() {
                    let prev = top_k.get(j).copied();
                    if let (Some(p), Some(dst)) = (prev, top_k.get_mut(j + 1)) {
                        *dst = p;
                    }
                }
                if let Some(dst) = top_k.get_mut(pos) {
                    *dst = (doc_id, sim);
                }
                if top_k_len < KNN_K {
                    top_k_len += 1;
                }
            }
        }

        sc.knn_scores.clear();
        sc.knn_scores.resize(num_classes, 0.0);
        let top_slice = top_k.get(..top_k_len).unwrap_or_default();
        let knn_total: f32 = top_slice.iter().map(|&(_, s)| s).sum();
        if knn_total > 0.0 {
            for &(doc_id, sim) in top_slice {
                if let Some(&cls) = self.sample_classes.get(doc_id as usize)
                    && let Some(slot) = sc.knn_scores.get_mut(cls as usize)
                {
                    *slot += sim / knn_total;
                }
            }
        }

        let max_cnb = sc.cnb_raw.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        sc.cnb_probs.clear();
        sc.cnb_probs.resize(num_classes, 0.0);
        if max_cnb.is_finite() {
            let mut exp_sum: f32 = 0.0;
            for (cls, &val) in sc.cnb_raw.iter().enumerate() {
                let e = (val - max_cnb).exp();
                if let Some(slot) = sc.cnb_probs.get_mut(cls) {
                    *slot = e;
                }
                exp_sum += e;
            }
            if exp_sum > 0.0 {
                for p in &mut sc.cnb_probs {
                    *p /= exp_sum;
                }
            }
        }

        sc.ranked.clear();
        for cls in 0..num_classes {
            let c_sim = sc.centroid_scores.get(cls).copied().unwrap_or(0.0);
            let k_sim = sc.knn_scores.get(cls).copied().unwrap_or(0.0);
            let b_prob = sc.cnb_probs.get(cls).copied().unwrap_or(0.0);
            let combined = 0.40 * c_sim + 0.35 * k_sim + 0.25 * b_prob;
            sc.ranked
                .push((cls, (combined * 1_000_000.0).round() as i64));
        }
        sc.ranked.sort_unstable_by(|a, b| {
            b.1.cmp(&a.1).then_with(|| {
                let la = self.labels.get(a.0).map_or("", String::as_str);
                let lb = self.labels.get(b.0).map_or("", String::as_str);
                la.cmp(lb)
            })
        });

        let top_candidates: Vec<(String, i64)> = sc
            .ranked
            .iter()
            .take(4)
            .filter_map(|&(cls, score)| self.labels.get(cls).map(|l| (l.clone(), score)))
            .collect();

        let predicted_label = top_candidates
            .first()
            .map_or_else(String::new, |(l, _)| l.clone());
        let top1 = sc.ranked.first().map_or(0, |&(_, s)| s.max(0));
        let top2 = sc.ranked.get(1).map_or(0, |&(_, s)| s.max(0));

        let (confidence_milli, margin_milli, decision) = if num_classes == 1 {
            let conf = if sc.q_vec.is_empty() { 0 } else { 1_000 };
            (conf, 1_000, Tier0Decision::DirectAnswer)
        } else {
            let conf = (top1 / 1_000).clamp(0, 1_000) as u32;
            let margin = ((top1 - top2) / 1_000).clamp(0, 1_000) as u32;
            let dec = if margin >= margin_threshold_milli {
                Tier0Decision::DirectAnswer
            } else {
                Tier0Decision::Tier1TieBreak
            };
            (conf, margin, dec)
        };

        SymbolicClassification {
            predicted_label,
            decision,
            confidence_milli,
            margin_milli,
            top_candidates,
        }
    }

    #[must_use]
    pub fn classify(&self, text: &str, margin_threshold_milli: u32) -> SymbolicClassification {
        CLASSIFIER_SCRATCH.with(|cell| {
            if let Ok(mut sc) = cell.try_borrow_mut() {
                self.classify_with_scratch(text, margin_threshold_milli, &mut sc)
            } else {
                let mut fallback = ClassifierScratch::default();
                self.classify_with_scratch(text, margin_threshold_milli, &mut fallback)
            }
        })
    }
}
