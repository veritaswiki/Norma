#![forbid(unsafe_code)]

use norma_core::{
    Atom, AtomKind, AtomValue, CandidateAtom, Cardinality, CompileInput, CreditStats,
    EpistemicTier, GuardPolarity, LifecycleState, MAX_COMPILE_BYTES, MIN_BUDGET_TOKENS,
    OutcomeVerdict, Redactor, ScopeKey, apply_attention_rent, apply_cited_feedback,
    compile_context, compute_body_hash, compute_slot_key, credit_feedback_delta_rank,
    credit_quality_mult_milli, damerau_levenshtein_within, fts_query_terms, prior_credit_for_tier,
    tokenize_document, tokenize_query,
};

struct SplitMix64(u64);

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        let idx = (self.next_u64() as usize) % items.len();
        &items[idx]
    }
}

fn prior_stats(tier: EpistemicTier) -> CreditStats {
    let (alpha_milli, beta_milli) = prior_credit_for_tier(tier);
    CreditStats {
        alpha_milli,
        beta_milli,
        ..CreditStats::default()
    }
}

/// Family 1 (core): `mem_feedback` credit ranking & attention-rent monotonicity across seeds.
#[test]
fn bug_family1_feedback_credit_ranking_monotonicity_multi_seed() {
    let tiers = [
        EpistemicTier::E0Hypothesis,
        EpistemicTier::E1Corroborated,
        EpistemicTier::E2Verified,
        EpistemicTier::E3Axiom,
    ];
    let mut rng = SplitMix64::new(0xB001_0001_2026_1111);
    for seed_idx in 0..64u64 {
        let tier = *rng.pick(&tiers);
        let mut c_ok = prior_stats(tier);
        let mut c_fail = prior_stats(tier);
        let mut c_rent = prior_stats(tier);

        assert_eq!(credit_feedback_delta_rank(&c_ok, tier), 0);

        let steps = 1 + (rng.next_u64() % 6);
        for step in 1..=steps {
            let seq = seed_idx * 10 + step;
            let q_ok = apply_cited_feedback(&mut c_ok, tier, OutcomeVerdict::VerifiedSuccess, seq);
            assert!(!q_ok, "VerifiedSuccess must never quarantine");
            let q_fail =
                apply_cited_feedback(&mut c_fail, tier, OutcomeVerdict::VerifiedFailure, seq);
            assert!(!q_fail, "VerifiedFailure must not poison-quarantine");
            apply_attention_rent(&mut c_rent, false);
        }

        let delta_ok = credit_feedback_delta_rank(&c_ok, tier);
        let delta_fail = credit_feedback_delta_rank(&c_fail, tier);
        assert!(
            delta_ok > 0 && delta_fail < 0 && delta_ok > delta_fail,
            "seed={seed_idx} tier={tier:?}: ok={delta_ok} fail={delta_fail}"
        );
        let q_ok = credit_quality_mult_milli(&c_ok, tier);
        let q_fail = credit_quality_mult_milli(&c_fail, tier);
        assert!(
            q_ok > q_fail,
            "quality multiplier must rank VerifiedSuccess ({q_ok}) > VerifiedFailure ({q_fail})"
        );
        assert_eq!(u64::from(c_rent.ghost_exposures), steps);

        // Hard-pin E3Axiom must be completely exempt from attention rent.
        let mut pinned = prior_stats(EpistemicTier::E3Axiom);
        let before = pinned;
        apply_attention_rent(&mut pinned, true);
        assert_eq!(pinned, before);
    }
}

/// Family 5a: Redaction hardening (AUTH_HEADER, JSON-escaped, hex-snake, adjacent GenericKv).
#[test]
fn bug_family5_redaction_auth_json_hex_snake_and_adjacent_kv_multi_seed() {
    let redactor = Redactor::global();
    let tok_stripe = ["sk_", "live_", "51Nx92AbCdEfGhIjKlMnOpQrStUvWxYz"].concat();
    let tok_ghp = ["ghp_", "9xK2mN4pQ7vR8wL1zC6bT3yF5H8jD0sA1234"].concat();
    let tok_jwt = [
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
        ".eyJzdWIiOiIxMjM0NTY3ODkwIn0",
        ".SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
    ]
    .concat();
    let tokens = [tok_stripe.as_str(), tok_ghp.as_str(), tok_jwt.as_str()];
    let hex_keys = [
        "hmac_secret_hex",
        "webhook_signing_key",
        "session_token_hex",
        "api_secret_key",
    ];
    let hex_vals = [
        "a1b2c3d4e5f60718293a4b5c6d7e8f90",
        "deadbeefcafebabe0123456789abcdef",
    ];
    let mut rng = SplitMix64::new(0xB005_A001_2026_5555);
    for _ in 0..80 {
        let tok = *rng.pick(&tokens);
        let hk = *rng.pick(&hex_keys);
        let hv = *rng.pick(&hex_vals);

        let samples = [
            format!("Authorization: Bearer {tok}"),
            format!("{{\"authorization\":\"Bearer {tok}\",\"{hk}\":\"{hv}\"}}"),
            format!("{hk}={hv} password=MyS3cr3tVal99! token={tok}"),
        ];
        for raw in &samples {
            let once = redactor.redact_text(raw);
            let twice = redactor.redact_text(&once);
            assert_eq!(once, twice, "redaction must be idempotent: {raw}");
            assert!(!once.contains(tok), "bearer/api token leaked: {once}");
            assert!(!once.contains(hv), "hex secret leaked: {once}");
            assert!(
                !once.contains("MyS3cr3tVal99!"),
                "adjacent kv leaked: {once}"
            );
        }
    }
}

