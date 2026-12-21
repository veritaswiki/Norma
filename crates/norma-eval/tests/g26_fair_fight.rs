#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;
use std::time::Instant;

use norma_core::fxhash::{FxHashMap, FxHashSet};
use norma_core::g26_budget::{
    EqualBudgetConfig, G26_EQUAL_BUDGET_TOKENS, distill_equal_budget_pack, infer_g26_query_mode,
};
use norma_core::json::{ToJson, to_json_string};
use norma_core::messy_corpus::{build_messy_bilingual_corpus, score_messy_candidates};
use norma_core::tier0_solver::{
    ActiveStateGraph, DatedEvidence, SvoFact, SymbolicEnsembleClassifier, SymbolicSample,
    Tier0Decision, compute_deduplicated_count, compute_idf_filtered_date_diff,
};
use norma_core::{AtomKind, AtomValue, BlobKind, Cardinality, ScopeKey, WitnessKind};
use norma_store::bulk::{BulkAtomInput, BulkBlobInput, BulkIngestItem};
use norma_store::{
    AssertRequest, CompileRequest, NormaStore, RecallRequest, sidecar_field_path, sidecar_shm_path,
    sidecar_wal_path,
};

fn dir_total_bytes(root: &Path) -> u64 {
    let mut total = 0_u64;
    let Ok(entries) = fs::read_dir(root) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            total = total.saturating_add(dir_total_bytes(&path));
        } else if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

#[test]
fn g26_1_equal_budget_bilingual_messy_coverage() {
    let suite = build_messy_bilingual_corpus(0x0000_0626_u64);
    assert!(!suite.documents.is_empty());
    assert!(!suite.queries.is_empty());

    let doc_index: FxHashMap<&str, _> = suite
        .documents
        .iter()
        .map(|doc| (doc.id.as_str(), doc))
        .collect();

    let mut total_expected: usize = 0;
    let mut covered_expected: usize = 0;
    let mut max_tokens: u32 = 0;
    let mut sum_tokens: u64 = 0;
    let mut sum_snr_per_1k_milli: u64 = 0;

    for q in &suite.queries {
        let cands = score_messy_candidates(&q.query, &suite.documents);
        let mode = infer_g26_query_mode(&q.query);
        let cfg = EqualBudgetConfig::default_for(&q.group_id, mode);
        let pack = distill_equal_budget_pack(&q.query, &cands, &[], &cfg, None);

        assert!(
            pack.telemetry.total_tokens <= G26_EQUAL_BUDGET_TOKENS,
            "query '{}' exceeded token budget: {} > {}",
            q.query,
            pack.telemetry.total_tokens,
            G26_EQUAL_BUDGET_TOKENS
        );
        assert!(
            pack.telemetry.distinct_sessions >= q.expected_min_sessions,
            "query '{}' distinct sessions {} < expected {}",
            q.query,
            pack.telemetry.distinct_sessions,
            q.expected_min_sessions
        );

        max_tokens = max_tokens.max(pack.telemetry.total_tokens);
        sum_tokens = sum_tokens.saturating_add(u64::from(pack.telemetry.total_tokens));
        sum_snr_per_1k_milli =
            sum_snr_per_1k_milli.saturating_add(pack.telemetry.snr_per_1k_tokens_milli);

        let selected_ids: FxHashSet<&str> =
            pack.selected.iter().map(|item| item.id.as_str()).collect();
        for expected_id in &q.expected_evidence_ids {
            total_expected = total_expected.saturating_add(1);
            if selected_ids.contains(expected_id.as_str()) {
                covered_expected = covered_expected.saturating_add(1);
            }
        }

        if let Some(expected_days) = q.expected_day_diff {
            let dated: Vec<DatedEvidence> = pack
                .selected
                .iter()
                .filter_map(|sel| {
                    doc_index.get(sel.id.as_str()).map(|doc| DatedEvidence {
                        id: sel.id.clone(),
                        text: doc.body.clone(),
                        anchor_iso: Some(doc.timestamp_iso.clone()),
                    })
                })
                .collect();
            let ans = compute_idf_filtered_date_diff(&q.query, &dated).unwrap_or_else(|| {
                panic!("missing date diff for query '{}'", q.query);
            });
            assert_eq!(
                ans.abs_days, expected_days,
                "date diff mismatch for query '{}'",
                q.query
            );
        }
    }

    assert!(total_expected > 0);
    assert!(
        covered_expected * 100 >= total_expected * 95,
        "evidence coverage below 95%: {}/{}",
        covered_expected,
        total_expected
    );

    let query_count = suite.queries.len().max(1);
    let mean_tokens = sum_tokens as f64 / query_count as f64;
    let coverage_pct = (covered_expected as f64 * 100.0) / total_expected as f64;
    let mean_snr_per_1k_milli = sum_snr_per_1k_milli / query_count as u64;

    println!(
        "G26_1_METRICS: max_tokens={} mean_tokens={:.2} coverage_pct={:.2} mean_snr_per_1k_milli={}",
        max_tokens, mean_tokens, coverage_pct, mean_snr_per_1k_milli
    );
}

