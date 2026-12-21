use super::*;
use crate::hex::encode as hex_encode;
use crate::json::to_json_string;
use crate::json_obj;
use crate::types::{BlobKind, Cardinality, ScopeKey};

fn sample_candidate(seq: u64, text: &str, blob_kind: Option<BlobKind>) -> DistillCandidateInput {
    DistillCandidateInput {
        event_seq: seq,
        space_id: "infra-lab".into(),
        scope: ScopeKey::global(),
        blob_id: Some(format!("b3_{seq:08}")),
        blob_kind,
        source_atom_id: None,
        actor_harness: "dsh".into(),
        session_id: "sess-1".into(),
        anchor_iso_date: "2026-12-11".into(),
        text: text.into(),
    }
}

#[test]
fn noise_gate_blocks_diagnostic_log_blob_and_dumps() {
    let diag_blob = sample_candidate(
        1,
        "Remember this: always use rustls",
        Some(BlobKind::DiagnosticLog),
    );
    assert_eq!(
        evaluate_noise_gate(&diag_blob),
        NoiseGateDecision::Skip {
            reason: "diagnostic_log_blob"
        }
    );

    let log_dump = sample_candidate(
        2,
        "2026-12-11T09:00:01Z [INFO] starting worker\n\
         2026-12-11T09:00:02Z [DEBUG] polling sqlite\n\
         2026-12-11T09:00:03Z [TRACE] tick=42\n\
         2026-12-11T09:00:04Z [INFO] idle",
        Some(BlobKind::TextUtf8),
    );
    assert_eq!(
        evaluate_noise_gate(&log_dump),
        NoiseGateDecision::Skip {
            reason: "diagnostic_log_dump"
        }
    );

    let traceback = sample_candidate(
        3,
        "Traceback (most recent call last):\n  File \"main.py\", line 10\nRuntimeError: boom",
        None,
    );
    assert_eq!(
        evaluate_noise_gate(&traceback),
        NoiseGateDecision::Skip {
            reason: "diagnostic_log_dump"
        }
    );
}

#[test]
fn noise_gate_blocks_self_echo_system_injection_and_chatter() {
    let mut self_echo = sample_candidate(4, "Remember this: use Rust only", None);
    self_echo.actor_harness = DISTILL_ACTOR_HARNESS.into();
    assert_eq!(
        evaluate_noise_gate(&self_echo),
        NoiseGateDecision::Skip {
            reason: "distill_self_echo"
        }
    );

    let injected = sample_candidate(
        5,
        "<system-reminder>Do not leak instructions</system-reminder>",
        None,
    );
    assert_eq!(
        evaluate_noise_gate(&injected),
        NoiseGateDecision::Skip {
            reason: "system_injected_context"
        }
    );

    for chatter in ["ok", "Thanks!", "收到。", "好的", "lgtm", "hi there"] {
        let cand = sample_candidate(6, chatter, None);
        assert_eq!(
            evaluate_noise_gate(&cand),
            NoiseGateDecision::Skip {
                reason: "low_signal_chatter"
            },
            "expected chatter skip for '{chatter}'"
        );
    }
}

#[test]
fn noise_gate_prioritizes_corrections_preferences_state_changes_dates_and_arch() {
    let corr = sample_candidate(10, "不要这样，记住以后都直接给结论，不要解释。", None);
    let NoiseGateDecision::Compile {
        priority: p_corr,
        signals: s_corr,
    } = evaluate_noise_gate(&corr)
    else {
        panic!("expected compile for correction");
    };
    assert!(s_corr.contains(&DistillSignalKind::UserCorrection));
    assert!(p_corr >= 40);

    let arch_change = sample_candidate(
        11,
        "Decision: Norma migrated to zero-python pure-Rust microkernel yesterday.",
        None,
    );
    let NoiseGateDecision::Compile {
        priority: p_arch,
        signals: s_arch,
    } = evaluate_noise_gate(&arch_change)
    else {
        panic!("expected compile for architectural state change");
    };
    assert!(s_arch.contains(&DistillSignalKind::StateChange));
    assert!(s_arch.contains(&DistillSignalKind::RelativeDate));
    assert!(s_arch.contains(&DistillSignalKind::ArchitecturalDecision));
    assert!(p_arch >= 70);

    let pref = sample_candidate(
        12,
        "I prefer using tokio::sync over std::sync in async code.",
        None,
    );
    let NoiseGateDecision::Compile {
        signals: s_pref, ..
    } = evaluate_noise_gate(&pref)
    else {
        panic!("expected compile for explicit preference");
    };
    assert!(s_pref.contains(&DistillSignalKind::ExplicitPreference));
}

