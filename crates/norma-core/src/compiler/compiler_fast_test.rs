use crate::budget::{TokenCounter, estimate_tokens};
use crate::canonical::{
    PreformattedAtomMeta, format_pre_redacted_atom, format_pre_redacted_blob_handle,
};
use crate::redact::Redactor;
use crate::types::{
    AtomKind, AtomValue, BlobKind, BlobMeta, Cardinality, EpistemicTier, GuardPolarity,
    LifecycleState, ScopeKey,
};

use super::compiler_core_test::build_atom;
use super::*;

#[test]
fn egress_redaction_and_lazy_blob_handles() {
    let secret_key = format!("sk-ant-api03-{}", "A1B2C3D4E5F6G7H8I9J0K1L2M3N4O5P6");
    let mut atom = build_atom(
        "sec00001",
        ScopeKey::global(),
        EpistemicTier::E2Verified,
        LifecycleState::Active,
        1,
        AtomKind::State {
            subject: "svc:leaky".to_string(),
            slot: "cfg".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(format!("bearer {secret_key}")),
        },
    );
    atom.deref_blobs = vec!["b3:9e1c4a08ff12000011112222".to_string()];

    let blob = BlobMeta {
        blob_id: "b3:9e1c4a08ff12000011112222".to_string(),
        kind: BlobKind::UnifiedDiff,
        byte_len: 4_096,
        est_tokens: 1_024,
        ref_count: 1,
        created_seq: 1,
        hint: "schema_patch".to_string(),
        created_at_ms: 1_000,
    };

    let input = CompileInput {
        space_id: "infra-lab".to_string(),
        session_id: "s1".to_string(),
        target_scope: ScopeKey::global(),
        head_seq: 5,
        budget_tokens: 512,
        prefix_ratio_milli: 450,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: Vec::new(),
        candidates: vec![CandidateAtom {
            atom,
            struct_score_milli: 800,
            trig_score_milli: 0,
            lex_score_milli: 0,
            sem_score_milli: 0,
        }],
        referenced_blobs: vec![blob],
    };

    let out = compile_context(&input).expect("compile succeeds");
    assert!(!out.full_text.contains(&secret_key));
    assert!(!Redactor::global().contains_secret(&out.full_text));
    assert!(
        out.handles_block
            .contains("@blob:b3:9e1c4a08ff12 kind=diff")
    );
    assert_eq!(
        out.emitted_blobs,
        vec!["b3:9e1c4a08ff12000011112222".to_string()]
    );
}

