use std::collections::BTreeMap;

use norma_core::{JevSemanticFacetMask, MAX_COMPILE_BYTES, estimate_tokens};
use norma_store::CompileResponse;

use super::{apply_jev_verdict_to_response, sync_norm_header_tokens};
use crate::jev_rerank::{AbstentionVerdict, JevRankedCandidate, JevRerankResult, JevRerankSource};

fn make_verdict(
    ranked: Vec<JevRankedCandidate>,
    abstention_verdict: AbstentionVerdict,
    answerable_probability_milli: Option<u16>,
) -> JevRerankResult {
    JevRerankResult {
        ranked,
        abstention_verdict,
        answerable_probability_milli,
        selected_category: None,
        category_confidence_milli: None,
        detected_facets: JevSemanticFacetMask::EMPTY,
        compile_hints: Vec::new(),
        source: JevRerankSource::SystemOneLive,
        latency_ms: 4,
    }
}

fn ranked_item(id: &str, jev_score_milli: u16) -> JevRankedCandidate {
    JevRankedCandidate {
        id: id.to_owned(),
        rank_score_milli: jev_score_milli,
        jev_score_milli: Some(jev_score_milli),
        confidence_milli: 900,
        prior_score_milli: 400,
    }
}

fn build_norm_response(
    prefix_block: &str,
    handles_block: &str,
    delta_block: &str,
    budget_tokens: u32,
) -> CompileResponse {
    let mut full = format!(
        "=== NORM/1 prefix_hash=b3:0123456789abcdef epoch=1 cut_seq=12 tok=0/{budget_tokens} ==="
    );
    for blk in [prefix_block, handles_block, delta_block] {
        if !blk.is_empty() {
            full.push('\n');
            full.push_str(blk);
        }
    }
    let tokens_used = sync_norm_header_tokens(&mut full);
    CompileResponse {
        space_id: "sp_budget".into(),
        epoch_num: 1,
        epoch_base_seq: 12,
        prefix_hash: "b3:0123456789abcdef".into(),
        tokens_budget: budget_tokens,
        prefix_block: prefix_block.to_owned(),
        handles_block: handles_block.to_owned(),
        delta_block: delta_block.to_owned(),
        full_text: full,
        tokens_used,
        snapshot_seq: 12,
        ..CompileResponse::default()
    }
}

fn assert_header_tok_matches(resp: &CompileResponse) {
    let expected = format!(" tok={}/", resp.tokens_used);
    assert!(
        resp.full_text
            .lines()
            .next()
            .is_some_and(|hdr| hdr.contains(&expected)),
        "NORM/1 header tok mismatch: expected {expected} in {}",
        resp.full_text
    );
}

#[test]
fn tight_two_filler_delta_evicts_low_value_tail_and_syncs_refs_and_header() {
    let prefix = "[FROZEN_PREFIX]\nschema=NORM/1 layout=prefix_then_delta\nspace_anchor=sp_budget base_seq=12\n[/FROZEN_PREFIX]";
    let delta = "[SCOPED_DELTA]\n\
        [1111aaaa E2] session:s1:user.turn_1 += \"[2026-04-01] Casual coffee chat and morning weather notes #1.\"\n\
        [2222bbbb E2] session:s2:user.turn_2 += \"[2026-04-02] Weekend grocery list and pantry inventory notes #2.\"\n\
        [/SCOPED_DELTA]";
    let mut resp = build_norm_response(prefix, "", delta, 200);
    resp.delta_exposed = vec![
        ("1111aaaa00000001".into(), 1),
        ("2222bbbb00000002".into(), 1),
    ];
    let tight_budget = resp.tokens_used.saturating_add(8);
    resp.tokens_budget = tight_budget;
    let orig_prefix = resp.prefix_block.clone();

    let mut clauses = BTreeMap::new();
    clauses.insert(
        "9999ffff00000009".into(),
        (
            3,
            "Replaced worn drivetrain chain and cassette on the road bicycle.".into(),
        ),
    );
    let verdict = make_verdict(
        vec![ranked_item("9999ffff00000009", 920)],
        AbstentionVerdict::ForceAnswer,
        Some(880),
    );

    apply_jev_verdict_to_response("", tight_budget, &mut resp, &verdict, &clauses);

    assert!(resp.full_text.contains("chain and cassette"));
    assert!(!resp.full_text.contains("grocery list"));
    assert!(resp.full_text.contains("coffee chat"));
    assert_eq!(resp.prefix_block, orig_prefix);
    assert_eq!(resp.tokens_used, estimate_tokens(&resp.full_text));
    assert!(resp.tokens_used <= tight_budget);
    assert!(resp.full_text.len() <= MAX_COMPILE_BYTES);
    assert_header_tok_matches(&resp);
    assert!(
        resp.delta_exposed
            .iter()
            .any(|(id, rev)| id == "9999ffff00000009" && *rev == 3)
    );
    assert!(
        resp.delta_exposed
            .iter()
            .any(|(id, _)| id == "1111aaaa00000001")
    );
    assert!(
        !resp
            .delta_exposed
            .iter()
            .any(|(id, _)| id == "2222bbbb00000002")
    );
}