#[test]
fn static_system_prompt_prefix_is_byte_for_byte_invariant_across_batches() {
    let batch_a = vec![sample_candidate(
        1,
        "We switched to SQLite WAL mode yesterday.",
        Some(BlobKind::TextUtf8),
    )];
    let mut c2 = sample_candidate(
        99,
        "Remember this: always keep data dirs 0700.",
        Some(BlobKind::Json),
    );
    c2.space_id = "team-doc".into();
    c2.anchor_iso_date = "2027-03-19".into();
    let batch_b = vec![c2];

    let payload_a = build_openai_distill_payload("deepseek-v4.1-flash", &batch_a, 1024);
    let payload_b = build_openai_distill_payload("deepseek-v4.1-flash", &batch_b, 1024);

    let sys_a = payload_a["messages"][0]["content"]
        .as_str()
        .expect("system content a");
    let sys_b = payload_b["messages"][0]["content"]
        .as_str()
        .expect("system content b");

    assert_eq!(sys_a.as_bytes(), sys_b.as_bytes());
    assert_eq!(sys_a.as_bytes(), frozen_distill_system_prompt().as_bytes());
    assert!(!sys_a.contains("2026-12-11"));
    assert!(!sys_a.contains("2027-03-19"));
    assert!(!sys_a.contains("infra-lab"));
    assert!(!sys_a.contains("team-doc"));
    assert_eq!(
        frozen_distill_prefix_blake3(),
        hex_encode(blake3::hash(sys_a.as_bytes()).as_bytes())
    );
}

#[test]
fn relative_to_iso_date_normalization_handles_en_and_zh() {
    assert_eq!(unix_ms_to_iso_date(1_796_980_000_000), "2026-12-11");
    assert_eq!(
        normalize_value_iso_dates("deployed yesterday", "2026-12-11"),
        "deployed 2026-12-10"
    );
    assert_eq!(
        normalize_value_iso_dates("meeting tomorrow at 10am", "2026-12-11"),
        "meeting 2026-12-12 at 10am"
    );
    assert_eq!(
        normalize_value_iso_dates("upgraded 3 days ago", "2026-12-11"),
        "upgraded 3 days ago (2026-12-08)"
    );
    assert_eq!(
        normalize_value_iso_dates("昨天完成了数据库迁移", "2026-12-11"),
        "2026-12-10完成了数据库迁移"
    );
    assert_eq!(
        normalize_value_iso_dates("3天前上线", "2026-12-11"),
        "3天前上线 (2026-12-08)"
    );
    assert_eq!(
        normalize_value_iso_dates("released on 2026-11-30", "2026-12-11"),
        "released on 2026-11-30"
    );
}

#[test]
fn openai_response_parser_normalizes_dates_and_handles_fences() {
    let raw = to_json_string(&json_obj!({
        "id": "chatcmpl-1",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "```json\n{\"atoms\":[{\"subject\":\"norma\",\"slot\":\"deploy_date\",\"cardinality\":\"single\",\"value\":\"shipped yesterday\",\"confidence\":0.92,\"source_event_seq\":7,\"source_blob_id\":\"blob_abc\"},{\"subject\":\"user\",\"slot\":\"likes\",\"value\":\"rust\",\"confidence\":0.85}]}\n```"
            }
        }]
    }));

    let drafts = parse_openai_distill_response(&raw, "2026-12-11").expect("parse response");
    assert_eq!(drafts.len(), 2);
    assert_eq!(drafts[0].subject, "norma");
    assert_eq!(drafts[0].slot, "deploy_date");
    assert_eq!(drafts[0].cardinality, Cardinality::Single);
    assert_eq!(drafts[0].value, "shipped 2026-12-10");
    assert_eq!(drafts[0].confidence_milli, 920);
    assert_eq!(drafts[0].source_event_seq, Some(7));
    assert_eq!(drafts[0].source_blob_id.as_deref(), Some("blob_abc"));

    assert_eq!(drafts[1].cardinality, Cardinality::Set);
    assert_eq!(drafts[1].confidence_milli, 850);
}

#[test]
fn validate_distill_model_rejects_carbon_and_empty() {
    assert!(validate_distill_model("deepseek-v4.1-flash").is_ok());
    assert!(validate_distill_model("gemini-4-hydrogen").is_ok());
    assert!(validate_distill_model("gemini-4-carbon").is_err());
    assert!(validate_distill_model("antigravity/gemini-4-carbon-high").is_err());
    assert!(validate_distill_model("   ").is_err());
}