#[test]
fn eff03_global_lexical_hit_decisively_beats_irrelevant_same_scope_noise() {
    let narrow_scope = ScopeKey {
        workspace: Some("infra-lab".to_string()),
        repo: Some("norma".to_string()),
        task: Some("t-1".to_string()),
        session: None,
    };

    // Global E2 exact lexical hit (spec=0, struct=200, lex=1000)
    let global_hit = build_atom(
        "hit00001",
        ScopeKey::global(),
        EpistemicTier::E2Verified,
        LifecycleState::Active,
        1,
        AtomKind::State {
            subject: "svc:norma".to_string(),
            slot: "bind_addr".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("127.0.0.1:19420".to_string()),
        },
    );

    // Same-scope (spec=3) irrelevant ambient noise with lex=0, struct=900
    let mut cands = vec![CandidateAtom {
        atom: global_hit,
        struct_score_milli: 200,
        trig_score_milli: 0,
        lex_score_milli: 1_000,
        sem_score_milli: 0,
    }];
    for i in 0..8 {
        let noise = build_atom(
            &format!("noi0000{i}"),
            narrow_scope.clone(),
            EpistemicTier::E2Verified,
            LifecycleState::Active,
            10 + i,
            AtomKind::State {
                subject: format!("svc:unrelated_{i}"),
                slot: "status".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal("idle_background_worker".to_string()),
            },
        );
        cands.push(CandidateAtom {
            atom: noise,
            struct_score_milli: 900,
            trig_score_milli: 0,
            lex_score_milli: 0,
            sem_score_milli: 0,
        });
    }

    // Under tight budget where only ~1-2 atoms fit, the global lexical hit MUST win!
    let tight = CompileInput {
        space_id: "infra-lab".to_string(),
        session_id: "s1".to_string(),
        target_scope: narrow_scope.clone(),
        head_seq: 50,
        budget_tokens: 96,
        prefix_ratio_milli: 450,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: Vec::new(),
        candidates: cands.clone(),
        referenced_blobs: Vec::new(),
    };
    let out_tight = compile_context(&tight).expect("tight query compile");
    assert!(
        out_tight.delta_block.contains("hit00001"),
        "global exact lexical hit must win under tight budget, got:\n{}",
        out_tight.delta_block
    );

    // Under generous budget, the global lexical hit MUST sit at the tail decoding frontier
    // (highest rho, last clause before `[/SCOPED_DELTA]`), beating every same-scope noise atom.
    let wide = CompileInput {
        budget_tokens: 1024,
        ..tight
    };
    let out_wide = compile_context(&wide).expect("wide query compile");
    let lines: Vec<&str> = out_wide.delta_block.lines().collect();
    let last_clause = lines
        .get(lines.len().saturating_sub(2))
        .copied()
        .unwrap_or("");
    assert!(
        last_clause.contains("hit00001"),
        "global exact lexical hit must sit at highest-rho tail frontier, got: {last_clause}"
    );

    // When BOTH global and same-scope match the query equally (`lex=1000`), scope specificity
    // cleanly breaks the tie in favor of same-scope!
    let same_scope_hit = build_atom(
        "hit00002",
        narrow_scope.clone(),
        EpistemicTier::E2Verified,
        LifecycleState::Active,
        2,
        AtomKind::State {
            subject: "svc:norma_local".to_string(),
            slot: "bind_addr".to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("127.0.0.1:19421".to_string()),
        },
    );
    let mut tie_input = wide;
    tie_input.candidates.push(CandidateAtom {
        atom: same_scope_hit,
        struct_score_milli: 900,
        trig_score_milli: 0,
        lex_score_milli: 1_000,
        sem_score_milli: 0,
    });
    let out_tie = compile_context(&tie_input).expect("tie-break compile");
    let tie_lines: Vec<&str> = out_tie.delta_block.lines().collect();
    let tie_last = tie_lines
        .get(tie_lines.len().saturating_sub(2))
        .copied()
        .unwrap_or("");
    assert!(
        tie_last.contains("hit00002"),
        "same-scope equal lexical hit should beat global tie at tail frontier, got: {tie_last}"
    );
}

