use norma_core::{
    AtomKind, BlobKind, GuardPolarity, MAX_ATOM_TOKENS, Redactor, ScopeKey, WitnessKind,
};

use crate::bulk::{BulkIngestItem, validate_atom_kind_strict};

use super::extract::measure_kind_tokens;
use super::types::MAX_HINT_BYTES;
use super::*;

#[test]
fn distill_enforces_token_bound_and_forbid_redirect() {
    let huge_rule = format!(
        "禁止在 LensBench 校准时更换 iris 测量模块（包括转台、滤镜和快门）{}；使用只读仪表查看曝光记录。",
        " 补充说明".repeat(80)
    );
    let item = distill_document(DocumentInput {
        source_family: "nowledge".to_string(),
        doc_kind: DocKind::Rule,
        source_id: "rule_001".to_string(),
        space_id: Some("infra-lab".to_string()),
        scope: ScopeKey::global(),
        title: "LensBench IRIS Plugin Guard".to_string(),
        content: huge_rule,
        tags: vec!["lensbench".to_string()],
        created_at_ms: Some(1_700_000_000_000),
        lifecycle: DocLifecycle::Active,
        witness_override: None,
        max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
    })
    .expect("distilled item");

    let BulkIngestItem::DocumentWithAtoms { blob, atoms } = item else {
        panic!("expected DocumentWithAtoms");
    };
    assert!(!blob.data.is_empty());
    assert!(!atoms.is_empty());

    for a in &atoms {
        validate_atom_kind_strict(&a.kind).expect("strict validation");
        let tier = norma_core::ingest_policy(a.witness_kind).0;
        let toks = measure_kind_tokens(&a.kind, tier);
        assert!(
            toks <= u32::from(MAX_ATOM_TOKENS),
            "atom exceeded 120 tokens: {toks}"
        );
        if let AtomKind::Guard {
            polarity: GuardPolarity::Forbid,
            redirect,
            ..
        } = &a.kind
        {
            assert!(
                redirect.as_deref().is_some_and(|r| !r.trim().is_empty()),
                "bare !FORBID emitted!"
            );
        }
    }
}

#[test]
fn distill_extracts_bilingual_aliases_and_preserves_literals() {
    let content = "\
语音别名：VE LA / Vella = Vela，FLT = Cove 7 Flint，虹镜头 / IR = Cove 7 Iris，R MAX 3.2 = Reef Max 3.2。\n\
默认监听 127.0.0.1:19420，路径 /srv/fixture/Workspaces/norma/crates/norma-core/src/redact.rs。\n";

    let item = distill_document(DocumentInput {
        source_family: "nowledge".to_string(),
        doc_kind: DocKind::Memory,
        source_id: "mem_alias".to_string(),
        space_id: None,
        scope: ScopeKey::global(),
        title: "Instrument Labels and Aliases".to_string(),
        content: content.to_string(),
        tags: Vec::new(),
        created_at_ms: None,
        lifecycle: DocLifecycle::Active,
        witness_override: None,
        max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
    })
    .expect("distilled");

    let BulkIngestItem::DocumentWithAtoms { blob, atoms } = item else {
        panic!("expected bundle");
    };
    assert_eq!(blob.space_id, "infra-lab");
    assert!(blob.hint.contains("127.0.0.1:19420"));
    assert!(atoms.iter().any(|a| {
        matches!(&a.kind, AtomKind::State { subject, .. } if subject.starts_with("alias:"))
    }));
}