#[test]
fn ridge_bike_query_evicts_redundant_tail_filler_while_preserving_unique_coverage() {
    let prefix = "[FROZEN_PREFIX]\nschema=NORM/1 layout=prefix_then_delta\nspace_anchor=sp_bike base_seq=12\n[/FROZEN_PREFIX]";
    let delta = "[SCOPED_DELTA]\n\
        [11688874 E2] session:s5:user.turn_5 += \"[2026-04-06] We talked about dawn ridge rides, crosswinds, and trail lighting tips #5.\"\n\
        [5632e299 E2] session:s6:user.turn_6 += \"[2026-04-07] We talked about dawn ridge rides, crosswinds, and trail lighting tips #6.\"\n\
        [/SCOPED_DELTA]";
    let mut resp = build_norm_response(prefix, "", delta, 260);
    resp.delta_exposed = vec![
        ("1168887400000005".into(), 1),
        ("5632e29900000006".into(), 1),
    ];
    let tight_budget = resp.tokens_used.saturating_add(12);
    resp.tokens_budget = tight_budget;

    let mut clauses = BTreeMap::new();
    clauses.insert(
        "a141744f00000099".into(),
        (
            1,
            "Serviced the cargo bicycle with a new rear hub and bearings plus a ceramic pulley."
                .into(),
        ),
    );
    let verdict = make_verdict(
        vec![ranked_item("a141744f00000099", 920)],
        AbstentionVerdict::ForceAnswer,
        Some(860),
    );
    let query = "My dawn ridge rides feel smoother on this bike despite the crosswinds. What could explain the change?";

    apply_jev_verdict_to_response(query, tight_budget, &mut resp, &verdict, &clauses);

    assert!(resp.full_text.contains("hub and bearings"));
    assert!(resp.full_text.contains("tips #5"));
    assert!(!resp.full_text.contains("tips #6"));
    assert_eq!(resp.tokens_used, estimate_tokens(&resp.full_text));
    assert!(resp.tokens_used <= tight_budget);
    assert!(
        !resp
            .delta_exposed
            .iter()
            .any(|(id, _)| id == "5632e29900000006")
    );
    assert!(
        resp.delta_exposed
            .iter()
            .any(|(id, _)| id == "a141744f00000099")
    );
}

#[test]
fn promoted_overflow_handle_is_pruned_while_preserving_other_handles_and_blobs() {
    let prefix = "[FROZEN_PREFIX]\nschema=NORM/1 layout=prefix_then_delta\n[/FROZEN_PREFIX]";
    let handles = "[LAZY_HANDLES]\n\
        @blob:b3:abcdef012345 kind=doc tok=120\n\
        @atom:a141744f kind=state slot=session:s_hidden:user.turn_hidden tok=68\n\
        @atom:b252855e kind=state slot=session:s_other:user.turn_other tok=40\n\
        [/LAZY_HANDLES]";
    let delta = "[SCOPED_DELTA]\n\
        [11688874 E2] session:s5:user.turn_5 += \"Baseline context note.\"\n\
        [/SCOPED_DELTA]";
    let mut resp = build_norm_response(prefix, handles, delta, 300);
    resp.delta_exposed = vec![("1168887400000005".into(), 1)];
    resp.overflow_handles = vec!["a141744f99999999".into(), "b252855e88888888".into()];
    resp.emitted_blobs = vec!["b3:abcdef0123456789".into()];

    let mut clauses = BTreeMap::new();
    clauses.insert(
        "a141744f99999999".into(),
        (2, "Replaced worn bicycle chain and cassette.".into()),
    );
    let verdict = make_verdict(
        vec![ranked_item("a141744f99999999", 910)],
        AbstentionVerdict::Neutral,
        None,
    );

    apply_jev_verdict_to_response("", 300, &mut resp, &verdict, &clauses);

    assert!(resp.delta_block.contains("chain and cassette"));
    assert!(!resp.handles_block.contains("@atom:a141744f"));
    assert!(resp.handles_block.contains("@blob:b3:abcdef012345"));
    assert!(resp.handles_block.contains("@atom:b252855e"));
    assert!(!resp.full_text.contains("@atom:a141744f"));
    assert_eq!(resp.overflow_handles, vec!["b252855e88888888".to_owned()]);
    assert_eq!(resp.emitted_blobs, vec!["b3:abcdef0123456789".to_owned()]);
    assert_eq!(resp.kv_wire_split().0, resp.prefix_block);
    assert_eq!(resp.tokens_used, estimate_tokens(&resp.full_text));
    assert_header_tok_matches(&resp);
}