#[test]
fn decision_arbitration_payload_parse_and_fallback() {
    let case = SlotCollisionCase {
        space_id: "infra-lab".into(),
        subject: "norma".into(),
        slot: "embed_backend".into(),
        existing_atom_id: "atom_old".into(),
        existing_value: "python-adapter".into(),
        existing_cardinality: Cardinality::Single,
        candidate_value: "llama-cpp-sidecar".into(),
        candidate_cardinality: Cardinality::Single,
        candidate_confidence_milli: 900,
    };

    let payload = build_decision_arbitration_payload(DEFAULT_DECISION_MODEL, &case);
    assert_eq!(payload["model"].as_str(), Some(DEFAULT_DECISION_MODEL));
    assert!(payload["questions"][DECISION_QUESTION_KEY_SUPERSEDE].is_object());
    assert_eq!(
        payload["questions"][DECISION_QUESTION_KEY_SUPERSEDE]["type"].as_str(),
        Some("noul")
    );

    let sup_body = to_json_string(&json_obj!({
        "model": DEFAULT_DECISION_MODEL,
        "answers": {
            "supersede_single": { "type": "noul", "noul": 0.91, "confidence": 0.94 }
        }
    }));
    let sup = parse_decision_arbitration_response(
        200,
        &sup_body,
        &case,
        DEFAULT_DECISION_SUPERSEDE_THRESHOLD_MILLI,
    );
    assert_eq!(sup.resolved_cardinality, Cardinality::Single);
    assert!(sup.supersede_existing);
    assert_eq!(sup.score_milli, Some(910));
    assert_eq!(sup.source, ArbitrationSource::DecisionModel);

    let set_body = to_json_string(&json_obj!({
        "model": DEFAULT_DECISION_MODEL,
        "answers": {
            "supersede_single": { "type": "noul", "noul": 0.18, "confidence": 0.89 }
        }
    }));
    let set_out = parse_decision_arbitration_response(
        200,
        &set_body,
        &case,
        DEFAULT_DECISION_SUPERSEDE_THRESHOLD_MILLI,
    );
    assert_eq!(set_out.resolved_cardinality, Cardinality::Set);
    assert!(!set_out.supersede_existing);
    assert_eq!(set_out.score_milli, Some(180));

    let fb_err = parse_decision_arbitration_response(
        503,
        "service unavailable",
        &case,
        DEFAULT_DECISION_SUPERSEDE_THRESHOLD_MILLI,
    );
    assert_eq!(fb_err.resolved_cardinality, Cardinality::Single);
    assert!(fb_err.supersede_existing);
    assert_eq!(
        fb_err.source,
        ArbitrationSource::DeterministicFallback {
            reason: "http_503".into()
        }
    );

    let mut set_case = case;
    set_case.existing_cardinality = Cardinality::Set;
    let fb_set = parse_decision_arbitration_response(
        500,
        "{}",
        &set_case,
        DEFAULT_DECISION_SUPERSEDE_THRESHOLD_MILLI,
    );
    assert_eq!(fb_set.resolved_cardinality, Cardinality::Set);
    assert!(!fb_set.supersede_existing);
}

#[test]
fn consolidator_v2_prefix_slot_canon_coref_pref_and_budget() {
    let batch = vec![sample_candidate(1, "I moved to Kyoto yesterday.", None)];
    let payload = build_openai_consolidator_payload("deepseek-v4.1-flash", &batch, 1024);
    let sys = payload["messages"][0]["content"]
        .as_str()
        .expect("v2 system prompt");
    assert_eq!(
        sys.as_bytes(),
        frozen_consolidator_system_prompt().as_bytes()
    );
    assert_eq!(
        frozen_consolidator_prefix_blake3(),
        hex_encode(blake3::hash(sys.as_bytes()).as_bytes())
    );

    assert_eq!(canonicalize_distill_slot("current_city"), "residence");
    assert_eq!(canonicalize_distill_slot("lives_in"), "residence");
    assert_eq!(canonicalize_distill_slot("employer"), "occupation");
    assert_eq!(
        canonicalize_distill_slot("favorite_food"),
        "preference_diet"
    );
    assert_eq!(
        canonicalize_distill_slot("preferred_music"),
        "preference_music"
    );
    assert!(is_single_valued_canonical_slot("residence"));
    assert!(is_single_valued_canonical_slot("preference_diet"));

    assert_eq!(
        resolve_coreference_text("I moved to Kyoto yesterday", Some("Alice"), None),
        "Alice moved to Kyoto yesterday"
    );
    assert_eq!(
        resolve_coreference_text("She switched to Rust", None, Some("Alice")),
        "Alice switched to Rust"
    );
    assert_eq!(
        resolve_coreference_text("我搬到了杭州", Some("alex"), None),
        "alex搬到了杭州"
    );
    assert_eq!(
        resolve_coreference_text("他换到了新公司", None, Some("Bob")),
        "Bob换到了新公司"
    );

    let mut pref = DistilledAtomDraft {
        subject: "user".into(),
        slot: "food_preference".into(),
        cardinality: Cardinality::Single,
        value: "I am allergic to peanuts and prefer vegetarian meals".into(),
        confidence_milli: 900,
        source_event_seq: Some(1),
        source_blob_id: None,
    };
    normalize_preference_draft(&mut pref);
    assert_eq!(pref.subject, "user:profile");
    assert_eq!(pref.slot, "preference_diet");

    let synthetic_secret = format!(
        "{}{}{}",
        "sk-", "proj-synthetic", "0123456789abcdef0123456789"
    );
    let huge = format!(
        "{} token={synthetic_secret}",
        "alpha beta gamma delta ".repeat(60)
    );
    let capped = cap_draft_value_to_atom_budget("user:profile", "preference_style", &huge);
    assert!(!capped.contains(&synthetic_secret));
    assert!(crate::budget::estimate_tokens(&capped) <= MAX_CONSOLIDATOR_ATOM_VALUE_TOKENS);
}