#[test]
fn distill_session_never_inlines_raw_chat_and_quarantines_excluded() {
    let long_chat = "hello world chatter ".repeat(200);
    let item = distill_session(SessionInput {
        agent_family: "codex".to_string(),
        session_id: "cx-001".to_string(),
        space_id: None,
        workspace: Some("/srv/fixture/Workspaces/norma".to_string()),
        title: "Fix SQLite WAL bind 127.0.0.1:19420".to_string(),
        created_at_ms: Some(1_700_000_000_000),
        turns: vec![
            SessionTurn {
                role: "user".to_string(),
                text: long_chat.clone(),
                tool_name: None,
            },
            SessionTurn {
                role: "assistant".to_string(),
                text: "Root cause: port 127.0.0.1:19420 WAL mode configured cleanly.".to_string(),
                tool_name: None,
            },
        ],
        exclude_from_distillation: false,
        max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
    })
    .expect("session item");

    let BulkIngestItem::DocumentWithAtoms { blob, atoms } = item else {
        panic!("expected bundle");
    };
    assert_eq!(blob.kind, BlobKind::DiagnosticLog);
    assert_eq!(blob.space_id, "infra-lab");
    assert!(!atoms.is_empty());
    for a in &atoms {
        let tier = norma_core::ingest_policy(a.witness_kind).0;
        assert!(measure_kind_tokens(&a.kind, tier) <= u32::from(MAX_ATOM_TOKENS));
        assert_eq!(a.witness_kind, WitnessKind::Corroboration);
    }
}

fn context_dependent_secret_cases() -> Vec<(&'static str, String, String)> {
    let cases: Vec<(&'static str, String, String)> = vec![
        (
            "auth_bearer",
            ["cnry", "-auth-", "11223344"].concat(),
            "Authorization: Bearer ".to_string(),
        ),
        (
            "cookie_session",
            ["cnry", "_sess_", "55667788"].concat(),
            "Cookie: session=".to_string(),
        ),
        (
            "set_cookie_sid",
            ["cnry", "_sid_", "99001122"].concat(),
            "Set-Cookie: sid=".to_string(),
        ),
        (
            "cjk_password_kv",
            ["cnry", "_pwd_", "33445566"].concat(),
            "密码password=".to_string(),
        ),
        (
            "x_api_key",
            ["cnry", "_key_", "77889900"].concat(),
            "x-api-key: ".to_string(),
        ),
    ];

    // Verify each canary is context-dependent (bare token does NOT trigger L3 alone),
    // proving these tests genuinely guard against context-stripping leaks.
    let redactor = Redactor::global();
    for (label, canary, prefix) in &cases {
        assert!(
            !redactor.contains_secret(canary),
            "test canary {label} must not trigger L3 alone"
        );
        let combined = format!("{prefix}{canary}");
        assert!(
            !redactor.redact_text(&combined).contains(canary.as_str()),
            "redactor must redact {label} when context is intact"
        );
    }

    cases
        .into_iter()
        .map(|(label, canary, prefix)| {
            let payload = format!("{prefix}{canary}");
            (label, canary, payload)
        })
        .collect()
}

fn assert_item_has_zero_canary(item: &BulkIngestItem, label: &str, canary: &str) {
    let serialized = norma_core::json::to_json_string(&norma_core::json::ToJson::to_json(item));
    assert!(
        !serialized.contains(canary),
        "canary leaked in serialized BulkIngestItem for {label}: {serialized}"
    );
    if let BulkIngestItem::DocumentWithAtoms { blob, atoms } = item {
        assert!(
            !blob.hint.contains(canary),
            "canary leaked in BlobMeta.hint for {label}: {}",
            blob.hint
        );
        let blob_text = String::from_utf8_lossy(&blob.data);
        assert!(
            !blob_text.contains(canary),
            "canary leaked in blob bytes for {label}: {blob_text}"
        );
        assert!(
            !blob.space_id.contains(canary)
                && !blob.actor_harness.contains(canary)
                && !blob.session_id.contains(canary),
            "canary leaked in blob metadata for {label}"
        );
        for atom in atoms {
            let atom_json =
                norma_core::json::to_json_string(&norma_core::json::ToJson::to_json(atom));
            assert!(
                !atom_json.contains(canary),
                "canary leaked in emitted atom for {label}: {atom_json}"
            );
        }
    }
}

