use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};
use norma_store::{AssertRequest, CompileRequest, NormaStore};

pub(super) struct BaselineSnapshot {
    pub(super) epoch: u32,
    pub(super) prefix_hash: Arc<String>,
    pub(super) prefix_block: Arc<String>,
}

#[derive(Default)]
struct Counters([AtomicUsize; 8]);
const BG_W: usize = 0;
const BG_E: usize = 1;
const DRIFT: usize = 2;
const BUMPS: usize = 3;
const SC_ATT: usize = 4;
const SC_HIT: usize = 5;
const SESS_E: usize = 6;
const SESS_OV: usize = 7;

impl Counters {
    fn inc(&self, idx: usize) {
        if let Some(c) = self.0.get(idx) {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }
    fn get(&self, idx: usize) -> usize {
        self.0.get(idx).map_or(0, |c| c.load(Ordering::Relaxed))
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct ConcurrentSummary {
    pub(super) num_sessions: usize,
    pub(super) turns_per_session: usize,
    pub(super) bg_writes: usize,
    pub(super) bg_writer_errors: usize,
    pub(super) drift_count: usize,
    pub(super) spurious_epoch_bumps: usize,
    pub(super) sc_attempted: usize,
    pub(super) sc_hits: usize,
    pub(super) session_errors: usize,
    pub(super) session_budget_overruns: usize,
}

pub(super) fn run_concurrent_phase(
    store: &Arc<NormaStore>,
    baseline: &BaselineSnapshot,
    w_salt: String,
    num_sessions: usize,
    turns_per_session: usize,
) -> ConcurrentSummary {
    let stop_writer = Arc::new(AtomicBool::new(false));
    let ctr = Arc::new(Counters::default());
    let writer_handle = {
        let (st, stop, c) = (
            Arc::clone(store),
            Arc::clone(&stop_writer),
            Arc::clone(&ctr),
        );
        thread::spawn(move || {
            let mut idx = 0usize;
            while !stop.load(Ordering::Relaxed) {
                let req = AssertRequest::new(
                    "infra-lab",
                    ScopeKey {
                        workspace: Some("ws-bg".to_string()),
                        repo: None,
                        task: Some(format!("bg-task-{}", idx % 8)),
                        session: None,
                    },
                    AtomKind::State {
                        subject: format!("bg:g17_{w_salt}_{}", idx % 32),
                        slot: "heartbeat".to_string(),
                        cardinality: Cardinality::Single,
                        value: AtomValue::Literal(format!("tick_{idx}_{w_salt}")),
                    },
                    WitnessKind::ToolReceipt,
                );
                c.inc(if st.assert_atom(req).is_ok() {
                    BG_W
                } else {
                    BG_E
                });
                idx += 1;
                thread::sleep(Duration::from_millis(2));
            }
        })
    };
    let mut handles = Vec::with_capacity(num_sessions);
    for s in 0..num_sessions {
        let (st, bh, bb, c) = (
            Arc::clone(store),
            Arc::clone(&baseline.prefix_hash),
            Arc::clone(&baseline.prefix_block),
            Arc::clone(&ctr),
        );
        let epoch = baseline.epoch;
        handles.push(thread::spawn(move || {
            let mut prev_frame_id: Option<String> = None;
            for t in 0..turns_per_session {
                let use_sc = t % 2 == 1;
                let mut creq = CompileRequest::new("infra-lab");
                creq.session_id = format!("g17_sess_{s:02}");
                creq.query = format!("Norma内核 turn_{s}_{t} 127.0.0.1:19420");
                creq.active_symbols = vec![format!("svc:sym_{s}_{t}")];
                creq.budget_tokens = 1_500;
                creq.prev_frame_id = prev_frame_id.clone();
                if use_sc {
                    creq.known_prefix_hash = Some((*bh).clone());
                    c.inc(SC_ATT);
                }
                match st.compile(creq) {
                    Ok(resp) => {
                        prev_frame_id = Some(resp.frame_id);
                        if resp.tokens_used > resp.tokens_budget {
                            c.inc(SESS_OV);
                        }
                        if resp.epoch_num != epoch {
                            c.inc(BUMPS);
                        }
                        if resp.prefix_hash != *bh {
                            c.inc(DRIFT);
                        }
                        if use_sc {
                            c.inc(if resp.prefix_unchanged { SC_HIT } else { DRIFT });
                        } else if resp.prefix_block != *bb {
                            c.inc(DRIFT);
                        }
                    }
                    Err(_) => c.inc(SESS_E),
                }
            }
        }));
    }
    for h in handles {
        if h.join().is_err() {
            ctr.inc(SESS_E);
        }
    }
    let wait_start = Instant::now();
    while ctr.get(BG_W) == 0 && wait_start.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(5));
    }
    stop_writer.store(true, Ordering::Relaxed);
    if writer_handle.join().is_err() {
        ctr.inc(BG_E);
    }
    ConcurrentSummary {
        num_sessions,
        turns_per_session,
        bg_writes: ctr.get(BG_W),
        bg_writer_errors: ctr.get(BG_E),
        drift_count: ctr.get(DRIFT),
        spurious_epoch_bumps: ctr.get(BUMPS),
        sc_attempted: ctr.get(SC_ATT),
        sc_hits: ctr.get(SC_HIT),
        session_errors: ctr.get(SESS_E),
        session_budget_overruns: ctr.get(SESS_OV),
    }
}