#[test]
fn protected_directives_and_guards_never_evicted_and_insufficient_budget_rejects() {
    let delta = "[SCOPED_DELTA]\n\
        [QUERY_TEMPORAL_ANCHOR] reference_date=2026-05-10 resolved_target=2026-05-01\n\
        [a1b2c3d4 E3 !FORBID] prod:deploy :: mutate_without_approval => USE \"staged_rollout\"\n\
        [!AUTHORITATIVE_UPDATE slot=policy(prod)] latest=strict\n\
        [/SCOPED_DELTA]";
    let mut resp = build_norm_response("", "", delta, 120);
    resp.delta_exposed = vec![("a1b2c3d400000001".into(), 1)];
    let tight_budget = resp.tokens_used.saturating_add(4);
    resp.tokens_budget = tight_budget;
    let snapshot = resp.clone();

    let mut clauses = BTreeMap::new();
    clauses.insert(
        "eeee000011112222".into(),
        (
            1,
            "High confidence replacement candidate that cannot fit without evicting directives."
                .into(),
        ),
    );
    let verdict = make_verdict(
        vec![ranked_item("eeee000011112222", 950)],
        AbstentionVerdict::ForceAnswer,
        Some(900),
    );

    apply_jev_verdict_to_response("", tight_budget, &mut resp, &verdict, &clauses);

    assert_eq!(resp, snapshot);
}

#[test]
fn already_over_budget_response_rejects_without_clamping_tokens_used() {
    let delta = "[SCOPED_DELTA]\n\
        [!AUTHORITATIVE_UPDATE slot=deploy] locked_version=4.2.0\n\
        [c0ffee01 E3 !REQUIRE] release:gate :: pass_all_checks\n\
        [/SCOPED_DELTA]";
    let mut resp = CompileResponse::empty("sp_over".into(), 120);
    resp.delta_block = delta.to_owned();
    resp.full_text = delta.to_owned();
    resp.tokens_used = estimate_tokens(&resp.full_text);
    let orig_tokens = resp.tokens_used;
    let impossible_budget = orig_tokens.saturating_sub(15).max(1);
    let snapshot = resp.clone();

    let mut clauses = BTreeMap::new();
    clauses.insert(
        "deadbeef00000001".into(),
        (1, "New evidence clause that cannot fit.".into()),
    );
    let verdict = make_verdict(
        vec![ranked_item("deadbeef00000001", 930)],
        AbstentionVerdict::ForceAnswer,
        Some(900),
    );

    apply_jev_verdict_to_response("", impossible_budget, &mut resp, &verdict, &clauses);

    assert_eq!(resp, snapshot);
    assert_eq!(resp.tokens_used, orig_tokens);
}

#[test]
fn prefix_block_stays_byte_identical_when_unwrapped_delta_substrings_prefix() {
    let shared_line = "shared_anchor_fact = \"alpha\"";
    let prefix = format!("[FROZEN_PREFIX]\n{shared_line}\n[/FROZEN_PREFIX]");
    let mut resp = build_norm_response(&prefix, "", shared_line, 240);
    resp.delta_exposed = vec![("f00dbabe00000001".into(), 1)];
    let orig_prefix = resp.prefix_block.clone();

    let mut clauses = BTreeMap::new();
    clauses.insert(
        "abcd123400000002".into(),
        (1, "Additional verified memory detail from session.".into()),
    );
    let verdict = make_verdict(
        vec![ranked_item("abcd123400000002", 890)],
        AbstentionVerdict::Neutral,
        None,
    );

    apply_jev_verdict_to_response("", 240, &mut resp, &verdict, &clauses);

    assert_eq!(resp.prefix_block, orig_prefix);
    assert!(resp.full_text.contains(&orig_prefix));
    assert!(
        resp.delta_block
            .contains("Additional verified memory detail")
    );
    assert_eq!(resp.tokens_used, estimate_tokens(&resp.full_text));
    assert_header_tok_matches(&resp);
}

