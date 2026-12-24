use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, CompactStep, GuardPolarity, ScopeKey, WitnessKind,
};
use norma_store::bulk::{BulkAtomInput, BulkIngestItem};
use norma_store::{
    AssertRequest, CompileRequest, DerefRequest, DurabilityMode, NormaStore, PutBlobRequest,
    RecallRequest, StoreConfig, ensure_dir_0700,
};

use crate::cli::BenchArgs;
use crate::error::CliError;

pub const DEFAULT_SCALING_THREADS: [usize; 5] = [1, 4, 8, 16, 32];
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) struct IsolatedTempDir(PathBuf);
impl IsolatedTempDir {
    pub(crate) fn create(prefix: &str) -> Result<Self, CliError> {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!("{prefix}-{}-{ns}-{seq}", std::process::id()));
        ensure_dir_0700(&path)?;
        Ok(Self(path))
    }
    #[must_use]
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for IsolatedTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

macro_rules! pub_struct {
    ($name:ident { $($f:ident : $t:ty),* $(,)? }) => {
        #[derive(Clone, Debug)]
        pub struct $name { $(pub $f: $t,)* }
        impl norma_core::ToJson for $name {
            fn to_json(&self) -> norma_core::JsonValue {
                let mut m = std::collections::BTreeMap::new();
                $(m.insert(stringify!($f).into(), norma_core::ToJson::to_json(&self.$f));)*
                norma_core::JsonValue::Object(m)
            }
        }
    };
}
pub_struct! { PhaseStats {
    iterations: usize, total_ms: f64, p50_ms: f64, p95_ms: f64, p99_ms: f64, max_ms: f64,
    p50_us: f64, p95_us: f64, p99_us: f64, max_us: f64, ops_per_sec: f64,
}}
pub_struct! { ThreadScalingPoint { threads: usize, recall: PhaseStats, compile: PhaseStats } }
pub_struct! { BenchReport {
    records_requested: usize, edges_requested: usize, concurrency: usize, iterations: usize,
    seeded_atoms: usize, seeded_edges: usize, seed_ms: f64, cold_open_ms: f64,
    recall: PhaseStats, compile: PhaseStats, deref: PhaseStats, assert: PhaseStats,
    scaling: Vec<ThreadScalingPoint>, vm_rss_kib: Option<u64>, vm_hwm_kib: Option<u64>,
}}

fn scope_ws(ws: usize, repo: Option<String>) -> ScopeKey {
    ScopeKey {
        workspace: Some(format!("ws-{ws}")),
        repo,
        task: None,
        session: None,
    }
}
fn state_atom(subject: String, slot: &str, value: AtomValue) -> AtomKind {
    AtomKind::State {
        subject,
        slot: slot.into(),
        cardinality: Cardinality::Single,
        value,
    }
}
fn bench_val(idx: usize, n: usize, extra: usize) -> AtomValue {
    let sym = |k: usize| {
        let d = (idx + k) % n.max(1);
        AtomValue::Sym(if d != idx && k < n {
            format!("svc:n{d:05}")
        } else if extra == 1 {
            "dep:root".into()
        } else {
            format!("dep:e{k:02}")
        })
    };
    match extra {
        0 => AtomValue::Int(i64::try_from(idx).unwrap_or(0)),
        1 => sym(1),
        k => AtomValue::Tuple((1..=k).map(sym).collect()),
    }
}

