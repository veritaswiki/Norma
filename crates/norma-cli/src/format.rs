use norma_store::ExplainReport;

use crate::{
    bench::BenchReport,
    commands::{DoctorOutput, RecallCliOutput, UniversalImportOutput},
};

fn badge(ok: bool) -> &'static str {
    if ok { "OK" } else { "FAIL" }
}

pub(crate) fn print_recall_summary(o: &RecallCliOutput) {
    println!(
        "norma recall space={} scope={} seq={} hits={}/{} elapsed={} us",
        o.space_id,
        o.scope,
        o.snapshot_seq,
        o.hits.len(),
        o.total_candidates,
        o.elapsed_us
    );
    if o.hits.is_empty() {
        println!("  (no matching atoms)");
        return;
    }
    for (i, h) in o.hits.iter().enumerate() {
        let ch = if h.matched_channels.is_empty() {
            "-".into()
        } else {
            h.matched_channels.join(",")
        };
        println!(
            "  [{}] score={} (struct={} trig={} lex={} sem={}) channels={ch} atom={} rev={} tier={} scope={}\n      {}",
            i + 1,
            h.score_milli,
            h.struct_score_milli,
            h.trig_score_milli,
            h.lex_score_milli,
            h.sem_score_milli,
            h.atom_id,
            h.revision,
            h.tier,
            h.scope,
            h.clause
        );
        if !h.blob_refs.is_empty() {
            let det: Vec<String> = h
                .blob_refs
                .iter()
                .map(|bid| match h.blobs.iter().find(|b| b.blob_id == *bid) {
                    Some(m) => format!(
                        "@blob:{} ({}, {}B, hint={})",
                        m.blob_id, m.kind, m.byte_len, m.hint
                    ),
                    None => format!("@blob:{bid}"),
                })
                .collect();
            println!("      blob_ref: {}", det.join(", "));
        }
    }
    if let Some(ref exp) = o.explanation {
        print_explain_summary(exp);
    }
}

pub(crate) fn print_explain_summary(e: &ExplainReport) {
    println!(
        "norma explain space={} scope={} seq={} selected={} excluded={}",
        e.space_id,
        e.scope,
        e.snapshot_seq,
        e.selected.len(),
        e.excluded.len()
    );
    for sel in &e.selected {
        println!(
            "  + [{}] score={} (struct={} trig={} lex={} sem={}) recency={} conflict={} channels={} atom={} | {}",
            sel.rank,
            sel.score_milli,
            sel.struct_score_milli,
            sel.trig_score_milli,
            sel.lex_score_milli,
            sel.sem_score_milli,
            sel.recency_boost,
            sel.conflict_boost,
            sel.matched_channels.join(","),
            sel.atom_id,
            sel.clause
        );
    }
    for ex in &e.excluded {
        println!(
            "  - [{}] overlap={} atom={} ({}) | {}",
            ex.reason.as_str(),
            ex.lexical_overlap,
            ex.atom_id,
            ex.detail,
            ex.clause
        );
    }
}

pub(crate) fn print_universal_import_summary(o: &UniversalImportOutput) {
    let mode = if o.dry_run { "dry-run" } else { "live" };
    println!("norma import (mode={mode}, db={})", o.db_path.display());
    for src in &o.sources {
        let s = &src.stats;
        println!(
            "  [{}] docs={} sessions={} atoms={} (ins={} sup={} dup={}) blobs={} (dup={} bytes={}) skipped={} (dedup={} excl={}) redacted={} errors={} elapsed={} ms ({:.1} atoms/s)",
            s.source_name,
            s.docs_processed,
            s.sessions_processed,
            s.atoms_inserted + s.atoms_deduped,
            s.atoms_inserted,
            s.atoms_superseded,
            s.atoms_deduped,
            s.blobs_inserted,
            s.blobs_deduped,
            s.blob_bytes_ingested,
            s.skipped_deduped + s.skipped_excluded,
            s.skipped_deduped,
            s.skipped_excluded,
            s.redact_hits,
            s.nonfatal_errors,
            s.elapsed_ms,
            src.atoms_per_sec
        );
    }
    let d = &o.doctor;
    let h = if d.healthy { "HEALTHY" } else { "UNHEALTHY" };
    println!(
        "  TOTAL: docs={} sessions={} atoms_inserted={} atoms_superseded={} atoms_deduped={} blobs_inserted={} blobs_deduped={} blob_bytes={} skipped_deduped={} skipped_excluded={} redacted={} elapsed={} ms ({:.1} atoms/s)\n  doctor: {h} (perms={} wal={} parity={} segment={} chain={} redactor={})",
        o.total_docs,
        o.total_sessions,
        o.total_atoms_inserted,
        o.total_atoms_superseded,
        o.total_atoms_deduped,
        o.total_blobs_inserted,
        o.total_blobs_deduped,
        o.total_blob_bytes,
        o.total_skipped_deduped,
        o.total_skipped_excluded,
        o.total_redact_hits,
        o.elapsed_ms,
        o.atoms_per_sec,
        badge(d.permissions_ok),
        badge(d.wal_ok),
        badge(d.projection_parity_ok),
        badge(d.segment_integrity_ok),
        badge(d.event_chain.valid),
        badge(d.redactor_self_test_ok)
    );
    d.issues.iter().for_each(|issue| println!("    - {issue}"));
}