#[test]
fn utf8_multibyte_compaction_and_max_compile_bytes_ceiling_are_enforced() {
    let delta = "[SCOPED_DELTA]\n[11112222 E2] note:zh.a = \"基础条目\"\n[/SCOPED_DELTA]";
    let mut resp = build_norm_response("", "", delta, 200);
    resp.delta_exposed = vec![("1111222200000001".into(), 1)];
    let tight_budget = resp.tokens_used.saturating_add(48);

    let long_cjk = "🚴‍♂️ 更换了公路车磨损链条与飞轮并安装码表。".repeat(12);
    let mut clauses = BTreeMap::new();
    clauses.insert("3333444400000002".into(), (1, long_cjk));
    let verdict = make_verdict(
        vec![ranked_item("3333444400000002", 680)],
        AbstentionVerdict::Neutral,
        None,
    );

    apply_jev_verdict_to_response("链条 飞轮", tight_budget, &mut resp, &verdict, &clauses);

    assert!(resp.delta_block.contains("[jev:680]"));
    assert!(resp.delta_block.contains("基础条目"));
    assert_eq!(resp.tokens_used, estimate_tokens(&resp.full_text));
    assert!(resp.tokens_used <= tight_budget);
    assert!(resp.full_text.len() <= MAX_COMPILE_BYTES);

    let pad_len = MAX_COMPILE_BYTES.saturating_sub(280);
    let huge_prefix = format!("[FROZEN_PREFIX]\n{}\n[/FROZEN_PREFIX]", "a".repeat(pad_len));
    let mut near_cap = build_norm_response(
        &huge_prefix,
        "",
        "[SCOPED_DELTA]\n[!DECISION2_ANCHOR locked=true]\n[/SCOPED_DELTA]",
        20_000,
    );
    assert!(near_cap.full_text.len() < MAX_COMPILE_BYTES);
    let mut cap_clauses = BTreeMap::new();
    cap_clauses.insert(
        "5555666600000003".into(),
        (1, "中文压力测试条款：".to_owned() + &"记录内容".repeat(40)),
    );
    let cap_verdict = make_verdict(
        vec![ranked_item("5555666600000003", 900)],
        AbstentionVerdict::Neutral,
        None,
    );

    apply_jev_verdict_to_response(
        "记录内容",
        20_000,
        &mut near_cap,
        &cap_verdict,
        &cap_clauses,
    );

    assert!(near_cap.delta_block.contains("[jev:900]"));
    assert!(near_cap.full_text.len() <= MAX_COMPILE_BYTES);
    assert_eq!(near_cap.tokens_used, estimate_tokens(&near_cap.full_text));
    assert!(near_cap.tokens_used <= 20_000);

    let full_pad_len = MAX_COMPILE_BYTES.saturating_sub(195);
    let full_prefix = format!(
        "[FROZEN_PREFIX]\n{}\n[/FROZEN_PREFIX]",
        "a".repeat(full_pad_len)
    );
    let mut no_byte_room = build_norm_response(
        &full_prefix,
        "",
        "[SCOPED_DELTA]\n[!DECISION2_ANCHOR locked=true]\n[/SCOPED_DELTA]",
        20_000,
    );
    assert!(no_byte_room.full_text.len() <= MAX_COMPILE_BYTES);
    let snap = no_byte_room.clone();
    apply_jev_verdict_to_response(
        "记录内容",
        20_000,
        &mut no_byte_room,
        &cap_verdict,
        &cap_clauses,
    );
    assert_eq!(no_byte_room, snap);
}