fn seed_corpus(
    store: &NormaStore,
    space: &str,
    args: &BenchArgs,
) -> Result<(usize, usize, Vec<String>, String), CliError> {
    let blob_id = store
        .put_blob(PutBlobRequest {
            space_id: space.into(),
            kind: BlobKind::DiagnosticLog,
            hint: "bench_artifact".into(),
            data: b"norma benchmark diagnostic artifact payload for bounded deref slicing".to_vec(),
            actor_harness: "bench".into(),
            actor_agent: "seeder".into(),
            session_id: "seed".into(),
            now_ms: None,
        })?
        .blob_id;

    let (mut batch, mut sample_ids) = (
        Vec::with_capacity(args.records),
        Vec::with_capacity(args.records.min(256)),
    );
    let mut add = |sc: ScopeKey, k: AtomKind, w: WitnessKind, cid: Option<String>, blob: bool| {
        let mut item = BulkAtomInput::new(space, sc, k, w);
        if blob {
            item.deref_blobs.push(blob_id.clone());
        }
        if let Some(id) = cid {
            item.custom_atom_id = Some(id.clone());
            sample_ids.push(id);
        }
        batch.push(BulkIngestItem::Atom(Box::new(item)));
    };
    add(
        ScopeKey::global(),
        AtomKind::Guard {
            target: "svc:bench".into(),
            polarity: GuardPolarity::Require,
            rule: "loopback_only".into(),
            redirect: None,
            hard_pin: true,
        },
        WitnessKind::PrincipalDirective,
        Some("bench_guard_0".into()),
        false,
    );
    let (mut edges, special) = (1usize, if args.records >= 2 { 2 } else { 1 });
    if special == 2 {
        add(
            scope_ws(0, None),
            AtomKind::Operator {
                domain: "db:sqlite".into(),
                match_terms: vec!["SQLITE_BUSY".into(), "wal".into()],
                steps: vec![CompactStep {
                    cmd: "PRAGMA journal_mode=WAL".into(),
                    expect: Some("wal".into()),
                }],
                postcondition: "wal_active".into(),
            },
            WitnessKind::ToolReceipt,
            Some("bench_op_0".into()),
            false,
        );
        edges += 1;
    }

    let state_n = args.records.saturating_sub(special);
    let rem = args.edges.saturating_sub(edges);
    let base = rem.checked_div(state_n).map_or(1, |q| q.clamp(1, 12));
    let cutoff = if rem >= state_n {
        rem.checked_rem(state_n).unwrap_or(0)
    } else {
        0
    };
    for idx in 0..state_n {
        let extra = (if idx < cutoff {
            (base + 1).min(12)
        } else {
            base
        })
        .saturating_sub(1);
        edges += 1 + extra;
        add(
            scope_ws(idx % 4, Some(format!("repo-{}", idx % 16))),
            state_atom(
                format!("svc:n{idx:05}"),
                "endpoint",
                bench_val(idx, state_n, extra),
            ),
            WitnessKind::ToolReceipt,
            (special + idx < 256).then(|| format!("bench_atom_{idx:08}")),
            idx % 250 == 0,
        );
    }
    let atoms =
        usize::try_from(store.ingest_batch_chunked(batch, 10_000)?.atoms_inserted).unwrap_or(0);
    Ok((atoms, edges, sample_ids, blob_id))
}

pub fn run_bench(args: &BenchArgs, durability: DurabilityMode) -> Result<BenchReport, CliError> {
    for (f, v) in [
        ("--records", args.records),
        ("--concurrency", args.concurrency),
        ("--iterations", args.iterations),
    ] {
        if v == 0 {
            return Err(CliError::InvalidArgument(format!("{f} must be >= 1")));
        }
    }
    let raw_t = if args.threads.is_empty() {
        DEFAULT_SCALING_THREADS.as_slice()
    } else {
        &args.threads
    };
    let mut threads_vec = Vec::new();
    for &t in raw_t {
        if t == 0 {
            return Err(CliError::InvalidArgument(
                "--threads entries must be >= 1".into(),
            ));
        }
        if !threads_vec.contains(&t) {
            threads_vec.push(t);
        }
    }

    let tmp_dir = IsolatedTempDir::create("norma-bench")?;
    let cfg = StoreConfig::new(tmp_dir.path())
        .with_durability(durability)
        .with_read_pool_size(args.concurrency.clamp(2, 32));
    let space = "bench-space";
    let t0 = Instant::now();
    let (seeded_atoms, seeded_edges, sample_ids, blob_id) =
        seed_corpus(&NormaStore::open(cfg.clone())?, space, args)?;
    let seed_ms = t0.elapsed().as_secs_f64() * 1_000.0;
    let t1 = Instant::now();
    let store = Arc::new(NormaStore::open(cfg)?);
    let cold_open_ms = t1.elapsed().as_secs_f64() * 1_000.0;
    let mod_base = args.records.saturating_sub(2).max(1);

    let q_parts = |i: usize| {
        let n = i % mod_base;
        let q = if i.is_multiple_of(3) {
            "SQLITE_BUSY wal endpoint".into()
        } else {
            format!("svc:n{n:05} endpoint")
        };
        (
            scope_ws(n % 4, Some(format!("repo-{}", n % 16))),
            q,
            vec![format!("svc:n{n:05}")],
        )
    };
    let recall_op = |i: usize| {
        let (sc, q, syms) = q_parts(i);
        let mut req = RecallRequest::new(space, q);
        (req.target_scope, req.active_symbols, req.limit) = (sc, syms, 10);
        store.recall(&req).map(|_| ())
    };
    let compile_op = |threads: usize| {
        let s = Arc::clone(&store);
        move |i: usize| {
            let (sc, q, syms) = q_parts(i);
            let mut req = CompileRequest::new(space);
            req.session_id = format!("bench-s-{}", i % threads.max(1));
            (
                req.target_scope,
                req.active_symbols,
                req.query,
                req.budget_tokens,
            ) = (sc, syms, q, 1_500);
            s.compile(req).map(|_| ())
        }
    };
    recall_op(0)?;
    compile_op(1)(0)?;

    let (c, iters) = (args.concurrency, args.iterations);
    let (recall, compile) = (
        run_phase(c, iters, recall_op)?,
        run_phase(c, iters, compile_op(c))?,
    );
    let scaling = threads_vec
        .iter()
        .map(|&t| {
            let n = iters.max(t.saturating_mul(8));
            Ok(ThreadScalingPoint {
                threads: t,
                recall: run_phase(t, n, recall_op)?,
                compile: run_phase(t, n, compile_op(t))?,
            })
        })
        .collect::<Result<Vec<_>, CliError>>()?;
    let deref = run_phase(c, iters, |i| {
        store
            .deref(DerefRequest {
                space_id: Some(space.into()),
                atom_ids: vec![sample_ids[i % sample_ids.len()].clone()],
                blob_ids: if i % 4 == 0 {
                    vec![blob_id.clone()]
                } else {
                    Vec::new()
                },
                byte_limit: 512,
                ..DerefRequest::default()
            })
            .map(|_| ())
    })?;
    let assert = run_phase(c, iters, |i| {
        let k = state_atom(
            format!("bench:w{i:06}"),
            "status",
            AtomValue::Int(i64::try_from(i).unwrap_or(0)),
        );
        store
            .assert_atom(AssertRequest::new(
                space,
                scope_ws(i % 4, Some("bench-write".into())),
                k,
                WitnessKind::ToolReceipt,
            ))
            .map(|_| ())
    })?;

    Ok(BenchReport {
        records_requested: args.records,
        edges_requested: args.edges,
        concurrency: c,
        iterations: iters,
        seeded_atoms,
        seeded_edges,
        seed_ms,
        cold_open_ms,
        recall,
        compile,
        deref,
        assert,
        scaling,
        vm_rss_kib: read_vm_rss_kib(),
        vm_hwm_kib: read_proc_kib("VmHWM:"),
    })
}