pub(crate) fn print_doctor_summary(o: &DoctorOutput) {
    let s = &o.storage;
    println!(
        "norma doctor: {}\n  data_dir:          {}\n  db_path:           {}",
        if o.healthy { "HEALTHY" } else { "UNHEALTHY" },
        o.data_dir.display(),
        o.db_path.display()
    );
    for (k, ok) in [
        ("permissions_0700:  ", s.permissions_ok),
        ("nmg1_wal_ok:       ", s.wal_ok),
        ("projection_parity: ", s.projection_parity_ok),
        ("segment_integrity: ", s.segment_integrity_ok),
    ] {
        println!("  {k} [{}]", badge(ok));
    }
    println!(
        "  event_hash_chain:  [{}] (events={}, head_seq={})\n  redactor_selftest: [{}]\n  uds_probe ({}): {} ({})",
        badge(s.event_chain.valid),
        s.event_chain.event_count,
        s.event_chain.head_seq,
        badge(s.redactor_self_test_ok),
        o.uds_probe.socket_path,
        o.uds_probe.status,
        o.uds_probe.detail.as_deref().unwrap_or("")
    );
    if !s.issues.is_empty() {
        println!("  issues:");
        s.issues.iter().for_each(|issue| println!("    - {issue}"));
    }
    if let Some(ref wl) = o.workspace_lint {
        println!(
            "  workspace_lint ({}): [{}] md_files={} drifts={} contested_groups={} expired_leases={} frontmatter_collisions={} broken_wikilinks={} secret_hits={}",
            wl.workspace_dir.display(),
            badge(wl.clean),
            wl.markdown_files_scanned,
            wl.file_anchor_drifts.len(),
            wl.unresolved_conflict_groups.len(),
            wl.expired_leases.len(),
            wl.frontmatter_collisions.len(),
            wl.broken_wikilinks.len(),
            wl.secret_pattern_hits.len()
        );
    }
}

pub(crate) fn print_bench_summary(r: &BenchReport) {
    println!(
        "norma bench (records={}, edges={}, concurrency={}, iterations={})\n  seed_ms:    {:.2} ms",
        r.seeded_atoms, r.seeded_edges, r.concurrency, r.iterations, r.seed_ms
    );
    for (n, s) in [
        ("recall:    ", &r.recall),
        ("compile:   ", &r.compile),
        ("deref:     ", &r.deref),
        ("assert:    ", &r.assert),
    ] {
        println!(
            "  {n} p50={:.1} us  p95={:.1} us  p99={:.1} us  max={:.1} us  ({:.1} QPS)",
            s.p50_us, s.p95_us, s.p99_us, s.max_us, s.ops_per_sec
        );
    }
    if !r.scaling.is_empty() {
        println!("  scaling (mem_recall / mem_compile across threads):");
        let fmt = |p50: f64, p95: f64, p99: f64, qps: f64| {
            format!("p50={p50:>6.1} us p95={p95:>6.1} us p99={p99:>6.1} us ({qps:>9.1} QPS)")
        };
        for pt in &r.scaling {
            let (rc, cp) = (&pt.recall, &pt.compile);
            println!(
                "    T={:>2}  recall: {} | compile: {}",
                pt.threads,
                fmt(rc.p50_us, rc.p95_us, rc.p99_us, rc.ops_per_sec),
                fmt(cp.p50_us, cp.p95_us, cp.p99_us, cp.ops_per_sec)
            );
        }
    }
    match r.vm_rss_kib {
        Some(k) => println!("  vm_rss:     {k} KiB ({:.2} MiB)", k as f64 / 1024.0),
        None => println!("  vm_rss:     unavailable"),
    }
}