fn assert_persisted_store_has_zero_canary(store: &crate::NormaStore, canaries: &[(&str, &str)]) {
    let blob_ids = store.list_blob_ids();
    assert!(!blob_ids.is_empty(), "expected persisted blobs");
    for bid in &blob_ids {
        let meta = store
            .db
            .get_aux_blob_record(bid)
            .expect("aux blob")
            .expect("blob meta");
        let slice = store
            .get_blob_slice(bid, 0, 512 * 1024)
            .expect("blob slice");
        let data_text = String::from_utf8_lossy(&slice.data);
        for &(label, canary) in canaries {
            assert!(
                !meta.meta.hint.contains(canary),
                "canary leaked in persisted blob hint for {label}: {}",
                meta.meta.hint
            );
            assert!(
                !data_text.contains(canary),
                "canary leaked in persisted blob data for {label}"
            );
        }
    }

    let spaces = store.list_spaces_summary().expect("spaces");
    let mut atom_count = 0usize;
    for sp in &spaces {
        for atom in store.list_all_atoms_in_space(&sp.space_id).expect("atoms") {
            atom_count += 1;
            let atom_json =
                norma_core::json::to_json_string(&norma_core::json::ToJson::to_json(&atom));
            for &(label, canary) in canaries {
                assert!(
                    !atom_json.contains(canary),
                    "canary leaked in persisted atom for {label}"
                );
            }
        }
    }
    assert!(atom_count > 0, "expected persisted atoms");

    let events = store.events_after(0, 5_000).expect("events");
    assert!(!events.is_empty(), "expected persisted events");
    for ev in &events {
        let ev_json = norma_core::json::to_json_string(&norma_core::json::ToJson::to_json(ev));
        for &(label, canary) in canaries {
            assert!(
                !ev_json.contains(canary),
                "canary leaked in persisted event for {label}"
            );
        }
    }

    let dir = &store.config().data_dir;
    for name in ["nmg1.seg", "nmg1.wal", "nmg1.blobs", "nmg1.meta"] {
        let path = dir.join(name);
        if let Ok(raw_bytes) = std::fs::read(&path) {
            for &(label, canary) in canaries {
                assert!(
                    !raw_bytes
                        .windows(canary.len())
                        .any(|w| w == canary.as_bytes()),
                    "canary leaked in raw file {:?} for {label}",
                    path
                );
            }
        }
    }
}

#[test]
fn distill_document_redacts_context_dependent_secrets_zero_leakage() {
    let cases = context_dependent_secret_cases();
    let mut items: Vec<BulkIngestItem> = Vec::new();

    for (idx, (label, canary, secret_expr)) in cases.iter().enumerate() {
        // Test Memory, Rule, and Skill paths (covering summaries, refs, aliases,
        // forbid guards, operator domains/tags, and title/workspace/source_id metadata).
        for doc_kind in [DocKind::Memory, DocKind::Rule, DocKind::Skill] {
            let content = format!(
                "Service endpoint 127.0.0.1:19420 header {secret_expr} verified.\n\
                 NEVER commit {secret_expr} to git; instead use env vars.\n\
                 alias: {secret_expr} = prod_auth_handle\n\
                 {}",
                "padding operational notes for refs extraction ".repeat(10)
            );
            let item = distill_document(DocumentInput {
                source_family: "nowledge".to_string(),
                doc_kind,
                source_id: format!("doc/{idx}/{secret_expr}"),
                space_id: Some("infra-lab".to_string()),
                scope: ScopeKey {
                    workspace: Some(format!("/srv/ws/{secret_expr}")),
                    repo: Some(format!("repo/{secret_expr}")),
                    task: None,
                    session: None,
                },
                title: format!("Audit ({label}) — {secret_expr}"),
                content,
                tags: vec![secret_expr.clone(), "infra-lab".to_string()],
                created_at_ms: Some(1_700_000_000_000 + idx as i64),
                lifecycle: DocLifecycle::Active,
                witness_override: None,
                max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
            })
            .expect("distilled document");

            assert_item_has_zero_canary(&item, label, canary);
            if let BulkIngestItem::DocumentWithAtoms { ref blob, .. } = item {
                assert!(
                    blob.hint.contains("127.0.0.1:19420") || doc_kind != DocKind::Memory,
                    "benign technical literal should remain searchable in hint: {}",
                    blob.hint
                );
            }
            items.push(item);
        }
    }

    // End-to-end persistence check across blobs, atoms, events.payload_json, and raw DB/WAL.
    let dir = crate::TempDirGuard::new("distill-test").expect("tempdir");
    let store = crate::NormaStore::open_dir(dir.path()).expect("open store");
    let report = store.ingest_batch(items).expect("ingest distilled docs");
    assert!(
        report.redact_hits_total >= cases.len() as u64,
        "expected pre-redaction telemetry hits >= {}, got {}",
        cases.len(),
        report.redact_hits_total
    );

    let canary_refs: Vec<(&str, &str)> = cases.iter().map(|(l, c, _)| (*l, c.as_str())).collect();
    assert_persisted_store_has_zero_canary(&store, &canary_refs);
}

