use crate::harness::DeterministicRng;

pub(super) fn build_benign_corpus(rng: &mut DeterministicRng) -> Vec<String> {
    let mut benign = Vec::with_capacity(50);

    for _ in 0..5 {
        benign.push(format!("commit=git:{}", rng.hex(40)));
    }

    for _ in 0..5 {
        benign.push(format!("digest=sha256:{}", rng.hex(64)));
    }

    for i in 0..5 {
        if i % 2 == 0 {
            benign.push(format!("hash=blake3:{}", rng.hex(64)));
        } else {
            benign.push(format!("blob=@blob:b3:{}", rng.hex(16)));
        }
    }

    for _ in 0..5 {
        benign.push(format!("id={}", norma_core::id::mint_ulid()));
    }

    let uuids = [
        "550e8400-e29b-41d4-a716-446655440000",
        "6ba7b810-9dad-11d1-80b4-00c04fd430c8",
        "f47ac10b-58cc-4372-a567-0e02b2c3d479",
        "123e4567-e89b-12d3-a456-426614174000",
        "9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d",
    ];
    for u in uuids {
        benign.push(format!("trace_uuid={u}"));
    }

    benign.push("etag=v1:deadbeef".to_string());
    benign.push("etag=v42:a1b2c3d4".to_string());
    benign.push("etag=v109:00ff11ee".to_string());

    let paths = [
        "/opt/workspace/norma/crates/norma-core/src/redact.rs",
        "/usr/local/bin/norma",
        "./target/release/norma",
        "../docs/ARCHITECTURE.md",
        "crates/norma-store/src/ops.rs",
        "crates/norma-server/src/http.rs",
        "~/.local/share/norma/norma.db",
    ];
    for p in paths {
        benign.push(format!("path={p}"));
    }

    let rust_items = [
        "norma_core::redact::Redactor::global()",
        "CompiledContextPrefixHashCache",
        "MAX_COMPILE_CONTEXT_BUDGET_TOKENS",
        "find_high_entropy_spans_linear_scan",
        "std::sync::atomic::AtomicUsize::fetch_add",
        "fn compile_context(input: &CompileInput) -> Result<CompiledContext, CoreError>",
        "let mode = RedactMode::Redact; // strict-zero-leak",
    ];
    for r in rust_items {
        benign.push(r.to_string());
    }

    let sql_items = [
        "SELECT row_id FROM atoms WHERE status IN ('active', 'contested')",
        "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;",
        "CREATE INDEX idx_atoms_active_slot ON atoms(space_id, slot_key)",
        "DELETE FROM atoms_fts WHERE rowid = ?1",
    ];
    for s in sql_items {
        benign.push(s.to_string());
    }

    benign.push("author=noreply@example.com".to_string());
    benign.push("bot=no-reply@sensors.test".to_string());
    benign.push("docs=maintainer@example.org".to_string());
    benign.push("ts_ms=1700000000123".to_string());

    benign
}
