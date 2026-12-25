use std::process::Command;

use norma_core::{AtomKind, GuardPolarity, ScopeKey, WitnessKind};
use norma_store::{AssertRequest, CompileRequest, NormaStore, StoreConfig, TempDirGuard};

#[test]
fn two_process_guard_supersede_and_checkpoint_invalidates_frozen_prefix_cache() {
    let dir = TempDirGuard::new("xproc_prefix_inval").expect("tempdir");
    let space = "xproc_prefix";

    // Process A: long-lived store handle (simulating MCP server)
    let store_a = NormaStore::open(StoreConfig::new(dir.path())).expect("open store A");
    let mut g1_req = AssertRequest::new(
        space,
        ScopeKey::global(),
        AtomKind::Guard {
            target: "git-push".into(),
            polarity: GuardPolarity::Forbid,
            rule: "never force push main v1".into(),
            redirect: Some("open a pull request".into()),
            hard_pin: true,
        },
        WitnessKind::PrincipalDirective,
    );
    g1_req.evidence_ref = "policy:v1".into();
    let g1 = store_a.assert_atom(g1_req).expect("assert guard v1");
    let g1_id = g1.atom.atom_id;

    // Warm Process A's StoreRuntimeCache prefix_cache
    let mut c1_req = CompileRequest::new(space);
    c1_req.query = "git push main".into();
    let r1 = store_a.compile(c1_req).expect("compile 1");
    assert!(
        r1.prefix_block.contains("never force push main v1"),
        "expected v1 guard in FROZEN_PREFIX: {}",
        r1.prefix_block
    );
    assert!(!r1.prefix_hash.is_empty());

    // Confirm cached prefix short-circuiting works while unchanged
    let mut c1_cached_req = CompileRequest::new(space);
    c1_cached_req.query = "git push main".into();
    c1_cached_req.known_prefix_hash = Some(r1.prefix_hash.clone());
    c1_cached_req.prev_frame_id = Some(r1.frame_id.clone());
    let r1_cached = store_a.compile(c1_cached_req).expect("compile 1 cached");
    assert!(
        r1_cached.prefix_unchanged,
        "expected prefix_unchanged=true before external mutation"
    );

    // Process B (separate OS process via norma CLI): supersede guard v1 with v2, then compact/checkpoint
    let norma_bin = env!("CARGO_BIN_EXE_norma");
    let assert_out = Command::new(norma_bin)
        .args([
            "--data-dir",
            dir.path().to_str().expect("utf8 path"),
            "assert",
            "--space",
            space,
            "--kind",
            "guard",
            "--target",
            "git-push",
            "--polarity",
            "forbid",
            "--rule",
            "always require signed commits v2",
            "--redirect",
            "sign commits with gpg",
            "--hard-pin",
            "--witness",
            "principal_directive",
            "--evidence-ref",
            "policy:v2",
            "--supersedes-id",
            &g1_id,
            "--json",
        ])
        .output()
        .expect("spawn child norma assert");
    assert!(
        assert_out.status.success(),
        "child norma assert failed: stdout={} stderr={}",
        String::from_utf8_lossy(&assert_out.stdout),
        String::from_utf8_lossy(&assert_out.stderr)
    );

    let compact_out = Command::new(norma_bin)
        .args([
            "--data-dir",
            dir.path().to_str().expect("utf8 path"),
            "compact",
            "--json",
        ])
        .output()
        .expect("spawn child norma compact");
    assert!(
        compact_out.status.success(),
        "child norma compact failed: stdout={} stderr={}",
        String::from_utf8_lossy(&compact_out.stdout),
        String::from_utf8_lossy(&compact_out.stderr)
    );

    // Process A compiles again with old known_prefix_hash — MUST invalidate cache immediately
    let mut c2_req = CompileRequest::new(space);
    c2_req.query = "git push main".into();
    c2_req.known_prefix_hash = Some(r1.prefix_hash.clone());
    c2_req.prev_frame_id = Some(r1.frame_id.clone());
    let r2 = store_a.compile(c2_req).expect("compile 2 after xproc");
    assert!(
        !r2.prefix_unchanged,
        "expected prefix_unchanged=false after child process superseded hard_pin guard"
    );
    assert_ne!(
        r2.prefix_hash, r1.prefix_hash,
        "expected updated prefix_hash after guard supersession"
    );
    assert!(
        r2.prefix_block.contains("always require signed commits v2"),
        "expected v2 guard in FROZEN_PREFIX, got: {}",
        r2.prefix_block
    );
    assert!(
        !r2.prefix_block.contains("never force push main v1"),
        "superseded v1 guard must not remain in FROZEN_PREFIX: {}",
        r2.prefix_block
    );

    // Round 2: Process B adds a third hard_pin guard WITHOUT compacting (WAL-only xproc reload)
    let assert_v3 = Command::new(norma_bin)
        .args([
            "--data-dir",
            dir.path().to_str().expect("utf8 path"),
            "assert",
            "--space",
            space,
            "--kind",
            "guard",
            "--target",
            "ci-release",
            "--polarity",
            "require",
            "--rule",
            "run verify-norma tier l2 before tag v3",
            "--hard-pin",
            "--witness",
            "principal_directive",
            "--evidence-ref",
            "policy:v3",
            "--json",
        ])
        .output()
        .expect("spawn child norma assert v3");
    assert!(
        assert_v3.status.success(),
        "child norma assert v3 failed: stdout={} stderr={}",
        String::from_utf8_lossy(&assert_v3.stdout),
        String::from_utf8_lossy(&assert_v3.stderr)
    );

    let mut c3_req = CompileRequest::new(space);
    c3_req.query = "ci release verify".into();
    c3_req.known_prefix_hash = Some(r2.prefix_hash.clone());
    let r3 = store_a.compile(c3_req).expect("compile 3 after WAL xproc");
    assert!(
        !r3.prefix_unchanged,
        "expected prefix_unchanged=false after WAL-only child mutation"
    );
    assert_ne!(r3.prefix_hash, r2.prefix_hash);
    assert!(
        r3.prefix_block
            .contains("run verify-norma tier l2 before tag v3"),
        "expected v3 guard in FROZEN_PREFIX, got: {}",
        r3.prefix_block
    );
}