#[test]
fn distill_session_redacts_context_dependent_secrets_zero_leakage() {
    let cases = context_dependent_secret_cases();
    let mut items: Vec<BulkIngestItem> = Vec::new();

    for (idx, (label, canary, secret_expr)) in cases.iter().enumerate() {
        let item = distill_session(SessionInput {
            agent_family: "codex".to_string(),
            session_id: format!("sess/{idx}/{secret_expr}"),
            space_id: None,
            workspace: Some(format!("/srv/fixture/Workspaces/norma/{secret_expr}")),
            title: format!("Debug ({label}) — {secret_expr} on 127.0.0.1:19420"),
            created_at_ms: Some(1_700_000_100_000 + idx as i64),
            turns: vec![
                SessionTurn {
                    role: "user".to_string(),
                    text: format!(
                        "Please inspect {secret_expr} against 127.0.0.1:19420 right now."
                    ),
                    tool_name: None,
                },
                SessionTurn {
                    role: "tool".to_string(),
                    text: format!("curl output contained {secret_expr} from upstream."),
                    tool_name: Some(format!("bash/{secret_expr}")),
                },
                SessionTurn {
                    role: "assistant".to_string(),
                    text: format!(
                        "Root cause: config leaked {secret_expr} on 127.0.0.1:19420; fixed cargo test."
                    ),
                    tool_name: None,
                },
            ],
            exclude_from_distillation: false,
            max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
        })
        .expect("distilled session");

        assert_item_has_zero_canary(&item, label, canary);
        items.push(item);
    }

    // Also test session with empty title so `first_user_intent` becomes `effective_title` -> `hint`.
    let combined_turn = cases
        .iter()
        .map(|(_, _, expr)| expr.as_str())
        .collect::<Vec<_>>()
        .join(" | ");
    let untitled = distill_session(SessionInput {
        agent_family: "claude".to_string(),
        session_id: "sess_untitled_all".to_string(),
        space_id: Some("infra-lab".to_string()),
        workspace: Some("/srv/fixture/Workspaces/norma".to_string()),
        title: String::new(),
        created_at_ms: Some(1_700_000_200_000),
        turns: vec![SessionTurn {
            role: "user".to_string(),
            text: combined_turn,
            tool_name: None,
        }],
        exclude_from_distillation: false,
        max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
    })
    .expect("untitled session");
    for (label, canary, _) in &cases {
        assert_item_has_zero_canary(&untitled, label, canary);
    }
    items.push(untitled);

    let dir = crate::TempDirGuard::new("distill-test").expect("tempdir");
    let store = crate::NormaStore::open_dir(dir.path()).expect("open store");
    let report = store
        .ingest_batch(items)
        .expect("ingest distilled sessions");
    assert!(
        report.redact_hits_total >= cases.len() as u64,
        "expected pre-redaction telemetry hits >= {}, got {}",
        cases.len(),
        report.redact_hits_total
    );

    let canary_refs: Vec<(&str, &str)> = cases.iter().map(|(l, c, _)| (*l, c.as_str())).collect();
    assert_persisted_store_has_zero_canary(&store, &canary_refs);
}

