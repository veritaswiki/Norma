use crate::budget::estimate_tokens;
use crate::narrative_slice_engine::{
    DOCTREE_L3_MAX_BYTES, DOCTREE_L3_PLUS_L2_MAX_BYTES, DOCTREE_MAX_DEREF_BYTES,
    DefaultNarrativeSlicingEngine, MAX_INDEXED_BLOB_BYTES, NarrativeSliceAblationConfig,
    NarrativeSlicingSubEngine,
};

fn assert_spans_gap_free(text: &str, spans: &[crate::BlobTileSpan]) {
    let cap_end = {
        let mut end = MAX_INDEXED_BLOB_BYTES.min(text.len());
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        end
    };
    let capped = &text[..cap_end];
    if capped.trim().is_empty() {
        assert!(spans.is_empty());
        return;
    }
    assert!(!spans.is_empty(), "non-empty text must produce spans");
    let first_non_ws = capped
        .char_indices()
        .find(|&(_, c)| !c.is_whitespace())
        .map_or(0, |(i, _)| i);
    let last_non_ws_end = capped
        .char_indices()
        .rev()
        .find(|&(_, c)| !c.is_whitespace())
        .map_or(capped.len(), |(i, c)| i + c.len_utf8());
    assert!(
        (spans[0].byte_start as usize) <= first_non_ws,
        "first span starts at {} after first non-ws byte {}",
        spans[0].byte_start,
        first_non_ws
    );
    let last = spans.last().expect("last span");
    assert!(
        (last.byte_end as usize) >= last_non_ws_end,
        "last span ends at {} before last non-ws byte {}",
        last.byte_end,
        last_non_ws_end
    );
    for (idx, sp) in spans.iter().enumerate() {
        let bs = sp.byte_start as usize;
        let be = sp.byte_end as usize;
        assert!(
            bs < be && be <= capped.len(),
            "invalid span {idx}: {bs}..{be}"
        );
        assert!(capped.is_char_boundary(bs), "start not char boundary: {bs}");
        assert!(capped.is_char_boundary(be), "end not char boundary: {be}");
    }
    for w in spans.windows(2) {
        assert!(
            w[1].byte_start > w[0].byte_start,
            "spans must strictly advance: {:?} -> {:?}",
            w[0],
            w[1]
        );
        let gap = capped
            .get((w[0].byte_end as usize)..(w[1].byte_start as usize))
            .unwrap_or("");
        assert!(
            w[1].byte_start <= w[0].byte_end || gap.trim().is_empty(),
            "unindexed byte gap detected between {} and {}: {:?}",
            w[0].byte_end,
            w[1].byte_start,
            gap
        );
    }
}

#[test]
fn blob_tiling_covers_full_4mib_without_16kib_truncation() {
    let mut big = String::with_capacity(4 * 1024 * 1024 + 8_192);
    for i in 0..55_000 {
        big.push_str(&format!(
            "Record {i}: Maritime telemetry station logged wind readings near marker_{i}.\n"
        ));
    }
    assert!(big.len() > MAX_INDEXED_BLOB_BYTES);

    let engine = DefaultNarrativeSlicingEngine::new(NarrativeSliceAblationConfig::all_enabled());
    let spans = engine.slice_blob_tiles_4mib(&big);
    assert!(
        spans.len() > 500,
        "expected >500 800-token tiles across 4 MiB, got {}",
        spans.len()
    );
    assert_spans_gap_free(&big, &spans);
    assert!(
        spans[1].byte_start < spans[0].byte_end,
        "adjacent tiles must overlap"
    );

    let off = DefaultNarrativeSlicingEngine::new(NarrativeSliceAblationConfig::all_disabled());
    assert!(off.slice_blob_tiles_4mib(&big).is_empty());
}

#[test]
fn blob_tiling_cjk_mixed_and_dense_boundaries_have_zero_gaps() {
    let engine = DefaultNarrativeSlicingEngine::new(NarrativeSliceAblationConfig::all_enabled());

    let mut pure_cjk = String::new();
    for i in 0..320 {
        pure_cjk.push_str(&format!(
            "第{i}段观测记录显示星图节点运行平稳没有丢包也没有产生边界空洞线索编号CLUE_{i}。"
        ));
    }
    let cjk_spans = engine.slice_blob_tiles_4mib(&pure_cjk);
    assert!(cjk_spans.len() >= 10);
    assert_spans_gap_free(&pure_cjk, &cjk_spans);
    for w in cjk_spans.windows(2) {
        assert!(
            w[1].byte_start < w[0].byte_end,
            "CJK adjacent tiles must overlap: {}..{} -> {}..{}",
            w[0].byte_start,
            w[0].byte_end,
            w[1].byte_start,
            w[1].byte_end
        );
    }

    let mut mixed = String::new();
    for i in 0..240 {
        mixed.push_str(&format!(
            "节点{i}同步完成；alpha_beta_{i}:status=ok,metric=99.4%！LOST_CLUE_XYZZY_{i}结束。\n"
        ));
    }
    let mixed_spans = engine.slice_blob_tiles_4mib(&mixed);
    assert!(mixed_spans.len() >= 6);
    assert_spans_gap_free(&mixed, &mixed_spans);
    for i in [0usize, 15, 16, 17, 45, 120, 239] {
        let needle = format!("LOST_CLUE_XYZZY_{i}");
        let pos = mixed.find(&needle).expect("needle in mixed");
        let end = pos + needle.len();
        let covered = mixed_spans
            .iter()
            .any(|sp| (sp.byte_start as usize) <= pos && (sp.byte_end as usize) >= end);
        assert!(
            covered,
            "clue {needle} at {pos}..{end} must be fully covered"
        );
    }

    let mut dense_code = String::new();
    for i in 0..400 {
        dense_code.push_str(&format!("fn_k{i}(x,y,z)->Result<u64,Err{i}>;"));
    }
    let code_spans = engine.slice_blob_tiles_4mib(&dense_code);
    assert_spans_gap_free(&dense_code, &code_spans);

    assert!(engine.slice_blob_tiles_4mib("").is_empty());
    assert!(engine.slice_blob_tiles_4mib("   \n\t  ").is_empty());
    let single_cjk = engine.slice_blob_tiles_4mib("中");
    assert_eq!(single_cjk.len(), 1);
    assert_eq!((single_cjk[0].byte_start, single_cjk[0].byte_end), (0, 3));
}