#[test]
fn preformatted_fast_path_matches_compile_context_byte_for_byte() {
    let redactor = Redactor::global();
    let mut prefix_atoms = Vec::new();
    for i in 0..4 {
        let mut g = build_atom(
            &format!("g{i:07x}"),
            ScopeKey::global(),
            EpistemicTier::E3Axiom,
            LifecycleState::Active,
            1 + i,
            AtomKind::Guard {
                target: format!("svc:guard_{i}"),
                polarity: GuardPolarity::Forbid,
                rule: "unsafe_mutation".to_string(),
                redirect: Some(format!("use_safe_api_{i}")),
                hard_pin: i < 2,
            },
        );
        if i == 0 {
            g.deref_blobs = vec!["b3:11223344556677889900aabb".to_string()];
        }
        prefix_atoms.push(g);
    }

    let mut cand_atoms = Vec::new();
    for i in 0..20 {
        let mut a = build_atom(
            &format!("c{i:07x}"),
            ScopeKey::global(),
            EpistemicTier::E2Verified,
            LifecycleState::Active,
            20 + i,
            AtomKind::State {
                subject: format!("svc:node_{i}"),
                slot: "bind_addr".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("127.0.0.1:{}", 19_400 + i)),
            },
        );
        if i == 3 {
            a.deref_blobs = vec!["b3:aabbccddeeff001122334455".to_string()];
        }
        cand_atoms.push(CandidateAtom {
            atom: a,
            struct_score_milli: (i * 47) % 1_000,
            trig_score_milli: 0,
            lex_score_milli: (i * 113) % 1_000,
            sem_score_milli: (i * 29) % 500,
        });
    }

    let blobs = vec![
        BlobMeta {
            blob_id: "b3:11223344556677889900aabb".to_string(),
            kind: BlobKind::CodeSlice,
            byte_len: 1_024,
            est_tokens: 256,
            ref_count: 1,
            created_seq: 1,
            hint: "prefix_ref".to_string(),
            created_at_ms: 1_000,
        },
        BlobMeta {
            blob_id: "b3:aabbccddeeff001122334455".to_string(),
            kind: BlobKind::DiagnosticLog,
            byte_len: 2_048,
            est_tokens: 512,
            ref_count: 1,
            created_seq: 23,
            hint: "delta_ref".to_string(),
            created_at_ms: 1_000,
        },
    ];

    // Precompute immutable snapshot metadata once.
    let prefix_metas: Vec<PreformattedAtomMeta> = prefix_atoms
        .iter()
        .map(|a| format_pre_redacted_atom(a, redactor))
        .collect();
    let cand_metas: Vec<PreformattedAtomMeta> = cand_atoms
        .iter()
        .map(|c| format_pre_redacted_atom(&c.atom, redactor))
        .collect();
    let blob_formatted: Vec<(String, TokenCounter)> = blobs
        .iter()
        .map(|b| format_pre_redacted_blob_handle(b, redactor))
        .collect();

    let prefix_views: Vec<PreformattedAtomRef<'_>> = prefix_atoms
        .iter()
        .zip(&prefix_metas)
        .map(|(a, m)| PreformattedAtomRef::from_meta(a, m))
        .collect();
    let cand_views: Vec<PreformattedCandidate<'_>> = cand_atoms
        .iter()
        .zip(&cand_metas)
        .map(|(c, m)| PreformattedCandidate {
            view: PreformattedAtomRef::from_meta(&c.atom, m),
            struct_score_milli: c.struct_score_milli,
            trig_score_milli: c.trig_score_milli,
            lex_score_milli: c.lex_score_milli,
            sem_score_milli: c.sem_score_milli,
        })
        .collect();
    let blob_views: Vec<PreformattedBlobRef<'_>> = blobs
        .iter()
        .zip(&blob_formatted)
        .map(|(b, (line, counter))| PreformattedBlobRef {
            blob_id: b.blob_id.as_str(),
            handle_line: line.as_str(),
            handle_counter: *counter,
        })
        .collect();

    let scope = ScopeKey::global();
    for budget in [64_u32, 96, 160, 256, 512, 1024, 4096] {
        let owned_in = CompileInput {
            space_id: "infra-lab".to_string(),
            session_id: "sess-parity".to_string(),
            target_scope: scope.clone(),
            head_seq: 99,
            budget_tokens: budget,
            prefix_ratio_milli: 450,
            prev_frame: None,
            known_prefix_hash: None,
            include_quarantine: false,
            prefix_eligible: prefix_atoms.clone(),
            candidates: cand_atoms.clone(),
            referenced_blobs: blobs.clone(),
        };
        let pre_in = PreformattedCompileInput {
            space_id: "infra-lab",
            session_id: "sess-parity",
            target_scope: &scope,
            head_seq: 99,
            budget_tokens: budget,
            prefix_ratio_milli: 450,
            prev_frame: None,
            known_prefix_hash: None,
            include_quarantine: false,
            prefix_eligible: &prefix_views,
            precompiled_prefix: None,
            candidates: &cand_views,
            referenced_blobs: &blob_views,
        };

        let out_owned = compile_context(&owned_in).expect("owned compile");
        let out_pre = compile_context_preformatted(&pre_in).expect("preformatted compile");
        assert_eq!(
            out_owned, out_pre,
            "preformatted compile diverged from owned compile at budget={budget}"
        );
        assert_eq!(estimate_tokens(&out_pre.full_text), out_pre.tokens_used);
        assert!(out_pre.tokens_used <= budget);
    }
}