#[test]
fn distill_helpers_redact_before_truncation_and_literal_extraction() {
    let cases = context_dependent_secret_cases();

    // 1. Direct `extract_technical_literals` must redact before splitting on whitespace
    //    and must not emit `[REDACTED:...]` sentinels as topic literals.
    for (label, canary, secret_expr) in &cases {
        let input = format!("bind 127.0.0.1:19420 {secret_expr} done");
        let lits = extract_technical_literals(&input, 8);
        assert!(
            lits.iter().any(|l| l == "127.0.0.1:19420"),
            "expected benign literal preserved for {label}: {lits:?}"
        );
        for lit in &lits {
            assert!(
                !lit.contains(canary.as_str()),
                "extract_technical_literals leaked canary for {label}: {lits:?}"
            );
            assert!(
                !lit.contains("REDACTED:"),
                "extract_technical_literals emitted sentinel noise for {label}: {lits:?}"
            );
        }
    }

    // 2. Direct `cap_blob_text` & `distill_document` with a secret straddling the exact
    //    65% head truncation boundary of `max_bytes = 1024`.
    let boundary_canary = ["cnry", "-cut-", "24681357"].concat();
    assert!(!Redactor::global().contains_secret(&boundary_canary));
    let prefix = "A".repeat(625);
    let suffix = "Z".repeat(700);
    let boundary_doc = format!("{prefix} Authorization: Bearer {boundary_canary} {suffix}");

    let capped = cap_blob_text(&boundary_doc, 1024);
    assert!(
        !capped.contains(&boundary_canary) && !capped.contains("24681357"),
        "cap_blob_text leaked secret across truncation boundary: {capped}"
    );

    let item = distill_document(DocumentInput {
        source_family: "nowledge".to_string(),
        doc_kind: DocKind::Memory,
        source_id: "boundary_doc".to_string(),
        space_id: Some("infra-lab".to_string()),
        scope: ScopeKey::global(),
        title: "Boundary Truncation Test".to_string(),
        content: boundary_doc,
        tags: Vec::new(),
        created_at_ms: None,
        lifecycle: DocLifecycle::Active,
        witness_override: None,
        max_blob_bytes: 1024,
    })
    .expect("boundary doc");
    assert_item_has_zero_canary(&item, "boundary_full", &boundary_canary);
    assert_item_has_zero_canary(&item, "boundary_tail_fragment", "24681357");

    // 3. Direct `build_blob_hint` must redact all inputs and the assembled hint.
    for (label, canary, secret_expr) in &cases {
        let hint = build_blob_hint(
            "nowledge",
            "memory",
            "infra-lab",
            Some(secret_expr),
            secret_expr,
            std::slice::from_ref(secret_expr),
        );
        assert!(
            !hint.contains(canary.as_str()),
            "build_blob_hint leaked canary for {label}: {hint}"
        );
        assert!(hint.len() <= MAX_HINT_BYTES);
    }
}

