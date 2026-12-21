//! Deterministic UTF-8 boundary, panic-freedom, and budget/compiler invariant tests
//! for `norma-core`.

use norma_core::{
    Atom, AtomKind, AtomValue, BlobKind, BlobMeta, CandidateAtom, Cardinality, CompileInput,
    CoreError, CreditStats, DEFAULT_PREFIX_RATIO_MILLI, EpistemicTier, LifecycleState,
    MAX_BUDGET_TOKENS, MAX_COMPILE_BYTES, MIN_BUDGET_TOKENS, ScopeKey, TokenCounter,
    compile_context, compile_context_pre_redacted, compute_body_hash, compute_conflict_group,
    compute_slot_key, damerau_levenshtein_within, estimate_tokens, extract_char_trigrams,
    find_high_entropy_spans, format_atom_clause, format_blob_handle, is_benign_token,
    is_within_edit_distance_1, shannon_entropy, tokenize_document, tokenize_query,
};

fn make_state_atom(
    atom_id: &str,
    body_hash: &str,
    subject: &str,
    slot: &str,
    literal: &str,
    origin_seq: u64,
    tier: EpistemicTier,
) -> Atom {
    let kind = AtomKind::State {
        subject: subject.to_string(),
        slot: slot.to_string(),
        cardinality: Cardinality::Single,
        value: AtomValue::Literal(literal.to_string()),
    };
    let scope = ScopeKey::global();
    let slot_key = compute_slot_key("space-utf8", &scope, &kind);
    let computed_hash = if body_hash.is_empty() {
        format!("b3:{}", compute_body_hash(&kind))
    } else {
        body_hash.to_string()
    };
    let mut atom = Atom {
        atom_id: atom_id.to_string(),
        space_id: "space-utf8".to_string(),
        revision: 1,
        scope,
        kind,
        slot_key,
        subjects: vec![subject.to_string()],
        body_hash: computed_hash,
        tier,
        status: LifecycleState::Active,
        origin_seq,
        verified_seq: Some(origin_seq),
        superseded_by: None,
        conflict_group: None,
        anchors: Vec::new(),
        credit: CreditStats::default(),
        token_len: 16,
        deref_blobs: Vec::new(),
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
    };
    let clause = format_atom_clause(&atom);
    atom.token_len = u16::try_from(estimate_tokens(&clause)).unwrap_or(u16::MAX);
    atom
}

fn empty_compile_input(budget_tokens: u32) -> CompileInput {
    CompileInput {
        space_id: "space-utf8".to_string(),
        session_id: "sess-utf8".to_string(),
        target_scope: ScopeKey::global(),
        head_seq: 100,
        budget_tokens,
        prefix_ratio_milli: DEFAULT_PREFIX_RATIO_MILLI,
        prev_frame: None,
        known_prefix_hash: None,
        include_quarantine: false,
        prefix_eligible: Vec::new(),
        candidates: Vec::new(),
        referenced_blobs: Vec::new(),
    }
}

#[test]
fn utf8_truncation_and_canonical_helpers_never_panic() {
    let adversarial_samples = [
        "",
        "a",
        "中",
        "🚀",
        "中文记忆片段边界测试数据库架构编译预算",
        "🚀🔥🧠👨‍👩‍👧‍👦👩🏽‍💻🏳️‍🌈✨🧪",
        "b3:中文字符与表情符号🚀🔥混合边界截断测试",
        "b3:éééééééééééééééé",
        "mix_ASCII_中文_🚀_a\u{0301}_!@#$%^&*()_+\t\n\r\0",
        "e\u{0301}e\u{0301}e\u{0301}e\u{0301}e\u{0301}e\u{0301}e\u{0301}e\u{0301}e\u{0301}",
    ];

    // Sweep every character count 0..=20 for CJK, 4-byte emoji, and prefixed `b3:` forms.
    let mut boundary_ids: Vec<String> = adversarial_samples
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for n in 0..=20 {
        boundary_ids.push("中".repeat(n));
        boundary_ids.push("🚀".repeat(n));
        boundary_ids.push(format!("b3:{}", "中".repeat(n)));
        boundary_ids.push(format!("b3:{}", "🚀".repeat(n)));
        boundary_ids.push(format!("a{}", "🧠".repeat(n)));
    }

    for (idx, sample) in boundary_ids.iter().enumerate() {
        let atom = make_state_atom(
            sample,
            sample,
            "svc:utf8",
            "note",
            sample,
            (idx as u64) + 1,
            EpistemicTier::E2Verified,
        );

        let short = atom.short_id();
        assert!(short.chars().count() <= 8);
        assert!(sample.starts_with(short));

        let etag = atom.cas_etag();
        assert!(etag.starts_with("v1:"));

        let clause = format_atom_clause(&atom);
        assert!(!clause.is_empty());

        let conflict = compute_conflict_group(sample, sample, "中文-id-🚀");
        assert_eq!(conflict.len(), 16);
        assert!(conflict.bytes().all(|b| b.is_ascii_hexdigit()));

        let blob = BlobMeta {
            blob_id: sample.clone(),
            kind: BlobKind::TextUtf8,
            byte_len: sample.len() as u64,
            est_tokens: estimate_tokens(sample),
            ref_count: 1,
            created_seq: 1,
            hint: sample.clone(),
            created_at_ms: 1_700_000_000_000,
        };
        let handle = format_blob_handle(&blob);
        assert!(handle.starts_with("@blob:"));
    }
}