#[test]
fn compile_context_is_byte_identical_across_shuffled_insertion_orders() {
    let redactor = Redactor::global();
    let scope = ScopeKey {
        workspace: Some("infra-lab".to_string()),
        repo: Some("norma".to_string()),
        task: None,
        session: None,
    };

    let mut prefix_atoms = Vec::new();
    for i in 0..5_u64 {
        let mut g = build_atom(
            &format!("gp{i:06x}"),
            ScopeKey::global(),
            if i < 3 {
                EpistemicTier::E3Axiom
            } else {
                EpistemicTier::E2Verified
            },
            LifecycleState::Active,
            1 + i,
            AtomKind::Guard {
                target: format!("svc:guard_{i}"),
                polarity: GuardPolarity::Forbid,
                rule: format!("unsafe_op_{i}"),
                redirect: Some(format!("safe_op_{i}")),
                hard_pin: i < 2,
            },
        );
        g.credit.citations = 4;
        if i == 0 {
            g.deref_blobs = vec!["b3:11223344556677889900aabb".to_string()];
        }
        prefix_atoms.push(g);
    }

    let mut cand_atoms = Vec::new();
    for i in 0..18_u64 {
        let mut a = build_atom(
            &format!("cd{i:06x}"),
            if i % 3 == 0 {
                scope.clone()
            } else {
                ScopeKey::global()
            },
            EpistemicTier::E2Verified,
            LifecycleState::Active,
            20 + i,
            AtomKind::State {
                subject: format!("svc:worker_{}", i % 12),
                slot: "bind_addr".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("127.0.0.1:{}", 19_400 + i)),
            },
        );
        if i == 2 {
            a.deref_blobs = vec!["b3:aabbccddeeff001122334455".to_string()];
        }
        cand_atoms.push(CandidateAtom {
            atom: a,
            struct_score_milli: (i * 53) % 1_000,
            trig_score_milli: if i % 5 == 0 { 600 } else { 0 },
            lex_score_milli: (i * 97) % 1_000,
            sem_score_milli: (i * 31) % 500,
        });
    }
    for (idx, val) in [(0_u64, 4_i64), (1, 8)] {
        let mut contested = build_atom(
            &format!("cf{idx:06x}"),
            scope.clone(),
            EpistemicTier::E2Verified,
            LifecycleState::Contested,
            100 + idx,
            AtomKind::State {
                subject: "svc:pool".to_string(),
                slot: "concurrency".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Int(val),
            },
        );
        contested.conflict_group = Some("cg_pool_conc".to_string());
        cand_atoms.push(CandidateAtom {
            atom: contested,
            struct_score_milli: 700,
            trig_score_milli: 0,
            lex_score_milli: 400,
            sem_score_milli: 0,
        });
    }

    let blobs = vec![
        BlobMeta {
            blob_id: "b3:11223344556677889900aabb".to_string(),
            kind: BlobKind::CodeSlice,
            byte_len: 1_024,
            est_tokens: 256,
            ref_count: 1,
            created_seq: 1,
            hint: "prefix_ref".to_string(),
            created_at_ms: 1_000,
        },
        BlobMeta {
            blob_id: "b3:aabbccddeeff001122334455".to_string(),
            kind: BlobKind::DiagnosticLog,
            byte_len: 2_048,
            est_tokens: 512,
            ref_count: 1,
            created_seq: 22,
            hint: "delta_ref".to_string(),
            created_at_ms: 1_000,
        },
    ];

    fn det_shuffle<T>(slice: &mut [T], mut seed: u64) {
        for i in (1..slice.len()).rev() {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let j = (usize::try_from(seed >> 33).unwrap_or(0)) % (i + 1);
            slice.swap(i, j);
        }
    }

    for budget in [128_u32, 256, 1024] {
        let base_in = CompileInput {
            space_id: "infra-lab".to_string(),
            session_id: "sess-det".to_string(),
            target_scope: scope.clone(),
            head_seq: 200,
            budget_tokens: budget,
            prefix_ratio_milli: 450,
            prev_frame: None,
            known_prefix_hash: None,
            include_quarantine: false,
            prefix_eligible: prefix_atoms.clone(),
            candidates: cand_atoms.clone(),
            referenced_blobs: blobs.clone(),
        };
        let baseline = compile_context(&base_in).expect("baseline compile");

        for perm in 1..=12_u64 {
            let mut p_atoms = prefix_atoms.clone();
            let mut c_atoms = cand_atoms.clone();
            let mut b_list = blobs.clone();
            det_shuffle(&mut p_atoms, perm.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            det_shuffle(&mut c_atoms, perm.wrapping_mul(0xbf58_476d_1ce4_e5b9));
            det_shuffle(&mut b_list, perm.wrapping_mul(0x94d0_49bb_1331_11eb));

            let perm_in = CompileInput {
                prefix_eligible: p_atoms.clone(),
                candidates: c_atoms.clone(),
                referenced_blobs: b_list.clone(),
                ..base_in.clone()
            };
            let out_owned = compile_context(&perm_in).expect("permuted owned compile");
            assert_eq!(
                out_owned, baseline,
                "compile_context diverged on perm={perm} budget={budget}"
            );

            let p_metas: Vec<PreformattedAtomMeta> = p_atoms
                .iter()
                .map(|a| format_pre_redacted_atom(a, redactor))
                .collect();
            let c_metas: Vec<PreformattedAtomMeta> = c_atoms
                .iter()
                .map(|c| format_pre_redacted_atom(&c.atom, redactor))
                .collect();
            let b_fmts: Vec<(String, TokenCounter)> = b_list
                .iter()
                .map(|b| format_pre_redacted_blob_handle(b, redactor))
                .collect();
            let p_views: Vec<PreformattedAtomRef<'_>> = p_atoms
                .iter()
                .zip(&p_metas)
                .map(|(a, m)| PreformattedAtomRef::from_meta(a, m))
                .collect();
            let c_views: Vec<PreformattedCandidate<'_>> = c_atoms
                .iter()
                .zip(&c_metas)
                .map(|(c, m)| PreformattedCandidate {
                    view: PreformattedAtomRef::from_meta(&c.atom, m),
                    struct_score_milli: c.struct_score_milli,
                    trig_score_milli: c.trig_score_milli,
                    lex_score_milli: c.lex_score_milli,
                    sem_score_milli: c.sem_score_milli,
                })
                .collect();
            let b_views: Vec<PreformattedBlobRef<'_>> = b_list
                .iter()
                .zip(&b_fmts)
                .map(|(b, (line, counter))| PreformattedBlobRef {
                    blob_id: b.blob_id.as_str(),
                    handle_line: line.as_str(),
                    handle_counter: *counter,
                })
                .collect();
            let pre_in = PreformattedCompileInput {
                space_id: "infra-lab",
                session_id: "sess-det",
                target_scope: &scope,
                head_seq: 200,
                budget_tokens: budget,
                prefix_ratio_milli: 450,
                prev_frame: None,
                known_prefix_hash: None,
                include_quarantine: false,
                prefix_eligible: &p_views,
                precompiled_prefix: None,
                candidates: &c_views,
                referenced_blobs: &b_views,
            };
            let out_pre = compile_context_preformatted(&pre_in).expect("permuted preformatted");
            assert_eq!(
                out_pre, baseline,
                "compile_context_preformatted diverged on perm={perm} budget={budget}"
            );
        }
    }
}