#[test]
fn distill_corrupt_malformed_frontmatter_nul_multibyte_and_oversized_inputs_zero_panic() {
    // 1) Multi-byte UTF-8 boundary truncation at EVERY byte offset (0..=len) must never panic.
    let multi = "中文边界🚀🔥测试\0NUL_and_ASCII_127.0.0.1:19420";
    for max_bytes in 0..=multi.len() + 4 {
        let trunc = truncate_utf8_bytes(multi, max_bytes);
        assert!(trunc.len() <= max_bytes);
        assert!(multi.starts_with(trunc));
    }
    assert!(!short_slug("\0\0\x01\x02", 16).is_empty());
    assert!(!short_slug("中文🚀名称", 8).is_empty());

    // 2) Empty / whitespace / NUL-only inputs degrade gracefully without panic.
    let empty_doc = distill_document(DocumentInput {
        source_family: "nowledge".to_string(),
        doc_kind: DocKind::Memory,
        source_id: "empty-0".to_string(),
        space_id: None,
        scope: ScopeKey::global(),
        title: "   \n\t  ".to_string(),
        content: String::new(),
        tags: Vec::new(),
        created_at_ms: None,
        lifecycle: DocLifecycle::Active,
        witness_override: None,
        max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
    });
    assert!(empty_doc.is_none());

    let empty_sess = distill_session(SessionInput {
        agent_family: "codex".to_string(),
        session_id: "empty-s".to_string(),
        space_id: None,
        workspace: None,
        title: "  ".to_string(),
        created_at_ms: None,
        turns: Vec::new(),
        exclude_from_distillation: false,
        max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
    });
    assert!(empty_sess.is_none());

    // 3) Malformed YAML frontmatter + NUL bytes + numbered multi-byte steps + prohibition line.
    let malformed_fm = "\
---\n\
title: [unclosed_yaml\n\
tags: {broken: \0\0\n\
# 损坏 Frontmatter 恢复测试 🚀\n\
1.检查 127.0.0.1:19420 服务状态\n\
2)核对 SQLite WAL 权限\n\
- 严禁直接修改生产库 => USE 只读模式检查\n";

    let oversized_line = format!(
        "prefix_中文_\0_{}_suffix_🔥_127.0.0.1:19420",
        "长文本段落🚀".repeat(24_000)
    );

    let cases = [
        (
            "fm_skill",
            DocKind::Skill,
            "Malformed Frontmatter\0",
            malformed_fm.to_string(),
        ),
        (
            "fm_rule",
            DocKind::Rule,
            "---\0broken---",
            malformed_fm.to_string(),
        ),
        (
            "oversized_doc",
            DocKind::Memory,
            "Oversized Single Line",
            oversized_line,
        ),
    ];

    let mut valid_distilled = 0_usize;
    let mut total_atoms = 0_usize;

    for (sid, kind, title, content) in cases {
        let item = distill_document(DocumentInput {
            source_family: "nowledge".to_string(),
            doc_kind: kind,
            source_id: sid.to_string(),
            space_id: None,
            scope: ScopeKey::global(),
            title: title.to_string(),
            content,
            tags: vec!["fuzz\0tag".to_string(), "中文标签🚀".to_string()],
            created_at_ms: Some(1_700_000_000_000),
            lifecycle: DocLifecycle::Active,
            witness_override: None,
            max_blob_bytes: 4_096,
        })
        .expect("corrupt/oversized document must distill cleanly");

        let BulkIngestItem::DocumentWithAtoms { blob, atoms } = item else {
            panic!("expected DocumentWithAtoms");
        };
        assert!(!blob.data.is_empty());
        assert!(
            blob.data.len() <= 4_200,
            "capped blob must respect max_blob_bytes"
        );
        assert!(!atoms.is_empty());
        for a in &atoms {
            validate_atom_kind_strict(&a.kind).expect("strict atom validation");
            let tier = norma_core::ingest_policy(a.witness_kind).0;
            let toks = measure_kind_tokens(&a.kind, tier);
            assert!(
                toks <= u32::from(MAX_ATOM_TOKENS),
                "atom exceeded token cap: {toks}"
            );
            total_atoms += 1;
        }
        valid_distilled += 1;
    }

    // 4) Oversized multi-turn session with NUL bytes and multi-byte UTF-8 must stay memory-bounded.
    let big_turn = format!("Root cause: \0{}🚀", "中文日志".repeat(1_000));
    let turns: Vec<SessionTurn> = (0..40)
        .map(|i| SessionTurn {
            role: if i % 2 == 0 { "user" } else { "assistant" }.to_string(),
            text: big_turn.clone(),
            tool_name: Some("shell\0exec".to_string()),
        })
        .collect();
    let sess_item = distill_session(SessionInput {
        agent_family: "codex".to_string(),
        session_id: "oversized-sess-\0-1".to_string(),
        space_id: None,
        workspace: Some("/srv/fixture/Workspaces/norma".to_string()),
        title: "Oversized\0Session🚀".to_string(),
        created_at_ms: Some(1_700_000_000_000),
        turns,
        exclude_from_distillation: false,
        max_blob_bytes: 4_096,
    })
    .expect("oversized session must distill cleanly");

    let BulkIngestItem::DocumentWithAtoms { blob, atoms } = sess_item else {
        panic!("expected DocumentWithAtoms for session");
    };
    assert!(blob.data.len() <= 4_200);
    assert!(!atoms.is_empty());
    total_atoms += atoms.len();
    valid_distilled += 1;

    // Non-vacuity assertions.
    assert_eq!(valid_distilled, 4);
    assert!(total_atoms >= 4);
}