#[test]
fn g26_2_tier0_rust_solver_latency_and_zero_typo_overfit() {
    let facts = vec![
        SvoFact {
            subject: "service_a".to_string(),
            relation: "routes_to".to_string(),
            object: "db_legacy".to_string(),
            timestamp_ms: 1_000,
            active: true,
        },
        SvoFact {
            subject: "service_a".to_string(),
            relation: "routes_to".to_string(),
            object: "db_primary".to_string(),
            timestamp_ms: 2_000,
            active: true,
        },
        SvoFact {
            subject: "db_primary".to_string(),
            relation: "routes_to".to_string(),
            object: "cluster_west".to_string(),
            timestamp_ms: 2_100,
            active: true,
        },
        SvoFact {
            subject: "cluster_west".to_string(),
            relation: "routes_to".to_string(),
            object: "region_sg".to_string(),
            timestamp_ms: 2_200,
            active: true,
        },
        SvoFact {
            subject: "region_sg".to_string(),
            relation: "routes_to".to_string(),
            object: "failover_jp".to_string(),
            timestamp_ms: 2_300,
            active: true,
        },
        SvoFact {
            subject: "db_legacy".to_string(),
            relation: "routes_to".to_string(),
            object: "region_retracted".to_string(),
            timestamp_ms: 2_900,
            active: false,
        },
    ];
    let graph = ActiveStateGraph::from_facts(&facts);
    let resolved = graph.resolve_hops(
        "service_a",
        &["routes_to", "routes_to", "routes_to", "routes_to"],
        4,
    );
    assert_eq!(resolved.answer.as_deref(), Some("failover_jp"));
    assert_eq!(resolved.hops.len(), 4);
    assert!(
        graph
            .resolve_hops("db_legacy", &["routes_to"], 2)
            .answer
            .is_none()
    );

    let raw_samples = [
        (
            "postgres primary replica failover latency spike wal checkpoint",
            "database_failover",
        ),
        (
            "数据库主从切换失败 复制延迟告警 WAL归档积压",
            "database_failover",
        ),
        (
            "sqlite wal busy timeout lock contention transaction rollback",
            "database_failover",
        ),
        (
            "主库宕机后只读副本提升 备库同步追平检查",
            "database_failover",
        ),
        (
            "pgbouncer connection pool exhausted failover switchover",
            "database_failover",
        ),
        ("存储引擎磁盘刷盘变慢 主从复制中断恢复", "database_failover"),
        (
            "tls certificate rotation mTLS expiry x509 handshake rejected",
            "security_audit",
        ),
        (
            "密钥轮换审计 权限最小化原则 RBAC策略越权检查",
            "security_audit",
        ),
        (
            "oauth jwt signature verification failed token revocation",
            "security_audit",
        ),
        (
            "安全漏洞扫描 CVE高危修复 防火墙白名单策略",
            "security_audit",
        ),
        (
            "secret leak scanner api key rotated zero trust policy",
            "security_audit",
        ),
        (
            "客户端证书过期导致双向认证失败 安全审计日志",
            "security_audit",
        ),
        (
            "monthly invoice billing overage quota limit exceeded seat tier",
            "billing_quota",
        ),
        (
            "账单费用超额 配额上限触发 套餐升级与发票对账",
            "billing_quota",
        ),
        (
            "stripe subscription renewal charge failed usage metering",
            "billing_quota",
        ),
        ("租户调用配额耗尽 计费周期结算与预算告警", "billing_quota"),
        (
            "enterprise plan credit balance refund invoice receipt",
            "billing_quota",
        ),
        ("月度用量账单核对 免费额度用完后按量扣费", "billing_quota"),
        (
            "canary deployment rollout helm chart rollback ci pipeline",
            "release_pipeline",
        ),
        (
            "灰度发布流水线失败 镜像构建回滚 金丝雀流量切换",
            "release_pipeline",
        ),
        (
            "cargo release artifact checksum github actions build matrix",
            "release_pipeline",
        ),
        (
            "版本发布窗口 自动化集成测试通过后全量上线",
            "release_pipeline",
        ),
        (
            "blue green deployment tag v2.4.1 smoke test regression",
            "release_pipeline",
        ),
        (
            "构建产物签名校验 生产环境分批发布与一键回滚",
            "release_pipeline",
        ),
    ];
    let training_samples: Vec<SymbolicSample> = raw_samples
        .iter()
        .enumerate()
        .map(|(idx, (text, label))| SymbolicSample {
            id: format!("s_{idx:02}"),
            text: (*text).to_string(),
            label: (*label).to_string(),
        })
        .collect();
    assert!(training_samples.len() >= 24);

    let classifier = SymbolicEnsembleClassifier::train(&training_samples);

    let eval_cases = [
        (
            "wal checkpoint backlog during postgres replica failover",
            "database_failover",
        ),
        ("数据库主从切换和复制延迟怎么排查", "database_failover"),
        (
            "sqlite transaction rollback busy timeout lock",
            "database_failover",
        ),
        (
            "x509 tls certificate expiry mTLS handshake error",
            "security_audit",
        ),
        ("RBAC权限审计与密钥轮换策略检查", "security_audit"),
        (
            "jwt signature invalid and oauth token revocation",
            "security_audit",
        ),
        (
            "invoice billing overage and seat quota limit",
            "billing_quota",
        ),
        ("租户配额耗尽触发预算和账单告警", "billing_quota"),
        (
            "stripe subscription renewal usage metering charge",
            "billing_quota",
        ),
        (
            "canary rollout rollback in ci deployment pipeline",
            "release_pipeline",
        ),
        ("灰度发布金丝雀流量切换和镜像回滚", "release_pipeline"),
        (
            "blue green deployment release tag smoke test",
            "release_pipeline",
        ),
    ];
    assert!(eval_cases.len() >= 12);

    let mut correct = 0_usize;
    let mut direct_hits = 0_usize;
    for (query, expected_label) in &eval_cases {
        let res = classifier.classify(query, 50);
        assert!(res.top_candidates.len() <= 4);
        if res.decision == Tier0Decision::DirectAnswer {
            direct_hits = direct_hits.saturating_add(1);
        }
        if res.predicted_label == *expected_label {
            correct = correct.saturating_add(1);
        }
    }
    assert!(direct_hits > 0);
    assert!(
        correct * 100 >= eval_cases.len() * 90,
        "classifier accuracy below 90%: {}/{}",
        correct,
        eval_cases.len()
    );

    let tie = classifier.classify("database failover or security tls billing canary", 999);
    assert_eq!(tie.decision, Tier0Decision::Tier1TieBreak);
    assert!(!tie.top_candidates.is_empty());
    assert!(tie.top_candidates.len() <= 4);

    let mut latencies_us = Vec::with_capacity(200);
    for idx in 0..200_usize {
        let (q, _) = eval_cases[idx % eval_cases.len()];
        let start = Instant::now();
        let _ = classifier.classify(q, 50);
        latencies_us.push(start.elapsed().as_micros());
    }
    latencies_us.sort_unstable();
    let p50_us = latencies_us[latencies_us.len() / 2];
    let max_p50_us: u128 = if cfg!(debug_assertions) { 5_000 } else { 400 };
    assert!(
        p50_us <= max_p50_us,
        "tier0 classifier p50 latency {}us exceeded {}us",
        p50_us,
        max_p50_us
    );

    let noisy_items = [
        "Redis Cluster Node A",
        "redis   cluster node a!",
        "Postgres Primary",
        "postgres primary",
        "Kafka Broker 01",
        "  kafka broker 01  ",
    ];
    assert_eq!(compute_deduplicated_count(&noisy_items).count, 3);

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let audited_files = [
        "../norma-core/src/tier0_solver.rs",
        "../norma-core/src/tier0_classifier.rs",
        "../norma-core/src/g26_budget.rs",
        "../norma-core/src/messy_corpus.rs",
        "../norma-core/src/messy_corpus_data.rs",
    ];
    let forbidden_tokens = [
        "counselling",
        "bussiness",
        "recieve",
        "seperate",
        concat!("open", "viking"),
    ];
    for rel_path in &audited_files {
        let full_path = manifest_dir.join(rel_path);
        let content = fs::read_to_string(&full_path)
            .unwrap_or_else(|err| panic!("failed to read {}: {}", full_path.display(), err));
        let lower = content.to_ascii_lowercase();
        for forbidden in &forbidden_tokens {
            assert!(
                !lower.contains(forbidden),
                "forbidden overfit token '{}' found in {}",
                forbidden,
                rel_path
            );
        }
    }

    let accuracy_pct = (correct as f64 * 100.0) / eval_cases.len() as f64;
    println!(
        "G26_2_METRICS: tier0_p50_us={} accuracy_pct={:.2}",
        p50_us, accuracy_pct
    );
}