#[test]
fn utf8_tokenize_and_entropy_never_panic_on_adversarial_inputs() {
    let inputs = [
        "",
        "中",
        "🚀",
        "中文记忆片段边界测试：数据库索引与分词器",
        "🚀🔥🧠👨‍👩‍👧‍👦👩🏽‍💻🏳️‍🌈",
        "CamelCaseIdentifier123_中文_🚀_kebab-case-456",
        "A-00000000-0000-0000-0000-000000000000",
        "中-00000000-0000-0000-0000-000000000000",
        "v1.2.3-中文+🚀",
        "v1.2.3-🚀",
        "v1.2.3-",
        "https://example.com/中文/🚀/path?k=v===",
        "key:中文===value:🚀==",
        "密钥 deadbeef0123456789abcdef0123456789abcdef 中文边界",
        "a\u{0301}b\u{0302}c\u{0303}\0\x01\x1f",
    ];

    for input in inputs {
        let _doc_terms = tokenize_document(input);
        let _query_terms = tokenize_query(input);
        let _trigrams = extract_char_trigrams(input);
        let _benign = is_benign_token(input);
        let h = shannon_entropy(input);
        assert!(h >= 0.0 && h.is_finite());

        let spans = find_high_entropy_spans(input);
        for (start, end) in spans {
            assert!(start <= end);
            assert!(end <= input.len());
            assert!(input.is_char_boundary(start));
            assert!(input.is_char_boundary(end));
        }

        assert_eq!(damerau_levenshtein_within(input, input, 2), Some(0));
        assert!(is_within_edit_distance_1(input, input));
        let _dist = damerau_levenshtein_within(input, "中文🚀test", 2);
    }
}

#[test]
fn token_counter_monoid_homomorphism_and_subadditivity() {
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(TokenCounter::new().tokens(), 0);

    let pieces = [
        "",
        " ",
        "a",
        "中",
        "🚀",
        "中文记忆片段边界测试",
        "🚀🔥🧠👨‍👩‍👧‍👦",
        "!!!???...---===:::///\\\\\\",
        "svc:norma.bind_addr = \"127.0.0.1:19420\"",
        "mixed_中文_🚀_!!!_123",
    ];

    for a in pieces {
        for b in pieces {
            let mut combined = String::with_capacity(a.len() + b.len());
            combined.push_str(a);
            combined.push_str(b);

            let est_ab = estimate_tokens(&combined);
            let merged = TokenCounter::of(a).merged(TokenCounter::of(b));

            assert_eq!(
                merged.tokens(),
                est_ab,
                "homomorphism mismatch for a={a:?}, b={b:?}"
            );
            assert_eq!(merged.byte_len(), combined.len());

            let est_a = estimate_tokens(a);
            let est_b = estimate_tokens(b);
            assert!(
                est_a.saturating_add(est_b) >= est_ab,
                "subadditivity violated for a={a:?}, b={b:?}: {est_a} + {est_b} < {est_ab}"
            );
        }
    }
}

