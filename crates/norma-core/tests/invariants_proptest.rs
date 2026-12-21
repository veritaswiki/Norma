#![forbid(unsafe_code)]

use norma_core::{
    Atom, AtomKind, CandidateAtom, CompileInput, CreditStats, EpistemicTier, Frame, GuardPolarity,
    LifecycleState, MAX_COMPILE_BYTES, MIN_BUDGET_TOKENS, Redactor, ScopeKey, compile_context,
    compute_body_hash, compute_slot_key, find_high_entropy_spans, for_each_char_trigram,
    has_visible_text,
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

#[test]
fn inv01_redact_idempotent_with_overlapping_kv_and_inner_credentials() {
    let redactor = Redactor::global();
    let prefixes = ["pre12345-", "alpha_", "tok99:", "x-"];
    let keys = ["password=", "api_key=", "secret=", "token=", "密码:"];
    let aws_canary = ["AKIA", "IOSFODNN7EXAMPLE"].concat();
    let pg_canary = ["postgres://admin:", "S3cr3tP4ss!@db.internal:5432/prod"].concat();
    let inner = [aws_canary.as_str(), pg_canary.as_str()];

    let mut rng = SplitMix64::new(0x0101_2026_CAFE_BABE);
    for _ in 0..64 {
        let k = rng.pick(&keys);
        let p = rng.pick(&prefixes);
        let secret = rng.pick(&inner);
        let raw = format!("cfg {k}{p}{secret} tail");
        let once = redactor.redact_text(&raw);
        let twice = redactor.redact_text(&once);
        assert_eq!(once, twice, "redaction not idempotent for input: {raw}");
        assert!(
            !once.contains(&aws_canary) && !once.contains("S3cr3tP4ss!"),
            "inner secret leaked: {once}"
        );
        assert!(
            !once.contains(p),
            "outer KV prefix leaked before inner secret: {once}"
        );
    }
}

#[test]
fn inv02_placeholder_and_url_left_side_entropy_hardened() {
    let redactor = Redactor::global();
    let raw = "password=unredacted_99";
    let redacted = redactor.redact_text(raw);
    assert_ne!(
        redacted, raw,
        "unredacted_99 must not be treated as placeholder"
    );
    assert_eq!(redacted, redactor.redact_text(&redacted));

    let url_left = "k9X2pQ7mN4vR8wL1zC6bT3yF5H8jD0sA://example.local/ok";
    let spans = find_high_entropy_spans(url_left);
    assert!(
        !spans.is_empty(),
        "high-entropy token on left side of :// must be detected"
    );
    let url_redacted = redactor.redact_text(url_left);
    assert!(
        !url_redacted.contains("k9X2pQ7mN4vR8wL1zC6bT3yF5H8jD0sA"),
        "left-side high-entropy secret leaked: {url_redacted}"
    );
}

#[test]
fn inv03_scope_key_canonical_roundtrip_is_lossless_across_seeds() {
    let alphabet = [
        " ", "\t", "\n", "\r", "%", ";", "=", "ws", "repo", "a b", "  lead", "trail  ", "x;y=z%25",
        "\x01ctrl", "café",
    ];
    let mut rng = SplitMix64::new(0x0303_2026_DEAD_BEEF);
    for _ in 0..200 {
        let mk = |r: &mut SplitMix64| -> Option<String> {
            if r.next_u64().is_multiple_of(4) {
                return None;
            }
            let len = 1 + (r.next_u64() as usize % 3);
            let mut s = String::new();
            for _ in 0..len {
                s.push_str(r.pick(&alphabet));
            }
            Some(s)
        };
        let key = ScopeKey {
            workspace: mk(&mut rng),
            repo: mk(&mut rng),
            task: mk(&mut rng),
            session: mk(&mut rng),
        };
        let canon = key.canonical_str();
        let parsed = ScopeKey::from_canonical(&canon);
        assert_eq!(
            parsed, key,
            "lossy ScopeKey roundtrip for canonical='{canon}'"
        );
    }
}

#[test]
fn inv04_forbid_guard_rejects_zero_width_and_invisible_redirects() {
    let invisible_samples = [
        "",
        "   \t\n",
        "\u{200B}",
        "\u{FEFF}",
        "\u{200B}\u{200C}\u{200D}\u{2060}\u{FEFF}",
        "\u{00AD}\u{034F}\u{3164}",
    ];
    for sample in invisible_samples {
        assert!(!has_visible_text(sample), "expected invisible: {sample:?}");
        let kind = AtomKind::Guard {
            target: "host.ports".to_string(),
            polarity: GuardPolarity::Forbid,
            rule: "do not touch 14242".to_string(),
            redirect: Some(sample.to_string()),
            hard_pin: true,
        };
        assert!(
            kind.validate().is_err(),
            "invisible redirect {sample:?} must be rejected"
        );
    }

    let ok_kind = AtomKind::Guard {
        target: "host.ports".to_string(),
        polarity: GuardPolarity::Forbid,
        rule: "do not touch 14242".to_string(),
        redirect: Some("\u{200B}use ephemeral port".to_string()),
        hard_pin: true,
    };
    assert!(ok_kind.validate().is_ok());
}

#[test]
fn inv05_compiler_strict_budget_ceiling_with_large_epoch_and_small_budget() {
    let mut rng = SplitMix64::new(0x0505_2026_1234_5678);
    let scope = ScopeKey {
        workspace: Some("ws".to_string()),
        repo: Some("norma".to_string()),
        task: None,
        session: None,
    };

    let mut atoms = Vec::new();
    for i in 0..8 {
        let kind = AtomKind::Guard {
            target: format!("rule.target.{i}"),
            polarity: GuardPolarity::Require,
            rule: format!("enforce strict invariant number {i} with detailed context payload"),
            redirect: None,
            hard_pin: true,
        };
        let body_hash = compute_body_hash(&kind);
        let slot_key = compute_slot_key("sp", &scope, &kind);
        atoms.push(Atom {
            atom_id: format!("atom-{i:02}"),
            space_id: "sp".to_string(),
            revision: 1,
            scope: scope.clone(),
            kind,
            slot_key,
            subjects: vec![format!("rule.target.{i}")],
            body_hash,
            tier: EpistemicTier::E3Axiom,
            status: LifecycleState::Active,
            origin_seq: (i + 1) as u64,
            verified_seq: Some((i + 1) as u64),
            superseded_by: None,
            conflict_group: None,
            anchors: Vec::new(),
            credit: CreditStats::default(),
            token_len: 16,
            deref_blobs: Vec::new(),
            created_at_ms: 1,
            updated_at_ms: 1,
        });
    }

    let prev_frame = Frame {
        frame_id: "frm-big-epoch".to_string(),
        space_id: "sp".to_string(),
        session_id: "s1".to_string(),
        target_scope: scope.clone(),
        epoch_num: 1_999_999_999,
        epoch_base_seq: 1,
        read_seq: 100,
        prefix_hash: "b3:0123456789abcdef0123456789abcdef".to_string(),
        pinned_prefix: atoms.iter().map(|a| (a.atom_id.clone(), 1)).collect(),
        delta_exposed: Vec::new(),
        budget_tokens: MIN_BUDGET_TOKENS,
        used_tokens: 64,
        created_at_ms: 1,
        expires_at_ms: 100_000,
    };

    for _ in 0..24 {
        let budget = MIN_BUDGET_TOKENS + (rng.next_u64() as u32 % 96);
        let candidates: Vec<CandidateAtom> = atoms
            .iter()
            .map(|a| CandidateAtom {
                atom: a.clone(),
                struct_score_milli: 800,
                trig_score_milli: 500,
                lex_score_milli: 600,
                sem_score_milli: 500,
            })
            .collect();
        let res = compile_context(&CompileInput {
            space_id: "sp".to_string(),
            session_id: "s1".to_string(),
            target_scope: scope.clone(),
            head_seq: 9_999_999_999,
            budget_tokens: budget,
            prefix_ratio_milli: 500,
            prev_frame: Some(prev_frame.clone()),
            known_prefix_hash: None,
            include_quarantine: false,
            prefix_eligible: atoms.clone(),
            candidates,
            referenced_blobs: Vec::new(),
        });
        let Ok(compiled) = res else {
            panic!("compile_context failed unexpectedly for budget={budget}");
        };
        assert!(
            compiled.tokens_used <= budget,
            "tokens_used {} exceeded budget {}",
            compiled.tokens_used,
            budget
        );
        assert!(compiled.full_text.len() <= MAX_COMPILE_BYTES);
    }
}

#[test]
fn inv06_char_trigram_unicode_case_consistency() {
    let pairs = [
        ("CAFÉ", "café"),
        ("ÜBER", "über"),
        ("NAÏVE", "naïve"),
        ("RÉSUMÉ", "résumé"),
    ];
    for (upper, lower) in pairs {
        let mut h_up = Vec::new();
        let mut h_lo = Vec::new();
        for_each_char_trigram(upper, |h| h_up.push(h));
        for_each_char_trigram(lower, |h| h_lo.push(h));
        assert_eq!(h_up, h_lo, "trigram mismatch for {upper} vs {lower}");
    }
}