#[test]
fn dynamic_secret_redacted_before_injection_and_compaction_has_no_torn_tag() {
    let mut resp = build_norm_response(
        "",
        "",
        "[SCOPED_DELTA]\n[!DECISION2_ANCHOR locked=true]\n[/SCOPED_DELTA]",
        300,
    );
    let secret_body = ["9f8e7d6c", "5b4a3210", "fedcba98", "76543210"].concat();
    let dynamic_secret = format!("{}={}{}", "api_key", "dyn_tok_", secret_body);
    let clause = format!(
        "Deployment note with {} and additional verbose telemetry details {}.",
        dynamic_secret,
        "diagnostics ".repeat(24)
    );
    let mut clauses = BTreeMap::new();
    clauses.insert("7777888800000004".into(), (1, clause));
    let verdict = make_verdict(
        vec![ranked_item("7777888800000004", 910)],
        AbstentionVerdict::Neutral,
        None,
    );

    let tight_budget = resp.tokens_used.saturating_add(44);
    apply_jev_verdict_to_response("Deployment", tight_budget, &mut resp, &verdict, &clauses);

    assert!(!resp.full_text.contains(&secret_body));
    assert!(!resp.delta_block.contains(&secret_body));
    for line in resp.delta_block.lines() {
        if let Some(pos) = line.rfind("[REDACTED") {
            assert!(
                line[pos..].contains(']'),
                "compaction left torn redaction marker in line: {line}"
            );
        }
    }
    assert_eq!(resp.tokens_used, estimate_tokens(&resp.full_text));
    assert!(resp.tokens_used <= tight_budget);
}

#[test]
fn dedups_ranked_ids_clauses_and_grounding_note_and_protects_existing_jev_ids() {
    let delta = "[SCOPED_DELTA]\n\
        [11111111 E2] session:s1:user.turn_1 += \"Already exposed high value fact.\"\n\
        [!GROUNDING_NOTE verified_answerable=true answer_or_infer_directly_from_memory_facts]\n\
        [/SCOPED_DELTA]";
    let mut resp = build_norm_response("", "", delta, 240);
    resp.pinned_prefix = vec![("pin00001".into(), 1)];
    resp.delta_exposed = vec![("1111111100000001".into(), 1)];

    let mut clauses = BTreeMap::new();
    clauses.insert(
        "pin00001".into(),
        (1, "Pinned fact should not re-inject.".into()),
    );
    clauses.insert(
        "2222222200000002".into(),
        (1, "Unique promoted evidence clause.".into()),
    );
    clauses.insert(
        "3333333300000003".into(),
        (1, "Unique promoted evidence clause.".into()),
    );
    let verdict = make_verdict(
        vec![
            ranked_item("1111111100000001", 950),
            ranked_item("pin00001", 940),
            ranked_item("2222222200000002", 920),
            ranked_item("2222222200000002", 910),
            ranked_item("3333333300000003", 900),
        ],
        AbstentionVerdict::ForceAnswer,
        Some(900),
    );

    apply_jev_verdict_to_response("", 240, &mut resp, &verdict, &clauses);

    assert_eq!(resp.delta_block.matches("[!GROUNDING_NOTE").count(), 1);
    assert_eq!(
        resp.delta_block
            .matches("Unique promoted evidence clause.")
            .count(),
        1
    );
    assert!(
        !resp
            .delta_block
            .contains("Pinned fact should not re-inject.")
    );
    assert!(
        resp.delta_block
            .contains("Already exposed high value fact.")
    );
    assert_eq!(
        resp.delta_exposed
            .iter()
            .filter(|(id, _)| id == "2222222200000002")
            .count(),
        1
    );
    assert!(
        !resp
            .delta_exposed
            .iter()
            .any(|(id, _)| id == "3333333300000003")
    );
}

#[test]
fn medium_confidence_candidate_never_evicts_base_lines() {
    let delta = "[SCOPED_DELTA]\n\
        [1111aaaa E2] session:s1:user.turn_1 += \"Existing filler line alpha.\"\n\
        [2222bbbb E2] session:s2:user.turn_2 += \"Existing filler line beta.\"\n\
        [/SCOPED_DELTA]";
    let mut resp = build_norm_response("", "", delta, 200);
    resp.delta_exposed = vec![
        ("1111aaaa00000001".into(), 1),
        ("2222bbbb00000002".into(), 1),
    ];
    let tight_budget = resp.tokens_used.saturating_add(5);
    let snapshot = resp.clone();

    let mut clauses = BTreeMap::new();
    clauses.insert(
        "4444cccc00000004".into(),
        (
            1,
            "Medium confidence candidate that must not evict existing lines.".into(),
        ),
    );
    let verdict = make_verdict(
        vec![ranked_item("4444cccc00000004", 680)],
        AbstentionVerdict::Neutral,
        None,
    );

    apply_jev_verdict_to_response("", tight_budget, &mut resp, &verdict, &clauses);

    assert_eq!(resp, snapshot);
}
