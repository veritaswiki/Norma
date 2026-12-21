use std::collections::BTreeMap;
use std::time::Instant;

use norma_core::json::{JsonValue, ToJson};
use norma_core::{
    Cardinality, DEFAULT_SKELETON_SECTIONS, ExemplarKnnIndex, LOSSLESS_TILE_CHARS, LabeledExemplar,
    ScopeKey, WitnessKind, compute_pairwise_day_diffs, extract_all_dates_with_anchor,
    extract_month_day_with_year, fold_long_document_dual_track,
    verify_query_text_evidence_alignment,
};
use norma_store::FoldedDocumentRequest;

use super::{elapsed_ms_since, make_state_item, median_f64, open_normal_store, recall_contains};
use crate::harness::{DeterministicRng, TempWorkDir};

const G21_HOP2_DISTRACTORS: usize = 120;
const G21_KNN_CATEGORIES: usize = 8;
const G21_KNN_EXEMPLARS_PER_CAT: usize = 1_000;
const G21_KNN_K: usize = 7;
const G21_KNN_MAX_MEDIAN_MS: f64 = 10.0;
const G21_NARRATIVE_CHAPTERS: usize = 40;
const G21_NEEDLE_CHAPTER: usize = 28;
pub(super) const G21_NEEDLE_TOKEN: &str = "quartz-lantern-8841";

pub(super) struct KernelAccuracyResult {
    pub(super) passed: bool,
    pub(super) hop3_forward_ok: bool,
    pub(super) hop3_reverse_ok: bool,
    pub(super) knn_median_ms: f64,
    pub(super) knn_accuracy_pct: f64,
    pub(super) knn_exemplar_count: usize,
    pub(super) folding_doc_bytes: usize,
    pub(super) folding_tile_count: usize,
    pub(super) folding_lossless_ok: bool,
    pub(super) folding_rank1_ok: bool,
    pub(super) date_single_ok: bool,
    pub(super) date_diff_days: i64,
    pub(super) date_diff_ok: bool,
    pub(super) qualifier_mismatch_flagged: bool,
    pub(super) qualifier_match_clean: bool,
    pub(super) temp_cleanup_ok: bool,
}

impl ToJson for KernelAccuracyResult {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("passed".into(), self.passed.to_json());
        m.insert("hop3_forward_ok".into(), self.hop3_forward_ok.to_json());
        m.insert("hop3_reverse_ok".into(), self.hop3_reverse_ok.to_json());
        m.insert("knn_median_ms".into(), self.knn_median_ms.to_json());
        m.insert("knn_accuracy_pct".into(), self.knn_accuracy_pct.to_json());
        m.insert(
            "knn_exemplar_count".into(),
            self.knn_exemplar_count.to_json(),
        );
        m.insert("folding_doc_bytes".into(), self.folding_doc_bytes.to_json());
        m.insert(
            "folding_tile_count".into(),
            self.folding_tile_count.to_json(),
        );
        m.insert(
            "folding_lossless_ok".into(),
            self.folding_lossless_ok.to_json(),
        );
        m.insert("folding_rank1_ok".into(), self.folding_rank1_ok.to_json());
        m.insert("date_single_ok".into(), self.date_single_ok.to_json());
        m.insert("date_diff_days".into(), self.date_diff_days.to_json());
        m.insert("date_diff_ok".into(), self.date_diff_ok.to_json());
        m.insert(
            "qualifier_mismatch_flagged".into(),
            self.qualifier_mismatch_flagged.to_json(),
        );
        m.insert(
            "qualifier_match_clean".into(),
            self.qualifier_match_clean.to_json(),
        );
        m.insert("temp_cleanup_ok".into(), self.temp_cleanup_ok.to_json());
        JsonValue::Object(m)
    }
}

pub(super) fn build_synthetic_long_narrative() -> String {
    let mut out = String::with_capacity(170 * 1024);
    for ch in 0..G21_NARRATIVE_CHAPTERS {
        let ch_num = ch + 1;
        out.push_str(&format!("# Chapter {ch_num:02}: Meridian Station Log\n\n"));
        for para in 0..24usize {
            if ch == G21_NEEDLE_CHAPTER && para == 12 {
                out.push_str(&format!(
                    "Archival audit entry: the sealed vault cipher at sector north-seven is {G21_NEEDLE_TOKEN} verified by custodian record.\n"
                ));
            } else {
                out.push_str(&format!(
                    "Log entry ch={ch_num:02} p={para:02}: routine atmospheric pressure telemetry recorded along corridor ridge sector_{:02} with nominal relay status.\n",
                    (ch + para) % 12
                ));
            }
        }
        out.push('\n');
    }
    out
}