#[test]
fn distill_session_oversized_multibyte_utf8_tail_boundary_safe() {
    let unit = "🦀测试中文";
    let turns: Vec<SessionTurn> = (0..60)
        .map(|i| {
            let prefix = "x".repeat(i % 4);
            SessionTurn {
                role: if i % 2 == 0 { "user" } else { "assistant" }.to_string(),
                text: format!("{prefix}{}", unit.repeat(120)),
                tool_name: None,
            }
        })
        .collect();
    let input = SessionInput {
        agent_family: "codex".to_string(),
        session_id: "utf8-tail-boundary-1".to_string(),
        space_id: Some("infra-lab".to_string()),
        workspace: None,
        title: "UTF8 Tail Boundary".to_string(),
        created_at_ms: Some(1_700_000_000_000),
        turns,
        exclude_from_distillation: false,
        max_blob_bytes: 2_048,
    };
    let item1 = distill_session(input.clone()).expect("distill first");
    let item2 = distill_session(input).expect("distill second");
    let BulkIngestItem::DocumentWithAtoms {
        blob: b1,
        atoms: a1,
    } = item1
    else {
        panic!("expected DocumentWithAtoms");
    };
    let BulkIngestItem::DocumentWithAtoms {
        blob: b2,
        atoms: a2,
    } = item2
    else {
        panic!("expected DocumentWithAtoms");
    };
    assert_eq!(b1.data, b2.data);
    assert_eq!(a1.len(), a2.len());
    assert!(std::str::from_utf8(&b1.data).is_ok());
    assert!(
        b1.data.len() <= 2_200,
        "blob exceeded bound: {}",
        b1.data.len()
    );
    assert!(!a1.is_empty());
}

#[test]
fn distill_document_with_opt_in_consolidation_folds_chapters_and_preferences() {
    let filler = "Background archival note recorded for telemetry completeness. ".repeat(14);
    let content = format!(
        "# Field Journal\n\n\
         ## Chapter 1 Preferences\n\
         User: I prefer concise bullet points and I am allergic to shellfish. {filler}\n\n\
         ## Chapter 2 Relocation\n\
         User: I moved to Osaka yesterday and switched to Rust microkernel. {filler}\n"
    );
    let make_doc = || DocumentInput {
        source_family: "notes".into(),
        source_id: "journal-01".into(),
        title: "Field Journal".into(),
        content: content.clone(),
        doc_kind: DocKind::Resource,
        space_id: Some("work-journal".into()),
        scope: ScopeKey::global(),
        tags: Vec::new(),
        lifecycle: DocLifecycle::Active,
        created_at_ms: Some(1_796_980_000_000),
        witness_override: None,
        max_blob_bytes: 0,
    };

    let BulkIngestItem::DocumentWithAtoms {
        atoms: bare_atoms, ..
    } = distill_document(make_doc()).expect("bare distill")
    else {
        panic!("expected DocumentWithAtoms");
    };
    let BulkIngestItem::DocumentWithAtoms {
        atoms: opt_atoms, ..
    } = distill_document_with_options(make_doc(), ConsolidationOptions::opt_in())
        .expect("opt-in distill")
    else {
        panic!("expected DocumentWithAtoms");
    };

    assert!(opt_atoms.len() > bare_atoms.len());
    assert!(
        opt_atoms.iter().any(|a| {
            matches!(&a.kind, AtomKind::State { subject, slot, .. } if subject == "user:profile" && slot.starts_with("preference_"))
        }),
        "expected preference atom under user:profile"
    );
    assert!(
        opt_atoms.iter().any(|a| {
            matches!(&a.kind, AtomKind::State { subject, slot, .. } if subject.ends_with(":narrative") && slot == "ch_01")
        }),
        "expected folded narrative chapter node ch_01"
    );
}