#[test]
fn doctree_v3_pyramid_enforces_three_act_quota_low_budget_and_ablation() {
    let mut doc = String::new();
    doc.push_str(
        "Chapter 1\nElena Vance moved to Harbor North and joined Marcus Chen at the observatory team.\n",
    );
    for i in 0..700 {
        doc.push_str(&format!(
            "In opening phase record {i}, Elena Vance and Marcus Chen calibrated optical mirrors at Harbor North.\n"
        ));
    }
    doc.push_str(
        "Chapter 10\nElena Vance, Marcus Chen, and Priya Nair discovered a telemetry fault and decided to reroute the relay.\n",
    );
    for i in 0..2_000 {
        doc.push_str(&format!(
            "During middle milestone {i}, Priya Nair revealed sensor drift while Elena Vance and Marcus Chen changed the schedule.\n"
        ));
    }
    doc.push_str(
        "Chapter 25\nFinally, Elena Vance and Priya Nair resolved the relay outage and returned to Summit Base.\n",
    );
    for i in 0..700 {
        doc.push_str(&format!(
            "In final resolution entry {i}, Elena Vance and Priya Nair concluded the audit and departed Summit Base.\n"
        ));
    }

    let engine = DefaultNarrativeSlicingEngine::new(NarrativeSliceAblationConfig::all_enabled());
    let pyr = engine.build_doctree_v3_pyramid("observatory_log", "b3:deadbeef1234", &doc, 1_100);
    assert!(pyr.l3_bytes <= DOCTREE_L3_MAX_BYTES);
    assert!(estimate_tokens(&pyr.l3_synopsis) <= 1_100);
    assert!(pyr.act1_bytes > 0 && pyr.act2_bytes > 0 && pyr.act3_bytes > 0);
    assert!(pyr.l3_synopsis.contains("[ACT_I 0%..20% | 35%]"));
    assert!(pyr.l3_synopsis.contains("[ACT_II 20%..80% | 40%]"));
    assert!(pyr.l3_synopsis.contains("[ACT_III 80%..100% | 25%]"));
    assert!(pyr.l3_synopsis.contains("Elena") || pyr.l3_synopsis.contains("Harbor"));
    assert!(pyr.l3_synopsis.contains("Priya") || pyr.l3_synopsis.contains("telemetry"));
    assert!(pyr.l3_synopsis.contains("Summit") || pyr.l3_synopsis.contains("resolved"));

    let low_pyr = engine.build_doctree_v3_pyramid("observatory_log", "b3:deadbeef1234", &doc, 96);
    assert!(
        estimate_tokens(&low_pyr.l3_synopsis) <= 96,
        "L3 synopsis exceeded low budget 96: got {} tokens",
        estimate_tokens(&low_pyr.l3_synopsis)
    );
    assert!(low_pyr.l3_bytes <= DOCTREE_L3_MAX_BYTES);

    let all_arcs = engine.render_doctree_all_arcs(&pyr, DOCTREE_MAX_DEREF_BYTES);
    assert!(all_arcs.len() <= DOCTREE_L3_PLUS_L2_MAX_BYTES);
    assert!(all_arcs.len() <= DOCTREE_MAX_DEREF_BYTES);
    assert!(
        all_arcs.len() >= 6_000,
        "expected rich L3+L2 packing in 10-14 KiB window, got {} bytes",
        all_arcs.len()
    );
    assert!(all_arcs.contains("[DOCTREE_V3_L2_ARCS]"));
    assert!(all_arcs.contains("@blob:b3:deadbeef1234["));

    let off = DefaultNarrativeSlicingEngine::new(NarrativeSliceAblationConfig::all_disabled());
    let off_pyr = off.build_doctree_v3_pyramid("observatory_log", "b3:deadbeef1234", &doc, 600);
    assert!(off_pyr.l3_synopsis.is_empty());
    assert!(off_pyr.l2_arcs.is_empty());
    assert!(
        off.render_doctree_all_arcs(&pyr, DOCTREE_MAX_DEREF_BYTES)
            .is_empty()
    );
    assert!(
        off.analyze_subquery_coverage("car cover and detailing spray", "car cover")
            .is_empty()
    );
}

#[test]
fn subquery_coverage_detects_conjunctive_and_comparative_legs() {
    let engine = DefaultNarrativeSlicingEngine::new(NarrativeSliceAblationConfig::all_enabled());
    let legs = engine.analyze_subquery_coverage(
        "car cover and detailing spray",
        "bought a new car cover on tuesday",
    );
    assert_eq!(legs.len(), 2);
    assert!(legs[0].covered);
    assert!(!legs[1].covered);
    assert!(legs[1].missing_terms.contains(&"detailing".to_string()));

    let cmp_legs = engine.analyze_subquery_coverage(
        "compare warehouse sensor latency vs gateway packet loss",
        "warehouse sensor latency remained steady at 12ms",
    );
    assert!(cmp_legs.len() >= 2);
    assert!(cmp_legs.iter().any(|l| l.covered));
    assert!(cmp_legs.iter().any(|l| !l.covered));
}