#[test]
fn compile_context_enforces_budget_bounds() {
    for &too_small in &[0_u32, 1, MIN_BUDGET_TOKENS - 1] {
        let input = empty_compile_input(too_small);
        let err = compile_context(&input);
        assert!(
            matches!(
                err,
                Err(CoreError::BudgetTooSmall {
                    budget,
                    min: MIN_BUDGET_TOKENS
                }) if budget == too_small
            ),
            "expected BudgetTooSmall for {too_small}, got {err:?}"
        );
    }

    for &too_large in &[MAX_BUDGET_TOKENS + 1, 100_000, u32::MAX] {
        let input = empty_compile_input(too_large);
        let err = compile_context(&input);
        assert!(
            matches!(
                err,
                Err(CoreError::BudgetTooLarge {
                    budget,
                    max: MAX_BUDGET_TOKENS
                }) if budget == too_large
            ),
            "expected BudgetTooLarge for {too_large}, got {err:?}"
        );
    }

    for &exact_bound in &[MIN_BUDGET_TOKENS, MAX_BUDGET_TOKENS] {
        let input = empty_compile_input(exact_bound);
        let compiled = match compile_context(&input) {
            Ok(c) => c,
            Err(e) => panic!("expected Ok at exact budget {exact_bound}, got {e:?}"),
        };
        assert_eq!(compiled.tokens_budget, exact_bound);
        assert!(compiled.tokens_used <= exact_bound);
        assert!(estimate_tokens(&compiled.full_text) <= exact_bound);
        assert!(compiled.full_text.len() <= MAX_COMPILE_BYTES);
    }
}

#[test]
fn compile_context_respects_max_bytes_and_budget_with_oversized_cjk_and_emoji_atoms() {
    let mut prefix_atoms = Vec::new();
    let mut candidates = Vec::new();
    let cjk_payload = "中文记忆边界测试数据".repeat(40);
    let emoji_payload = "🚀🔥🧠👨‍👩‍👧‍👦".repeat(30);

    for i in 0..80_u64 {
        let id = format!("atom-中文-{i:04}-🚀");
        let payload = if i % 2 == 0 {
            format!("{cjk_payload}-{i}")
        } else {
            format!("{emoji_payload}-{i}")
        };
        let atom = make_state_atom(
            &id,
            "",
            &format!("svc:utf8-{i}"),
            "payload",
            &payload,
            i + 1,
            if i < 10 {
                EpistemicTier::E3Axiom
            } else {
                EpistemicTier::E2Verified
            },
        );
        if i < 10 {
            prefix_atoms.push(atom.clone());
        }
        candidates.push(CandidateAtom {
            atom,
            struct_score_milli: 900,
            trig_score_milli: 800,
            lex_score_milli: 700,
            sem_score_milli: 600,
        });
    }

    for &budget in &[MIN_BUDGET_TOKENS, 512, MAX_BUDGET_TOKENS] {
        let input = CompileInput {
            space_id: "space-utf8".to_string(),
            session_id: "sess-utf8".to_string(),
            target_scope: ScopeKey::global(),
            head_seq: 100,
            budget_tokens: budget,
            prefix_ratio_milli: DEFAULT_PREFIX_RATIO_MILLI,
            prev_frame: None,
            known_prefix_hash: None,
            include_quarantine: false,
            prefix_eligible: prefix_atoms.clone(),
            candidates: candidates.clone(),
            referenced_blobs: Vec::new(),
        };

        let compiled = match compile_context(&input) {
            Ok(c) => c,
            Err(e) => panic!("compile_context failed at budget {budget}: {e:?}"),
        };
        assert!(compiled.full_text.len() <= MAX_COMPILE_BYTES);
        assert!(compiled.tokens_used <= budget);
        assert!(estimate_tokens(&compiled.full_text) <= budget);

        let pre_redacted = match compile_context_pre_redacted(&input) {
            Ok(c) => c,
            Err(e) => panic!("compile_context_pre_redacted failed at budget {budget}: {e:?}"),
        };
        assert!(pre_redacted.full_text.len() <= MAX_COMPILE_BYTES);
        assert!(pre_redacted.tokens_used <= budget);
        assert!(estimate_tokens(&pre_redacted.full_text) <= budget);
    }
}