#[test]
fn g26_3_zero_wipe_persistent_db_10k_cumulative_ingest() {
    let tmp = norma_store::TempDirGuard::new("g26-fair-fight").expect("tempdir");
    let store = NormaStore::open_dir(tmp.path()).expect("open_dir");

    let mut total_ingested: usize = 0;
    let mut wal_peak_bytes: u64 = 0;

    for group_idx in 0..5_usize {
        let space_id = format!("g26_group_{}", group_idx);
        let mut items = Vec::with_capacity(2_000);

        for rec_idx in 0..2_000_usize {
            let global_seq = group_idx * 2_000 + rec_idx;
            let ts_ms = 1_700_000_000_000_i64 + (global_seq as i64 * 1_000);
            if rec_idx % 2 == 0 {
                let text = if group_idx == 0 && rec_idx == 0 {
                    "g26_alpha_genesis_marker_0000 persistent zero wipe anchor record".to_string()
                } else {
                    format!(
                        "g26_state group={} seq={} status=healthy latency_ms={}",
                        group_idx,
                        rec_idx,
                        10 + (rec_idx % 40)
                    )
                };
                let mut atom = BulkAtomInput::new(
                    space_id.clone(),
                    ScopeKey::global(),
                    AtomKind::State {
                        subject: format!("entity_{}", rec_idx % 64),
                        slot: format!("slot_{}", rec_idx),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Literal(text),
                    },
                    WitnessKind::ToolReceipt,
                );
                atom.now_ms = Some(ts_ms);
                items.push(BulkIngestItem::Atom(Box::new(atom)));
            } else {
                let payload = format!(
                    "g26_blob group={} seq={} digest={} payload=telemetry_event_stream",
                    group_idx,
                    rec_idx,
                    blake3::hash(format!("{}:{}", group_idx, rec_idx).as_bytes()).to_hex()
                );
                let mut blob = BulkBlobInput::text(
                    space_id.clone(),
                    BlobKind::TextUtf8,
                    format!("g26_hint_{}_{}", group_idx, rec_idx),
                    payload,
                );
                blob.now_ms = Some(ts_ms);
                items.push(BulkIngestItem::Blob(blob));
            }
        }

        let batch_len = items.len();
        store.assert_batch(items).expect("assert_batch");
        total_ingested = total_ingested.saturating_add(batch_len);
        for sync_idx in 0..4_usize {
            let sync_req = AssertRequest::new(
                space_id.clone(),
                ScopeKey::global(),
                AtomKind::State {
                    subject: format!("g26_sync_group_{group_idx}"),
                    slot: format!("checkpoint_{sync_idx}"),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!("group_{group_idx}_sync_{sync_idx}")),
                },
                WitnessKind::ToolReceipt,
            );
            store.assert_atom(sync_req).expect("assert_atom sync");
        }
        total_ingested = total_ingested.saturating_add(4);

        let db_path = store.db_path();
        let wal_bytes = fs::metadata(sidecar_wal_path(db_path))
            .map(|m| m.len())
            .unwrap_or(0);
        let _shm_bytes = fs::metadata(sidecar_shm_path(db_path))
            .map(|m| m.len())
            .unwrap_or(0);
        let _field_bytes = fs::metadata(sidecar_field_path(db_path))
            .map(|m| m.len())
            .unwrap_or(0);
        wal_peak_bytes = wal_peak_bytes.max(wal_bytes);
    }

    assert!(total_ingested >= 10_000);
    assert!(
        wal_peak_bytes <= 4 * 1024 * 1024,
        "WAL peak {} exceeded 4 MiB",
        wal_peak_bytes
    );

    let recall_resp = store
        .recall(&RecallRequest::new(
            "g26_group_0",
            "g26_alpha_genesis_marker_0000",
        ))
        .expect("recall g26_group_0");
    let recall_json = to_json_string(&recall_resp.to_json());
    assert!(
        recall_json.contains("g26_alpha_genesis_marker_0000"),
        "earliest g26_group_0 marker missing after 10k cumulative ingest"
    );

    let mut compile_req = CompileRequest::new("g26_group_0");
    compile_req.query = "g26_alpha_genesis_marker_0000".to_string();
    compile_req.budget_tokens = G26_EQUAL_BUDGET_TOKENS;
    let _compile_probe = store.compile(compile_req).expect("compile g26_group_0");

    let total_dir_bytes = dir_total_bytes(tmp.path());
    assert!(total_dir_bytes > 0);

    println!(
        "G26_3_METRICS: total_records={} total_dir_bytes={} wal_peak_bytes={}",
        total_ingested, total_dir_bytes, wal_peak_bytes
    );
}