#[test]
fn compile_hot_path_deterministic_throughput_guard() {
    let redactor = Redactor::global();
    let scope = ScopeKey::global();
    let prefix_atoms: Vec<_> = (0..4_u64)
        .map(|i| {
            build_atom(
                &format!("bg{i:06x}"),
                scope.clone(),
                EpistemicTier::E3Axiom,
                LifecycleState::Active,
                1 + i,
                AtomKind::Guard {
                    target: format!("svc:guard_{i}"),
                    polarity: GuardPolarity::Forbid,
                    rule: "unsafe_mutation".to_string(),
                    redirect: Some(format!("safe_api_{i}")),
                    hard_pin: i < 2,
                },
            )
        })
        .collect();
    let cand_atoms: Vec<_> = (0..40_u64)
        .map(|i| CandidateAtom {
            atom: build_atom(
                &format!("bc{i:06x}"),
                scope.clone(),
                EpistemicTier::E2Verified,
                LifecycleState::Active,
                20 + i,
                AtomKind::State {
                    subject: format!("svc:node_{i}"),
                    slot: "bind_addr".to_string(),
                    cardinality: Cardinality::Single,
                    value: AtomValue::Literal(format!("127.0.0.1:{}", 19_400 + i)),
                },
            ),
            struct_score_milli: (i * 47) % 1_000,
            trig_score_milli: 0,
            lex_score_milli: (i * 113) % 1_000,
            sem_score_milli: (i * 29) % 500,
        })
        .collect();
    let p_metas: Vec<_> = prefix_atoms
        .iter()
        .map(|a| format_pre_redacted_atom(a, redactor))
        .collect();
    let c_metas: Vec<_> = cand_atoms
        .iter()
        .map(|c| format_pre_redacted_atom(&c.atom, redactor))
        .collect();
    let p_views: Vec<_> = prefix_atoms
        .iter()
        .zip(&p_metas)
        .map(|(a, m)| PreformattedAtomRef::from_meta(a, m))
        .collect();
    let c_views: Vec<_> = cand_atoms
        .iter()
        .zip(&c_metas)
        .map(|(c, m)| PreformattedCandidate {
            view: PreformattedAtomRef::from_meta(&c.atom, m),
            struct_score_milli: c.struct_score_milli,
            trig_score_milli: c.trig_score_milli,
            lex_score_milli: c.lex_score_milli,
            sem_score_milli: c.sem_score_milli,
        })
        .collect();
    let pre_in = PreformattedCompileInput {
        space_id: "infra-lab",
        session_id: "bench-guard",
        target_scope: &scope,
        head_seq: 99,
        budget_tokens: 1024,
        prefix_ratio_milli: 450,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: &p_views,
        precompiled_prefix: None,
        candidates: &c_views,
        referenced_blobs: &[],
    };

    let first = compile_context_preformatted(&pre_in).expect("initial compile");
    let t0 = std::time::Instant::now();
    for _ in 0..250 {
        let out = compile_context_preformatted(&pre_in).expect("iter compile");
        assert_eq!(out.full_text, first.full_text);
        assert_eq!(out.prefix_hash, first.prefix_hash);
        assert!(out.tokens_used <= 1024);
    }
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(5),
        "250 preformatted compiles exceeded 5s guard: {:?}",
        t0.elapsed()
    );
}