fn verify_knn_classification(rng: &mut DeterministicRng) -> (f64, f64, usize, usize) {
    let category_vocab: [(&str, [&str; 4]); G21_KNN_CATEGORIES] = [
        (
            "cat_astronomy",
            ["orbital", "nebula", "telescope", "parallax"],
        ),
        (
            "cat_botany",
            ["chlorophyll", "rhizome", "petal", "photosynthesis"],
        ),
        ("cat_geology", ["basalt", "tectonic", "sediment", "magma"]),
        (
            "cat_acoustics",
            ["harmonic", "decibel", "resonance", "timbre"],
        ),
        (
            "cat_maritime",
            ["starboard", "rudder", "buoyancy", "harbor"],
        ),
        (
            "cat_metallurgy",
            ["alloy", "annealing", "smelting", "temper"],
        ),
        (
            "cat_cartography",
            ["meridian", "isobar", "topography", "contour"],
        ),
        (
            "cat_optics",
            ["refraction", "prism", "aperture", "diffraction"],
        ),
    ];

    let total_exemplars = G21_KNN_CATEGORIES * G21_KNN_EXEMPLARS_PER_CAT;
    let mut exemplars = Vec::with_capacity(total_exemplars);
    for (cat_idx, (label, vocab)) in category_vocab.iter().enumerate() {
        for j in 0..G21_KNN_EXEMPLARS_PER_CAT {
            let noise = rng.next_usize(10_000);
            exemplars.push(LabeledExemplar {
                id: format!("ex_{cat_idx}_{j:04}"),
                text: format!(
                    "sample {} {} {} metric_{noise:04}",
                    vocab[j % 4],
                    vocab[(j + 1) % 4],
                    vocab[(j + 2) % 4]
                ),
                label: (*label).to_string(),
            });
        }
    }
    let knn_index = ExemplarKnnIndex::build(&exemplars);

    let mut knn_samples_ms = Vec::with_capacity(10);
    let mut knn_correct = 0usize;
    for q_idx in 0..10usize {
        let (expected_label, vocab) = category_vocab[q_idx % G21_KNN_CATEGORIES];
        let query = format!("classify {} {} {}", vocab[0], vocab[2], vocab[3]);
        let t0 = Instant::now();
        let pred = knn_index.predict(&query, G21_KNN_K);
        knn_samples_ms.push(elapsed_ms_since(t0));
        if pred
            .as_ref()
            .is_some_and(|r| r.predicted_label == expected_label)
        {
            knn_correct += 1;
        }
    }
    (
        median_f64(&knn_samples_ms),
        (knn_correct as f64 / 10.0) * 100.0,
        knn_correct,
        total_exemplars,
    )
}