#[test]
fn g26_4_frozen_prefix_cache_reuse_100pct() {
    let suite = build_messy_bilingual_corpus(0x0000_0626_u64);
    let pinned_facts = vec![
        "ORG_POLICY: zero-embedding deterministic recall kernel".to_string(),
        "SLO_TARGET: p99 latency under 15ms and token budget <= 1200".to_string(),
        "PRIMARY_REGION: ap-southeast-1 with jp-east failover".to_string(),
        "CACHE_INVARIANT: byte-identical static prefix across same-group queries".to_string(),
    ];

    let mut prev_prefix_hash: Option<String> = None;
    let mut baseline_prefix: Option<String> = None;
    let mut baseline_hash: Option<String> = None;
    let mut unchanged_count: usize = 0;

    for idx in 0..50_usize {
        let query = format!(
            "query_{:02} failover incident latency 检查变更与时间线 step_{}",
            idx,
            idx % 7
        );
        let cands = score_messy_candidates(&query, &suite.documents);
        let cfg = EqualBudgetConfig::default_for("g26_cache_group", infer_g26_query_mode(&query));
        let pack = distill_equal_budget_pack(
            &query,
            &cands,
            &pinned_facts,
            &cfg,
            prev_prefix_hash.as_deref(),
        );

        assert!(pack.telemetry.total_tokens <= G26_EQUAL_BUDGET_TOKENS);

        if idx == 0 {
            assert!(!pack.frozen_prefix.is_empty());
            assert!(!pack.telemetry.prefix_hash_hex.is_empty());
            baseline_prefix = Some(pack.frozen_prefix.clone());
            baseline_hash = Some(pack.telemetry.prefix_hash_hex.clone());
        } else {
            assert_eq!(
                pack.frozen_prefix.as_bytes(),
                baseline_prefix.as_deref().unwrap_or("").as_bytes(),
                "frozen_prefix bytes drifted at query {}",
                idx
            );
            assert_eq!(
                pack.telemetry.prefix_hash_hex.as_str(),
                baseline_hash.as_deref().unwrap_or(""),
                "prefix_hash_hex drifted at query {}",
                idx
            );
            assert!(
                pack.telemetry.prefix_unchanged,
                "prefix_unchanged was false at query {}",
                idx
            );
            unchanged_count = unchanged_count.saturating_add(1);
        }

        prev_prefix_hash = Some(pack.telemetry.prefix_hash_hex);
    }

    assert_eq!(unchanged_count, 49);
    let final_hash = baseline_hash.unwrap_or_default();
    println!(
        "G26_4_METRICS: queries=50 prefix_reuse_pct=100.0 prefix_hash={}",
        final_hash
    );
}