#[test]
#[ignore = "manual micro-benchmark invoked via --ignored --nocapture"]
fn microbench_wave1_primitives() {
    use std::hint::black_box;
    use std::time::Instant;

    use crate::embedder::{HashCharEmbedder, cosine_i8_milli, dot_i8};
    use crate::tokenize::{tokenize_document, tokenize_query};

    let va = HashCharEmbedder::embed_i8("海镜台节点内存内核确定性编译 127.0.0.1:19420");
    let vb = HashCharEmbedder::embed_i8("海镜台内存内核 19420");

    let n_dot = 1_000_000_u32;
    let t0 = Instant::now();
    let mut acc = 0_i64;
    for _ in 0..n_dot {
        acc += i64::from(dot_i8(black_box(&va), black_box(&vb)));
    }
    let dot_ns = t0.elapsed().as_nanos() as f64 / f64::from(n_dot);
    black_box(acc);

    let n_cos = 500_000_u32;
    let t1 = Instant::now();
    let mut cacc = 0_i64;
    for _ in 0..n_cos {
        cacc += i64::from(cosine_i8_milli(black_box(&va), black_box(&vb)));
    }
    let cos_ns = t1.elapsed().as_nanos() as f64 / f64::from(n_cos);
    black_box(cacc);

    let n_tok = 50_000_u32;
    let q_sample = "海镜台 Norma内核 127.0.0.1:19420 redact.rs norma_eval";
    let t2 = Instant::now();
    for _ in 0..n_tok {
        let terms = tokenize_query(black_box(q_sample));
        black_box(terms.len());
    }
    let tok_q_us = t2.elapsed().as_secs_f64() * 1e6 / f64::from(n_tok);

    let d_sample = "[a31b77e0 E2] svc:norma.bind_addr = \"127.0.0.1:19420\" 海镜台节点内存内核确定性编译 /srv/fixture/Workspaces/norma/crates/norma-core/src/redact.rs";
    let t3 = Instant::now();
    for _ in 0..n_tok {
        let terms = tokenize_document(black_box(d_sample));
        black_box(terms.len());
    }
    let tok_d_us = t3.elapsed().as_secs_f64() * 1e6 / f64::from(n_tok);

    let n_emb = 20_000_u32;
    let t4 = Instant::now();
    for _ in 0..n_emb {
        let v = HashCharEmbedder::embed_i8(black_box(q_sample));
        black_box(v[0]);
    }
    let emb_us = t4.elapsed().as_secs_f64() * 1e6 / f64::from(n_emb);

    // Compile benchmark: 4 prefix atoms + 40 candidates at B=1024.
    let redactor = Redactor::global();
    let mut prefix_atoms = Vec::new();
    for i in 0..4 {
        prefix_atoms.push(build_atom(
            &format!("g{i:07x}"),
            ScopeKey::global(),
            EpistemicTier::E3Axiom,
            LifecycleState::Active,
            1 + i,
            AtomKind::Guard {
                target: format!("svc:guard_{i}"),
                polarity: GuardPolarity::Forbid,
                rule: "unsafe_mutation".to_string(),
                redirect: Some(format!("use_safe_api_{i}")),
                hard_pin: i < 2,
            },
        ));
    }
    let mut cand_atoms = Vec::new();
    for i in 0..40 {
        let a = build_atom(
            &format!("c{i:07x}"),
            ScopeKey::global(),
            EpistemicTier::E2Verified,
            LifecycleState::Active,
            20 + i,
            AtomKind::State {
                subject: format!("svc:node_{i}"),
                slot: "bind_addr".to_string(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("127.0.0.1:{}", 19_400 + i)),
            },
        );
        cand_atoms.push(CandidateAtom {
            atom: a,
            struct_score_milli: (i * 47) % 1_000,
            trig_score_milli: 0,
            lex_score_milli: (i * 113) % 1_000,
            sem_score_milli: (i * 29) % 500,
        });
    }
    let scope = ScopeKey::global();
    let owned_in = CompileInput {
        space_id: "infra-lab".to_string(),
        session_id: "bench".to_string(),
        target_scope: scope.clone(),
        head_seq: 99,
        budget_tokens: 1024,
        prefix_ratio_milli: 450,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: prefix_atoms.clone(),
        candidates: cand_atoms.clone(),
        referenced_blobs: Vec::new(),
    };
    let prefix_metas: Vec<PreformattedAtomMeta> = prefix_atoms
        .iter()
        .map(|a| format_pre_redacted_atom(a, redactor))
        .collect();
    let cand_metas: Vec<PreformattedAtomMeta> = cand_atoms
        .iter()
        .map(|c| format_pre_redacted_atom(&c.atom, redactor))
        .collect();
    let prefix_views: Vec<PreformattedAtomRef<'_>> = prefix_atoms
        .iter()
        .zip(&prefix_metas)
        .map(|(a, m)| PreformattedAtomRef::from_meta(a, m))
        .collect();
    let cand_views: Vec<PreformattedCandidate<'_>> = cand_atoms
        .iter()
        .zip(&cand_metas)
        .map(|(c, m)| PreformattedCandidate {
            view: PreformattedAtomRef::from_meta(&c.atom, m),
            struct_score_milli: c.struct_score_milli,
            trig_score_milli: c.trig_score_milli,
            lex_score_milli: c.lex_score_milli,
            sem_score_milli: c.sem_score_milli,
        })
        .collect();
    let pre_in = PreformattedCompileInput {
        space_id: "infra-lab",
        session_id: "bench",
        target_scope: &scope,
        head_seq: 99,
        budget_tokens: 1024,
        prefix_ratio_milli: 450,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: &prefix_views,
        precompiled_prefix: None,
        candidates: &cand_views,
        referenced_blobs: &[],
    };

    let n_comp = 1_000_u32;
    let t5 = Instant::now();
    for _ in 0..n_comp {
        let out = compile_context(black_box(&owned_in)).expect("compile");
        black_box(out.tokens_used);
    }
    let comp_std_us = t5.elapsed().as_secs_f64() * 1e6 / f64::from(n_comp);

    let n_fast = 5_000_u32;
    let t6 = Instant::now();
    for _ in 0..n_fast {
        let out = compile_context_pre_redacted(black_box(&owned_in)).expect("compile");
        black_box(out.tokens_used);
    }
    let comp_prered_us = t6.elapsed().as_secs_f64() * 1e6 / f64::from(n_fast);

    let t7 = Instant::now();
    for _ in 0..n_fast {
        let out = compile_context_preformatted(black_box(&pre_in)).expect("compile");
        black_box(out.tokens_used);
    }
    let comp_prefmt_us = t7.elapsed().as_secs_f64() * 1e6 / f64::from(n_fast);

    println!(
        "WAVE1_BENCH dot_i8={dot_ns:.2}ns cosine_i8={cos_ns:.2}ns tokenize_query={tok_q_us:.2}us tokenize_doc={tok_d_us:.2}us embed_i8={emb_us:.2}us compile_std={comp_std_us:.2}us compile_pre_redacted={comp_prered_us:.2}us compile_preformatted={comp_prefmt_us:.2}us"
    );
}
