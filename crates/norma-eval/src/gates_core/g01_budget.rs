use norma_core::json::JsonValue;
use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, CompactStep, GuardPolarity, MAX_COMPILE_BYTES,
    ScopeKey, WitnessKind, estimate_tokens,
};
use norma_store::{AssertRequest, CompileRequest, NormaStore, PutBlobRequest};

use crate::eval_json as json;

use crate::harness::{
    DeterministicRng, GateOutcome, GateResult, TempWorkDir, execute_gate, verify_norm1_framing,
};

#[must_use]
pub fn run_g01() -> GateResult {
    execute_gate("G01", "Hard Token-Budget Enforcement", || {
        let dir = TempWorkDir::new("g01")?;
        let store = NormaStore::open_dir(dir.path()).map_err(|e| format!("open store: {e}"))?;
        let mut rng = DeterministicRng::for_gate(1);
        let space = "g01-budget";

        let blob_kinds = [
            BlobKind::UnifiedDiff,
            BlobKind::CodeSlice,
            BlobKind::DiagnosticLog,
            BlobKind::Json,
            BlobKind::Script,
            BlobKind::TextUtf8,
        ];
        let mut blob_ids = Vec::with_capacity(12);
        for i in 0..12 {
            let kind = blob_kinds[i % blob_kinds.len()];
            let payload = format!(
                "artifact_{i}: 海镜台确定性内存测试 diff::norma_core::compile_context() 🚀 #{}\n",
                rng.hex(24)
            )
            .repeat(6);
            let meta = store
                .put_blob(PutBlobRequest {
                    space_id: space.to_string(),
                    kind,
                    hint: format!("blob_hint_{i}_测试"),
                    data: payload.into_bytes(),
                    actor_harness: "eval".to_string(),
                    actor_agent: "g01".to_string(),
                    session_id: "seed".to_string(),
                    now_ms: None,
                })
                .map_err(|e| format!("put_blob {i}: {e}"))?;
            blob_ids.push(meta.blob_id);
        }

        let cjk_snippets = [
            "海镜台节点内存内核确定性编译",
            "固定前缀缓存稳定零幻觉验证",
            "词法检索与图扩展预算严格截断",
            "多智能体并发因果分叉隔离校验",
        ];
        let emoji_snippets = ["🚀⚡🔒", "🧪📦✅", "🛡️🔍⚙️", "🌐🔥💎"];
        let code_snippets = [
            "fn compile<T: Send>(x: &[u8]) -> Result<usize, E> { x.len() }",
            "SELECT row_id FROM atoms WHERE status IN ('active','contested')",
            "PRAGMA journal_mode=WAL; BEGIN IMMEDIATE; COMMIT;",
            "crate::compiler::compile_context(&input)? // => tok<=B",
        ];

        let mut seeded_state = 0usize;
        let mut seeded_operator = 0usize;
        let mut seeded_guard = 0usize;

        for i in 0..500usize {
            let ws = format!("ws-{}", i % 3);
            let repo = if i % 5 == 0 {
                None
            } else {
                Some(format!("repo-{}", i % 4))
            };
            let scope = if i < 12 {
                ScopeKey::global()
            } else {
                ScopeKey {
                    workspace: Some(ws),
                    repo,
                    task: None,
                    session: None,
                }
            };

            let (kind, witness) = match i % 10 {
                0 => {
                    seeded_guard += 1;
                    let hard_pin = i < 120;
                    let witness = if i < 60 {
                        WitnessKind::PrincipalDirective
                    } else {
                        WitnessKind::ToolReceipt
                    };
                    let pol = if i % 20 == 0 {
                        GuardPolarity::Forbid
                    } else {
                        GuardPolarity::Require
                    };
                    let cjk = *rng.pick(&cjk_snippets);
                    let emoji = *rng.pick(&emoji_snippets);
                    (
                        AtomKind::Guard {
                            target: format!("svc:guard_{i:03}"),
                            polarity: pol,
                            rule: format!("rule_{i}:{cjk}:{emoji}"),
                            redirect: if pol == GuardPolarity::Forbid {
                                Some(format!("safe_alt_{i}"))
                            } else {
                                None
                            },
                            hard_pin,
                        },
                        witness,
                    )
                }
                1 | 2 => {
                    seeded_operator += 1;
                    let code = *rng.pick(&code_snippets);
                    let cjk = *rng.pick(&cjk_snippets);
                    let step_count = rng.next_range(1, 4);
                    let mut steps = Vec::with_capacity(step_count);
                    for s in 0..step_count {
                        let prefix: String = code.chars().take(28).collect();
                        steps.push(CompactStep {
                            cmd: format!("step_{s}_{i}:{prefix}"),
                            expect: if s == 0 { Some("ok".to_string()) } else { None },
                        });
                    }
                    (
                        AtomKind::Operator {
                            domain: format!("op:dom_{:02}", i % 25),
                            match_terms: vec![
                                format!("kw_{}", i % 17),
                                cjk.chars().take(6).collect(),
                                "SQLITE_BUSY".to_string(),
                            ],
                            steps,
                            postcondition: format!("post_{i}_ok"),
                        },
                        WitnessKind::TestPass,
                    )
                }
                _ => {
                    seeded_state += 1;
                    let value = match i % 8 {
                        0 => AtomValue::Literal(format!(
                            "ascii_{i}_{} {}",
                            rng.alnum(14),
                            *rng.pick(&code_snippets)
                        )),
                        1 => AtomValue::Literal(format!(
                            "{} {} item_{i}",
                            *rng.pick(&cjk_snippets),
                            *rng.pick(&emoji_snippets)
                        )),
                        2 => AtomValue::Literal(format!(
                            "mix_{i}::{}|{}|{}",
                            *rng.pick(&emoji_snippets),
                            cjk_snippets[i % cjk_snippets.len()],
                            rng.hex(10)
                        )),
                        3 => AtomValue::BlobRef(blob_ids[i % blob_ids.len()].clone()),
                        4 => AtomValue::Tuple(vec![
                            AtomValue::Sym(format!("sym:node_{:03}", (i + 1) % 500)),
                            AtomValue::Int(i64::try_from(i).unwrap_or(0)),
                            AtomValue::Bool(i % 2 == 0),
                        ]),
                        5 => AtomValue::Int(i64::try_from(i * 17 + 3).unwrap_or(0)),
                        6 => AtomValue::Sym(format!("svc:dep_{:03}", (i + 7) % 120)),
                        _ => {
                            AtomValue::Literal(format!("short_{i}:{}", *rng.pick(&emoji_snippets)))
                        }
                    };
                    (
                        AtomKind::State {
                            subject: format!("svc:node_{i:03}"),
                            slot: format!("slot_{}", i % 9),
                            cardinality: if i % 11 == 0 {
                                Cardinality::Set
                            } else {
                                Cardinality::Single
                            },
                            value,
                        },
                        WitnessKind::ToolReceipt,
                    )
                }
            };

            let mut req = AssertRequest::new(space, scope, kind, witness);
            req.evidence_ref = format!("eval:g01:seed:{i}");
            if i % 6 == 0 {
                req.deref_blobs.push(blob_ids[i % blob_ids.len()].clone());
            }
            store
                .assert_atom(req)
                .map_err(|e| format!("seed atom {i} failed: {e}"))?;
        }

        let budgets = [64_u32, 128, 256, 512, 1500, 4096, 8192];
        let profiles: [(&str, u32, Option<&str>, Option<&str>); 3] = [
            ("SQLITE_BUSY kw_1 海镜台", 450, Some("ws-0"), Some("repo-0")),
            ("svc:node_001 rule_10 🚀", 0, Some("ws-1"), None),
            ("kw_5 op:dom_01 确定性", 800, Some("ws-2"), Some("repo-2")),
        ];

        let mut total_compiles = 0usize;
        let mut max_bytes_observed = 0usize;
        let mut budget_reports: Vec<JsonValue> = Vec::new();
        let mut violations: Vec<String> = Vec::new();

        for &budget in &budgets {
            let mut max_reported_tok = 0u32;
            let mut max_recounted_tok = 0u32;
            let mut max_len_bytes = 0usize;

            for (p_idx, &(query, prefix_ratio_milli, ws, repo)) in profiles.iter().enumerate() {
                let mut req = CompileRequest::new(space);
                req.session_id = format!("g01-s-{budget}-{p_idx}");
                req.target_scope = ScopeKey {
                    workspace: ws.map(ToOwned::to_owned),
                    repo: repo.map(ToOwned::to_owned),
                    task: None,
                    session: None,
                };
                req.query = query.to_string();
                req.active_symbols = vec![format!("svc:node_{:03}", p_idx * 10 + 1)];
                req.budget_tokens = budget;
                req.prefix_ratio_milli = prefix_ratio_milli;

                let resp = store
                    .compile(req)
                    .map_err(|e| format!("compile budget={budget} profile={p_idx} failed: {e}"))?;
                total_compiles += 1;

                let recounted = estimate_tokens(&resp.full_text);
                let byte_len = resp.full_text.len();

                max_reported_tok = max_reported_tok.max(resp.tokens_used);
                max_recounted_tok = max_recounted_tok.max(recounted);
                max_len_bytes = max_len_bytes.max(byte_len);
                max_bytes_observed = max_bytes_observed.max(byte_len);

                if resp.tokens_used > budget {
                    violations.push(format!(
                        "budget={budget} p={p_idx}: tokens_used={} > budget",
                        resp.tokens_used
                    ));
                }
                if recounted > budget {
                    violations.push(format!(
                        "budget={budget} p={p_idx}: estimate_tokens(full_text)={recounted} > budget"
                    ));
                }
                if byte_len > MAX_COMPILE_BYTES {
                    violations.push(format!(
                        "budget={budget} p={p_idx}: byte_len={byte_len} > {MAX_COMPILE_BYTES}"
                    ));
                }
                if let Err(frame_err) = verify_norm1_framing(&resp.full_text) {
                    violations.push(format!(
                        "budget={budget} p={p_idx}: framing error: {frame_err}"
                    ));
                }
            }

            budget_reports.push(json!({
                "budget": budget,
                "max_tokens_used": max_reported_tok,
                "max_recounted_tokens": max_recounted_tok,
                "max_bytes": max_len_bytes,
            }));
        }

        let metrics = json!({
            "seeded_atoms": seeded_state + seeded_operator + seeded_guard,
            "seeded_state": seeded_state,
            "seeded_operator": seeded_operator,
            "seeded_guard": seeded_guard,
            "seeded_blobs": blob_ids.len(),
            "budgets_tested": budgets,
            "total_compiles": total_compiles,
            "max_bytes_observed": max_bytes_observed,
            "violations_count": violations.len(),
            "per_budget": budget_reports,
        });

        if violations.is_empty() {
            Ok(GateOutcome::pass(
                metrics,
                format!(
                    "500 mixed atoms compiled across {} runs (7 budgets 64..=8192): 0 budget/byte/framing violations",
                    total_compiles
                ),
            ))
        } else {
            Ok(GateOutcome::fail(
                metrics,
                format!("G01 violations: {}", violations.join("; ")),
            ))
        }
    })
}
