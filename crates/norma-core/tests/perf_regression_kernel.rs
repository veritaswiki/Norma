use std::hint::black_box;
use std::time::Instant;

use norma_core::{
    ActiveStateGraph, ExemplarKnnIndex, LabeledExemplar, Redactor, SvoFact,
    SymbolicEnsembleClassifier, SymbolicSample, compress_frame, decompress_frame,
    for_each_doc_token_hash,
};

#[test]
fn perf_regression_active_state_graph_1k() {
    let mut facts = Vec::with_capacity(1_000);
    for i in 0..500usize {
        facts.push(SvoFact {
            subject: format!("service_{i}"),
            relation: "depends on".to_owned(),
            object: format!("cluster_{i}"),
            timestamp_ms: 1_700_000_000_000 + i as i64,
            active: true,
        });
        facts.push(SvoFact {
            subject: format!("cluster_{i}"),
            relation: "hosted in".to_owned(),
            object: format!("region_{}", i % 16),
            timestamp_ms: 1_700_000_000_500 + i as i64,
            active: true,
        });
    }
    let graph = ActiveStateGraph::from_facts(&facts);
    let queries = [
        "service_42 depends on hosted in",
        "service_199 depends on hosted in",
        "service_404 depends on hosted in",
        "service_7 depends on hosted in",
    ];
    let iters = 2_000usize;
    let start = Instant::now();
    let mut resolved = 0usize;
    for i in 0..iters {
        let q = queries[i % queries.len()];
        let res = graph.resolve_query(black_box(q), 3);
        if res.answer.is_some() {
            resolved += 1;
        }
    }
    let elapsed_us = start.elapsed().as_micros().max(1);
    let qps = (iters as u128 * 1_000_000) / elapsed_us;
    println!("[PERF] graph_resolve_1k: {iters} queries in {elapsed_us}us ({qps} QPS)");
    assert_eq!(resolved, iters);
    #[cfg(not(debug_assertions))]
    assert!(qps >= 10_000, "graph_resolve_1k regressed: {qps} QPS");
}

#[test]
fn perf_regression_symbolic_classifier_500() {
    let mut samples = Vec::with_capacity(500);
    for i in 0..500usize {
        let cls = i % 10;
        samples.push(SymbolicSample {
            id: format!("s_{i}"),
            text: format!(
                "domain_{cls} module_{cls} incident runbook latency spike region_{}",
                i % 7
            ),
            label: format!("label_{cls}"),
        });
    }
    let clf = SymbolicEnsembleClassifier::train(&samples);
    let iters = 2_000usize;
    let start = Instant::now();
    let mut hits = 0usize;
    for i in 0..iters {
        let cls = i % 10;
        let q = format!("domain_{cls} module_{cls} incident runbook latency spike");
        let res = clf.classify(black_box(&q), 50);
        if res.predicted_label == format!("label_{cls}") {
            hits += 1;
        }
    }
    let elapsed_us = start.elapsed().as_micros().max(1);
    let qps = (iters as u128 * 1_000_000) / elapsed_us;
    println!("[PERF] symbolic_classify_500: {iters} queries in {elapsed_us}us ({qps} QPS)");
    assert_eq!(hits, iters);
    #[cfg(not(debug_assertions))]
    assert!(qps >= 5_000, "symbolic_classify_500 regressed: {qps} QPS");
}

#[test]
fn perf_regression_exemplar_knn_1k() {
    let mut exemplars = Vec::with_capacity(1_000);
    for i in 0..1_000usize {
        let cls = i % 10;
        exemplars.push(LabeledExemplar {
            id: format!("ex_{i}"),
            text: format!(
                "category_{cls} telemetry checkpoint shard_{} retry policy budget",
                i % 30
            ),
            label: format!("cat_{cls}"),
        });
    }
    let idx = ExemplarKnnIndex::build(&exemplars);
    let iters = 2_000usize;
    let start = Instant::now();
    let mut hits = 0usize;
    for i in 0..iters {
        let cls = i % 10;
        let q = format!("category_{cls} telemetry checkpoint retry policy");
        if let Some(res) = idx.predict(black_box(&q), 5)
            && res.predicted_label == format!("cat_{cls}")
        {
            hits += 1;
        }
    }
    let elapsed_us = start.elapsed().as_micros().max(1);
    let qps = (iters as u128 * 1_000_000) / elapsed_us;
    println!("[PERF] exemplar_knn_1k: {iters} queries in {elapsed_us}us ({qps} QPS)");
    assert_eq!(hits, iters);
    #[cfg(not(debug_assertions))]
    assert!(qps >= 3_000, "exemplar_knn_1k regressed: {qps} QPS");
}

#[test]
fn perf_regression_tokenizer_and_prefilter() {
    let sample = "service_alpha::worker_pool latency_p99=42ms region=us-west-2 status=healthy";
    let iters = 50_000usize;
    let start = Instant::now();
    let mut total_tokens = 0u64;
    for _ in 0..iters {
        for_each_doc_token_hash(black_box(sample), |h| {
            total_tokens = total_tokens.wrapping_add(h & 1);
        });
    }
    let tok_us = start.elapsed().as_micros().max(1);
    let tok_qps = (iters as u128 * 1_000_000) / tok_us;
    println!("[PERF] tokenize_zero_alloc: {iters} docs in {tok_us}us ({tok_qps} docs/s)");
    black_box(total_tokens);

    let redactor = Redactor::global();
    let start_r = Instant::now();
    let mut clean = 0usize;
    for _ in 0..iters {
        let cow = redactor.redact_cow(black_box(sample));
        if matches!(cow, std::borrow::Cow::Borrowed(_)) {
            clean += 1;
        }
    }
    let red_us = start_r.elapsed().as_micros().max(1);
    let red_qps = (iters as u128 * 1_000_000) / red_us;
    println!("[PERF] redact_clean_prefilter: {iters} scans in {red_us}us ({red_qps} scans/s)");
    assert_eq!(clean, iters);
    #[cfg(not(debug_assertions))]
    {
        assert!(
            tok_qps >= 100_000,
            "tokenize_zero_alloc regressed: {tok_qps}"
        );
        assert!(
            red_qps >= 200_000,
            "redact_clean_prefilter regressed: {red_qps}"
        );
    }
}

#[test]
fn perf_regression_compact_codec_roundtrip() {
    let mut payload = Vec::with_capacity(16_384);
    for i in 0..256usize {
        payload.extend_from_slice(
            format!("record_id={i:04} status=active scope=workspace/repo/task shard=alpha\n")
                .as_bytes(),
        );
    }
    let iters = 200usize;
    let start = Instant::now();
    let mut total_bytes = 0usize;
    for _ in 0..iters {
        let compressed = compress_frame(black_box(&payload));
        let restored = decompress_frame(black_box(&compressed));
        assert!(restored.is_ok());
        if let Ok(buf) = restored {
            total_bytes += buf.len();
        }
    }
    let elapsed_us = start.elapsed().as_micros().max(1);
    let mb_s = (total_bytes as u128) / elapsed_us;
    println!("[PERF] compact_codec_rt: {total_bytes}B in {elapsed_us}us ({mb_s} MB/s)");
    assert_eq!(total_bytes, payload.len() * iters);
    #[cfg(not(debug_assertions))]
    assert!(mb_s >= 20, "compact_codec_rt regressed: {mb_s} MB/s");
}