/// Family 5b: Tokenization, FTS query sanitization, edit-distance, compiler budget & ScopeKey bounds.
#[test]
fn bug_family5_tokenization_compiler_budget_and_scope_key_bounds() {
    let mut rng = SplitMix64::new(0xB005_B002_2026_7777);
    let fragments = [
        "SQLITE_BUSY",
        "wal_checkpoint",
        "内存编译内核",
        "AND OR NOT NEAR/3",
        "\"unbalanced(quote*:",
        "foo-bar_baz.rs:42",
        "   ",
        "café-naïve",
    ];
    for _ in 0..80 {
        let q = format!(
            "{} {} {}",
            rng.pick(&fragments),
            rng.pick(&fragments),
            rng.pick(&fragments)
        );
        let doc_toks = tokenize_document(&q);
        let q_toks = tokenize_query(&q);
        let fts_terms = fts_query_terms(&q);
        assert!(doc_toks.len() <= 4096);
        assert!(q_toks.len() <= 512);
        for term in &fts_terms {
            assert!(!term.is_empty());
            assert!(
                !term.contains('"'),
                "fts term must not contain raw quotes: {term}"
            );
        }
        assert!(damerau_levenshtein_within("sqlite", "sqltie", 1).is_some());
        assert!(damerau_levenshtein_within("sqlite", "postgres", 1).is_none());
    }

    // Compiler budget & MAX_COMPILE_BYTES & hard-pin preservation across seeds.
    let scope = ScopeKey::global();
    let mut prefix_atoms = Vec::new();
    let mut candidates = Vec::new();
    for i in 0..32u64 {
        let kind = if i == 0 {
            AtomKind::Guard {
                polarity: GuardPolarity::Forbid,
                rule: "prod deploy".to_string(),
                target: "rm -rf /".to_string(),
                redirect: Some("use safe staging".to_string()),
                hard_pin: true,
            }
        } else {
            AtomKind::State {
                subject: format!("svc_{}", i % 12),
                slot: format!("slot_{i}"),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("payload_value_{i}_data_{}", "x".repeat(40))),
            }
        };
        let slot_key = compute_slot_key("sp", &scope, &kind);
        let body_hash = compute_body_hash(&kind);
        let tier = if i == 0 {
            EpistemicTier::E3Axiom
        } else {
            EpistemicTier::E2Verified
        };
        let atom = Atom {
            atom_id: format!("atom-{i:04}"),
            space_id: "sp".to_string(),
            revision: 1,
            scope: scope.clone(),
            kind,
            slot_key,
            subjects: vec![format!("svc_{}", i % 12)],
            body_hash,
            tier,
            status: LifecycleState::Active,
            credit: prior_stats(tier),
            origin_seq: i + 1,
            verified_seq: Some(i + 1),
            superseded_by: None,
            conflict_group: None,
            anchors: Vec::new(),
            deref_blobs: Vec::new(),
            token_len: 16,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };
        if i == 0 {
            prefix_atoms.push(atom.clone());
        }
        candidates.push(CandidateAtom {
            atom,
            struct_score_milli: 1_000_u64.saturating_sub(i * 10),
            trig_score_milli: 500,
            lex_score_milli: 600,
            sem_score_milli: 0,
        });
    }

    for budget in [MIN_BUDGET_TOKENS, 512, 2048] {
        let Ok(compiled) = compile_context(&CompileInput {
            space_id: "sp".to_string(),
            session_id: "s1".to_string(),
            target_scope: scope.clone(),
            head_seq: 32,
            budget_tokens: budget,
            prefix_ratio_milli: 400,
            prev_frame: None,
            known_prefix_hash: None,
            include_quarantine: false,
            prefix_eligible: prefix_atoms.clone(),
            candidates: candidates.clone(),
            referenced_blobs: Vec::new(),
        }) else {
            panic!("compile_context failed for budget={budget}");
        };
        assert!(
            compiled.full_text.len() <= MAX_COMPILE_BYTES,
            "full_text exceeded MAX_COMPILE_BYTES for budget={budget}"
        );
        assert!(
            compiled.tokens_used <= budget,
            "tokens_used {} exceeded budget={budget}",
            compiled.tokens_used
        );
        if budget >= 256 {
            assert!(
                compiled.full_text.contains("rm -rf /"),
                "hard_pin E3Axiom guard must survive budget={budget}: {}",
                compiled.full_text
            );
        }
    }

    // ScopeKey specificity & canonical determinism across seeds.
    let s_global = ScopeKey::global();
    let s_ws = ScopeKey {
        workspace: Some("ws1".to_string()),
        ..ScopeKey::global()
    };
    let s_repo = ScopeKey {
        workspace: Some("ws1".to_string()),
        repo: Some("norma".to_string()),
        ..ScopeKey::global()
    };
    assert!(s_global.specificity() < s_ws.specificity());
    assert!(s_ws.specificity() < s_repo.specificity());
    assert_eq!(ScopeKey::from_canonical(&s_repo.canonical_str()), s_repo);
}