pub(super) fn verify_model_kernel(seed: u64) -> Result<KernelAccuracyResult, String> {
    let mut rng = DeterministicRng::new(seed ^ 0x2104_0004);
    let dir_path;
    let hop3_forward_ok;
    let hop3_reverse_ok;
    let folding_doc_bytes;
    let folding_tile_count;
    let folding_lossless_ok;
    let folding_rank1_ok;

    {
        let work_dir = TempWorkDir::new("g21-kernel")?;
        dir_path = work_dir.path().to_path_buf();
        let store = open_normal_store(work_dir.path(), "kernel store")?;

        let mut chain_items = Vec::with_capacity(G21_HOP2_DISTRACTORS + 3);
        let hops = [
            (
                "node_alpha",
                "node_alpha connects directly to node_beta via conduit_ab",
            ),
            (
                "node_beta",
                "node_beta forwards packets to node_gamma via relay_bc",
            ),
            (
                "node_gamma",
                "node_gamma terminates at node_delta with beacon_omega",
            ),
        ];
        for (subj, text) in hops {
            chain_items.push(make_state_item(
                "chain_sp",
                subj,
                "links_to",
                Cardinality::Set,
                text,
            ));
        }
        for d in 0..G21_HOP2_DISTRACTORS {
            chain_items.push(make_state_item(
                "chain_sp",
                "node_beta",
                format!("distractor_{d:03}"),
                Cardinality::Single,
                format!("node_beta auxiliary telemetry branch aux_branch_{d:03}"),
            ));
        }
        let _ = store
            .assert_batch(chain_items)
            .map_err(|e| format!("G21 3-hop chain ingest: {e}"))?;

        hop3_forward_ok = recall_contains(
            &store,
            "chain_sp",
            "node_alpha",
            20,
            "node_delta",
            "3-hop forward recall",
        )?;
        hop3_reverse_ok = recall_contains(
            &store,
            "chain_sp",
            "node_delta",
            20,
            "node_alpha",
            "3-hop reverse recall",
        )?;

        let doc_text = build_synthetic_long_narrative();
        folding_doc_bytes = doc_text.len();
        let (fold_index, tiles) = fold_long_document_dual_track(
            "synth_chronicle_01",
            &doc_text,
            DEFAULT_SKELETON_SECTIONS,
        );
        folding_tile_count = tiles.len();
        let tiles_cover_all = tiles.first().is_some_and(|t| t.byte_start == 0)
            && tiles.last().is_some_and(|t| t.byte_end == doc_text.len())
            && tiles
                .windows(2)
                .all(|w| w[1].byte_start <= w[0].byte_end && w[0].byte_end > w[0].byte_start);
        folding_lossless_ok = fold_index.total_bytes == doc_text.len()
            && !fold_index.sections.is_empty()
            && !tiles.is_empty()
            && tiles_cover_all
            && LOSSLESS_TILE_CHARS >= 3_200;

        let folded_resp = store
            .assert_folded_document(FoldedDocumentRequest {
                space_id: "fold_sp".to_string(),
                doc_id: "synth_chronicle_01".to_string(),
                scope: ScopeKey::global(),
                content: doc_text,
                max_section_bytes: 4_096,
                witness_kind: WitnessKind::ToolReceipt,
                actor_harness: "norma_eval".to_string(),
                actor_agent: "g21".to_string(),
                session_id: "g21-fold".to_string(),
                now_ms: None,
            })
            .map_err(|e| format!("G21 assert_folded_document: {e}"))?;

        let tile_hits = store
            .search_folded_document_tiles(
                "fold_sp",
                &folded_resp.blob_id,
                "sealed vault cipher north-seven quartz-lantern-8841",
                5,
            )
            .map_err(|e| format!("G21 search_folded_document_tiles: {e}"))?;
        folding_rank1_ok = tile_hits
            .first()
            .is_some_and(|hit| hit.text.contains(G21_NEEDLE_TOKEN));
    }

    let (knn_median_ms, knn_accuracy_pct, knn_correct, knn_exemplar_count) =
        verify_knn_classification(&mut rng);

    let single_dates = extract_month_day_with_year("Departure scheduled on March 15", 2026);
    let date_single_ok = single_dates.first().map(String::as_str) == Some("2026-03-15");
    let extracted_dates = extract_all_dates_with_anchor(
        "Event started March 15 and concluded April 4.",
        Some("2026-01-01"),
    );
    let diffs = compute_pairwise_day_diffs(&extracted_dates);
    let date_diff_days = diffs
        .iter()
        .find(|d| d.days_diff.abs() == 20)
        .map_or(0, |d| d.days_diff.abs());
    let date_diff_ok = extracted_dates.len() >= 2 && date_diff_days == 20;

    let mismatch_rep = verify_query_text_evidence_alignment(
        "Which depot does the sister manage?",
        &["The brother manages the northern depot.".to_string()],
    );
    let match_rep = verify_query_text_evidence_alignment(
        "Which depot does the sister manage?",
        &["The sister manages the northern depot.".to_string()],
    );
    let qualifier_mismatch_flagged = mismatch_rep.has_mismatch;
    let qualifier_match_clean = !match_rep.has_mismatch;

    let temp_cleanup_ok = !dir_path.exists();
    let passed = hop3_forward_ok
        && hop3_reverse_ok
        && knn_median_ms < G21_KNN_MAX_MEDIAN_MS
        && knn_correct == 10
        && folding_lossless_ok
        && folding_rank1_ok
        && date_single_ok
        && date_diff_ok
        && qualifier_mismatch_flagged
        && qualifier_match_clean
        && temp_cleanup_ok;

    Ok(KernelAccuracyResult {
        passed,
        hop3_forward_ok,
        hop3_reverse_ok,
        knn_median_ms,
        knn_accuracy_pct,
        knn_exemplar_count,
        folding_doc_bytes,
        folding_tile_count,
        folding_lossless_ok,
        folding_rank1_ok,
        date_single_ok,
        date_diff_days,
        date_diff_ok,
        qualifier_mismatch_flagged,
        qualifier_match_clean,
        temp_cleanup_ok,
    })
}