fn run_phase<F: Fn(usize) -> Result<(), norma_store::StoreError> + Sync>(
    c: usize,
    total: usize,
    op: F,
) -> Result<PhaseStats, CliError> {
    let barrier = Barrier::new(c + 1);
    let (base, rem) = (total / c, total % c);
    let (res_list, secs) = std::thread::scope(|scope| {
        let mut cur = 0usize;
        let handles: Vec<_> = (0..c)
            .map(|tid| {
                let len = base + usize::from(tid < rem);
                let range = cur..cur + len;
                cur += len;
                let (b, f) = (&barrier, &op);
                scope.spawn(move || {
                    let mut out = Vec::with_capacity(len);
                    b.wait();
                    for idx in range {
                        let t0 = Instant::now();
                        f(idx)?;
                        out.push(u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX));
                    }
                    Ok::<_, norma_store::StoreError>(out)
                })
            })
            .collect();
        barrier.wait();
        let t0 = Instant::now();
        let res: Vec<_> = handles
            .into_iter()
            .map(|h| {
                h.join().unwrap_or_else(|_| {
                    Err(norma_store::StoreError::IntegrityFailed(
                        "benchmark worker thread panicked".into(),
                    ))
                })
            })
            .collect();
        (res, t0.elapsed().as_secs_f64())
    });
    let mut all = Vec::with_capacity(total);
    for r in res_list {
        all.extend(r?);
    }
    Ok(compute_stats(&mut all, secs, 1_000.0))
}

#[cfg(test)]
pub(crate) fn compute_phase_stats(samples_us: &mut [u64], total_secs: f64) -> PhaseStats {
    compute_stats(samples_us, total_secs, 1.0)
}
fn compute_stats(samples: &mut [u64], secs: f64, div: f64) -> PhaseStats {
    samples.sort_unstable();
    let n = samples.len();
    let pct = |p: usize| {
        if n == 0 {
            0.0
        } else {
            let i = n
                .saturating_mul(p)
                .saturating_add(99)
                .saturating_div(100)
                .saturating_sub(1)
                .min(n - 1);
            samples[i] as f64 / div
        }
    };
    let (p50, p95, p99, max) = (
        pct(50),
        pct(95),
        pct(99),
        samples.last().copied().unwrap_or(0) as f64 / div,
    );
    PhaseStats {
        iterations: n,
        total_ms: secs * 1_000.0,
        p50_ms: p50 / 1_000.0,
        p95_ms: p95 / 1_000.0,
        p99_ms: p99 / 1_000.0,
        max_ms: max / 1_000.0,
        p50_us: p50,
        p95_us: p95,
        p99_us: p99,
        max_us: max,
        ops_per_sec: if secs > 0.0 { n as f64 / secs } else { 0.0 },
    }
}

fn read_proc_kib(prefix: &str) -> Option<u64> {
    parse_proc_kib(&fs::read_to_string("/proc/self/status").ok()?, prefix)
}
fn parse_proc_kib(text: &str, prefix: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        l.strip_prefix(prefix)?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    })
}
#[must_use]
pub fn read_vm_rss_kib() -> Option<u64> {
    read_proc_kib("VmRSS:")
}
#[cfg(test)]
pub(crate) fn parse_vm_rss_kib(status_text: &str) -> Option<u64> {
    parse_proc_kib(status_text, "VmRSS:")
}
