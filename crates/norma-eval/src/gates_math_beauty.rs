use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::hint::black_box;
use std::io::Write;
use std::mem::{align_of, size_of};
use std::time::Instant;

use norma_core::json::JsonValue;
use norma_engine::fs_perm::check_permissions;
use norma_engine::graph_recall::HUB_DEGREE_LIMIT;
use norma_engine::segment::{Nmg1SegmentFile, Nmg1SegmentReader, Nmg1SegmentWriter};
use norma_engine::{
    BMP_BLOCK_SIZE, BlobPack, BmpQueryContext, BmpScratch, DoubleCsrHypergraph, EDGE_FLAG_LIVE,
    EDGE_FLAG_TOMBSTONED, EngineError, HEADER_SIZE, HyperEdgeCsr, HyperEdgeRecord, HyperedgeSpec,
    HypergraphMeta, HypergraphPprConfig, HypergraphPprScratch, MaxTimesQ16Semiring,
    PAGE_HEADER_SIZE, PAGE_SIZE, PlusTimesQ16Semiring, PostingsIndex, Q16_ONE, RestrictionMap,
    RingWal, RingWalHeader, Semiring, SymId, SymTable, TempDirGuard, WAL_RING_FILE_BYTES,
    compute_coboundary_energy, daat_bmp_top_k, daat_exhaustive_top_k,
    strongly_local_hypergraph_ppr,
};

use crate::eval_json as json;
use crate::harness::{DeterministicRng, GateOutcome, GateResult, execute_gate, read_vm_rss_kib};

const G25_SEED: u64 = 0x4E4D_4732_0000_0025;
const HOT_PATH_SEED: u64 = 0x4E4D_4732_0000_0125;
const ENTROPY_SEED: u64 = 0x4E4D_4732_0000_0225;
const BMP_SEED: u64 = 0x4E4D_4732_0000_0325;
const HOT_PATH_ITERS: usize = 20_000;
const MAX_HOT_PATH_RSS_DELTA_KIB: u64 = 64;
const EXPECTED_RECORD_ALIGN: usize = 16;
const EXPECTED_PAGE_SIZE: usize = 4096;

#[derive(Clone)]
enum MutationOp {
    Hyperedge(Vec<(String, u16)>, String, u16, bool),
    Posting(String, u32, u16),
    Blob(Vec<u8>),
}

type RawEdge = (u32, u16, u16, Vec<(u32, u16)>);
type SectionPayloads = [(&'static str, Vec<u8>); 4];

struct KernelSnapshot {
    sym: SymTable,
    hypergraph: DoubleCsrHypergraph,
    postings: PostingsIndex,
    blobs: BlobPack,
}

fn spec<'a>(rel: u32, weight_q16: u16, flags: u16, members: &'a [(u32, u16)]) -> HyperedgeSpec<'a> {
    HyperedgeSpec {
        rel,
        weight_q16,
        flags,
        scope_hash: 0,
        timestamp_ms: 0,
        members,
    }
}

pub fn run_g25() -> GateResult {
    execute_gate(
        "G25",
        "NMG2 Math/Physics Beauty Gate (Church-Rosser, Scratch-Capacity/RSS-Bound, Q16, Hypergraph PPR, Sheaf, BMP, RingWAL)",
        || execute_all_checks().map(|(metrics, summary)| GateOutcome::pass(metrics, summary)),
    )
}

fn execute_all_checks() -> Result<(JsonValue, String), String> {
    let (root_hash_hex, sections, verified_seeds) = verify_church_rosser_homomorphism()?;
    let (ns_per_op, rss_delta_kib, checksum) = verify_hot_path_scratch_and_rss()?;
    let (rec_align, page_align, rejected) = verify_alignment_and_checksums(&sections)?;
    let (blob_ratio, packed_bytes, raw_bytes) = verify_entropy_density()?;
    let (q16_ok, ppr_ok, sheaf_ok, bmp_ok, wal_ok, tmp_ok) = verify_nmg2_math_invariants()?;

    let metrics = json!({
        "root_hash": root_hash_hex,
        "church_rosser_verified_seeds": verified_seeds,
        "hot_path_ns_per_op": ns_per_op,
        "hot_path_rss_delta_kib": rss_delta_kib,
        "hot_path_check_scope": "scratch_capacity_and_vm_rss_delta_not_zero_alloc_proof",
        "hot_path_checksum": checksum,
        "blob_compression_ratio": blob_ratio,
        "total_packed_bytes": packed_bytes,
        "total_raw_bytes": raw_bytes,
        "alignment_bytes": rec_align,
        "page_alignment_bytes": page_align,
        "corrupt_sections_rejected": rejected,
        "semiring_q16_exact_ok": q16_ok,
        "hypergraph_ppr_local_ok": ppr_ok,
        "sheaf_coboundary_ok": sheaf_ok,
        "bmp_exact_equivalence_ok": bmp_ok,
        "ring_wal_256k_ok": wal_ok,
        "tempdir_guard_ok": tmp_ok,
    });

    let summary = format!(
        "G25 passed: root_hash={root_hash_hex} hot_path={ns_per_op:.1}ns/op rss_delta={rss_delta_kib}KiB (scratch-cap+rss-bound) blob_ratio={blob_ratio:.2}x packed={packed_bytes}/{raw_bytes}B align={rec_align}B/{page_align}B nmg2=ok"
    );
    Ok((metrics, summary))
}

fn build_canonical_snapshot(ops: &[MutationOp]) -> Result<KernelSnapshot, String> {
    let mut sym = SymTable::new();
    let mut raw_edges: Vec<RawEdge> = Vec::new();
    let mut postings = PostingsIndex::new();
    let mut blobs = BlobPack::new();

    for op in ops {
        match op {
            MutationOp::Hyperedge(members, rel, weight_q16, tombstone) => {
                let rel_id = sym.intern(rel).map_err(|e| e.to_string())?;
                let mut m_ids = Vec::with_capacity(members.len());
                for (name, role) in members {
                    let vid = sym.intern(name).map_err(|e| e.to_string())?;
                    m_ids.push((vid.0, *role));
                }
                let flags = if *tombstone {
                    EDGE_FLAG_TOMBSTONED
                } else {
                    EDGE_FLAG_LIVE
                };
                raw_edges.push((rel_id.0, *weight_q16, flags, m_ids));
            }
            MutationOp::Posting(term, doc_id, field_mask) => {
                let tid = sym.intern(term).map_err(|e| e.to_string())?;
                postings
                    .add_posting(tid, *doc_id, 1, *field_mask)
                    .map_err(|e| e.to_string())?;
            }
            MutationOp::Blob(payload) => {
                blobs.put(payload).map_err(|e| e.to_string())?;
            }
        }
    }

    let (canon_sym, remap) = sym.canonicalize().map_err(|e| e.to_string())?;
    let mut remapped_members = Vec::with_capacity(raw_edges.len());
    let mut remapped_meta = Vec::with_capacity(raw_edges.len());
    for (rel_old, weight_q16, flags, members) in &raw_edges {
        let rel = remap
            .get(*rel_old as usize)
            .ok_or_else(|| "remap rel".to_owned())?
            .0;
        let mut mv = Vec::with_capacity(members.len());
        for &(v_old, role) in members {
            let v_new = remap
                .get(v_old as usize)
                .ok_or_else(|| "remap v".to_owned())?
                .0;
            mv.push((v_new, role));
        }
        remapped_members.push(mv);
        remapped_meta.push((rel, *weight_q16, *flags));
    }
    let specs: Vec<HyperedgeSpec<'_>> = remapped_meta
        .iter()
        .zip(remapped_members.iter())
        .map(|(&(rel, w, f), mv)| spec(rel, w, f, mv.as_slice()))
        .collect();
    let hypergraph = DoubleCsrHypergraph::from_hyperedges(canon_sym.len(), &specs)
        .and_then(|hg| hg.canonicalize())
        .map_err(|e| e.to_string())?;
    let postings = postings.remap_terms(&remap).map_err(|e| e.to_string())?;
    Ok(KernelSnapshot {
        sym: canon_sym,
        hypergraph,
        postings,
        blobs,
    })
}

fn encode_sections(snap: &KernelSnapshot) -> Result<SectionPayloads, String> {
    let e = |err: EngineError| err.to_string();
    Ok([
        ("sym", snap.sym.encode().map_err(e)?),
        ("hypergraph", snap.hypergraph.encode().map_err(e)?),
        ("postings", snap.postings.encode().map_err(e)?),
        ("blob", snap.blobs.encode().map_err(e)?),
    ])
}

fn verify_church_rosser_homomorphism() -> Result<(String, SectionPayloads, usize), String> {
    let mut rng = DeterministicRng::new(G25_SEED);
    let node_count: u32 = 48;
    let mut ops = Vec::with_capacity(416);
    let mut base_edges: Vec<(Vec<(String, u16)>, String)> = Vec::with_capacity(88);

    for idx in 0..88usize {
        let a = (idx as u32) % node_count;
        let b = (a + 1 + rng_mod(&mut rng, u64::from(node_count - 1)) as u32) % node_count;
        let c = (b + 3) % node_count;
        let rel = format!("rel:{:02}", rng_mod(&mut rng, 8));
        let members = vec![
            (format!("node:{a:03}"), 0),
            (format!("node:{b:03}"), 1),
            (format!("node:{c:03}"), 2),
        ];
        base_edges.push((members.clone(), rel.clone()));
        ops.push(MutationOp::Hyperedge(
            members,
            rel,
            1024 + rng_mod(&mut rng, 60_000) as u16,
            false,
        ));
    }
    for dup_idx in 0..24usize {
        if let Some((members, rel)) = base_edges.get(dup_idx % base_edges.len().max(1)) {
            ops.push(MutationOp::Hyperedge(
                members.clone(),
                rel.clone(),
                2048 + rng_mod(&mut rng, 60_000) as u16,
                false,
            ));
        }
    }
    for tomb_idx in 0..16usize {
        if let Some((members, rel)) = base_edges.get((40 + tomb_idx) % base_edges.len().max(1)) {
            ops.push(MutationOp::Hyperedge(members.clone(), rel.clone(), 0, true));
        }
    }
    for doc_id in 0..64u32 {
        for slot in 0..(3usize + rng_mod(&mut rng, 4) as usize) {
            let t = (doc_id as usize * 7 + slot * 11 + rng_mod(&mut rng, 5) as usize) % 32;
            ops.push(MutationOp::Posting(
                format!("norma.term.{t:02}"),
                doc_id,
                1u16 << (slot % 4),
            ));
        }
    }
    for blob_idx in 0..32usize {
        let payload = format!(
            "{{\"kind\":\"norm.fact\",\"scope\":\"workspace.s{}\",\"id\":{blob_idx},\"subject\":\"entity.{:02}\",\"predicate\":\"verifies\",\"object\":\"invariant.{:02}\",\"seq\":{}}}",
            blob_idx % 4, blob_idx % 12, blob_idx % 8, rng.next_u64() % 10_000,
        ).into_bytes();
        ops.push(MutationOp::Blob(payload));
    }

    let snap_fwd = build_canonical_snapshot(&ops)?;
    let rev_ops: Vec<MutationOp> = ops.iter().cloned().rev().collect();
    let snap_rev = build_canonical_snapshot(&rev_ops)?;
    let mut shuf_ops = ops;
    fisher_yates_shuffle(&mut shuf_ops, &mut rng);
    let snap_shuf = build_canonical_snapshot(&shuf_ops)?;

    let (sec_fwd, sec_rev, sec_shuf) = (
        encode_sections(&snap_fwd)?,
        encode_sections(&snap_rev)?,
        encode_sections(&snap_shuf)?,
    );
    if sec_fwd != sec_rev || sec_rev != sec_shuf {
        return Err("Church-Rosser violation: canonical sections diverged".to_owned());
    }

    let (mut w_fwd, mut w_rev, mut w_shuf) = (
        Nmg1SegmentWriter::new(1),
        Nmg1SegmentWriter::new(1),
        Nmg1SegmentWriter::new(1),
    );
    for (k, v) in &sec_fwd {
        w_fwd.put_space(k, v).map_err(|e| e.to_string())?;
    }
    for (k, v) in sec_rev.iter().rev() {
        w_rev.put_space(k, v).map_err(|e| e.to_string())?;
    }
    for (k, v) in &sec_shuf {
        w_shuf.put_space(k, v).map_err(|e| e.to_string())?;
    }
    let root_fwd = w_fwd.merkle_root();
    if root_fwd != w_rev.merkle_root() || root_fwd != w_shuf.merkle_root() {
        return Err("Church-Rosser violation: merkle_root mismatch".to_owned());
    }

    let decoded_hg = DoubleCsrHypergraph::decode(&sec_fwd[1].1).map_err(|e| e.to_string())?;
    if decoded_hg != snap_fwd.hypergraph {
        return Err("DoubleCsrHypergraph roundtrip mismatch".to_owned());
    }

    let num_nodes = snap_fwd.hypergraph.num_vertices();
    let mut scratch = HypergraphPprScratch::with_capacity(num_nodes);
    let (mut out_f, mut out_r, mut out_s, mut out_d) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let cfg = HypergraphPprConfig::default();
    let seed_names = [
        "node:000", "node:003", "node:007", "node:011", "node:017", "node:023", "node:031",
        "node:041",
    ];
    let mut non_empty = 0usize;
    for seed_name in seed_names {
        let Some(sym) = snap_fwd.sym.get_id(seed_name) else {
            continue;
        };
        let s = [(sym.0, Q16_ONE)];
        strongly_local_hypergraph_ppr(&snap_fwd.hypergraph, &s, &cfg, &mut scratch, &mut out_f)
            .map_err(|e| e.to_string())?;
        strongly_local_hypergraph_ppr(&snap_rev.hypergraph, &s, &cfg, &mut scratch, &mut out_r)
            .map_err(|e| e.to_string())?;
        strongly_local_hypergraph_ppr(&snap_shuf.hypergraph, &s, &cfg, &mut scratch, &mut out_s)
            .map_err(|e| e.to_string())?;
        strongly_local_hypergraph_ppr(&decoded_hg, &s, &cfg, &mut scratch, &mut out_d)
            .map_err(|e| e.to_string())?;
        if out_f != out_r || out_r != out_s || out_f != out_d {
            return Err(format!("recall homomorphism violation for {seed_name}"));
        }
        if out_f.len() > 1 {
            non_empty += 1;
        }
    }
    if non_empty == 0 {
        return Err("recall homomorphism check was vacuous".to_owned());
    }
    Ok((encode_hex(&root_fwd), sec_fwd, seed_names.len()))
}

pub(crate) fn compute_rss_delta_kib(b: Option<u64>, a: Option<u64>) -> Result<u64, String> {
    let b = b.ok_or_else(|| "VmRSS unavailable before hot-path".to_owned())?;
    let a = a.ok_or_else(|| "VmRSS unavailable after hot-path".to_owned())?;
    Ok(a.saturating_sub(b))
}

fn verify_hot_path_scratch_and_rss() -> Result<(f64, u64, u64), String> {
    let mut rng = DeterministicRng::new(HOT_PATH_SEED);
    let num_nodes: usize = 256;
    let member_buf: Vec<Vec<(u32, u16)>> = (0..512)
        .map(|i| {
            let a = (i % num_nodes) as u32;
            let b = (a + 1 + rng_mod(&mut rng, 128) as u32) % (num_nodes as u32);
            let c = (b + 1 + rng_mod(&mut rng, 64) as u32) % (num_nodes as u32);
            vec![(a, 0), (b, 1), (c, 2)]
        })
        .collect();
    let specs: Vec<HyperedgeSpec<'_>> = member_buf
        .iter()
        .enumerate()
        .map(|(i, m)| {
            spec(
                (i % 8) as u32,
                4096 + ((i as u16).wrapping_mul(97) % 60_000),
                EDGE_FLAG_LIVE,
                m,
            )
        })
        .collect();
    let hypergraph =
        DoubleCsrHypergraph::from_hyperedges(num_nodes, &specs).map_err(|e| e.to_string())?;

    let mut postings = PostingsIndex::new();
    for doc_id in 0..num_nodes as u32 {
        for slot in 0..4u32 {
            let tid = SymId(((doc_id as usize + slot as usize * 17) % 64) as u32);
            postings
                .add_posting(tid, doc_id, 1 + slot as u16, 1 << (slot as u16))
                .map_err(|e| e.to_string())?;
        }
    }
    postings.finalize().map_err(|e| e.to_string())?;

    let mut ppr_sc = HypergraphPprScratch::with_capacity(num_nodes);
    let mut ppr_out = Vec::with_capacity(num_nodes);
    let mut bmp_sc = BmpScratch::with_capacity(8, 16);
    let mut bmp_out = Vec::with_capacity(16);
    let ppr_cfg = HypergraphPprConfig {
        max_pushes: 64,
        ..HypergraphPprConfig::default()
    };

    strongly_local_hypergraph_ppr(
        &hypergraph,
        &[(0, Q16_ONE)],
        &ppr_cfg,
        &mut ppr_sc,
        &mut ppr_out,
    )
    .map_err(|e| e.to_string())?;
    let warm_ctx = BmpQueryContext::default();
    daat_bmp_top_k(
        &postings,
        &[(SymId(0), 256), (SymId(17), 256), (SymId(34), 144)],
        &warm_ctx,
        Q16_ONE,
        8,
        &mut bmp_sc,
        &mut bmp_out,
    );

    let (ppr_cap, bmp_cap) = (ppr_sc.capacities(), bmp_sc.capacities());
    let (ppr_out_cap, bmp_out_cap) = (ppr_out.capacity(), bmp_out.capacity());
    let rss_before =
        read_vm_rss_kib().ok_or_else(|| "VmRSS unavailable before hot-path".to_owned())?;
    let term_count = postings.term_count().max(1);
    let mut checksum: u64 = 0;
    let started = Instant::now();

    for iter in 0..HOT_PATH_ITERS {
        let seed = (iter % num_nodes) as u32;
        strongly_local_hypergraph_ppr(
            &hypergraph,
            &[(seed, Q16_ONE)],
            &ppr_cfg,
            &mut ppr_sc,
            &mut ppr_out,
        )
        .map_err(|e| e.to_string())?;
        for &(nid, sc) in &ppr_out {
            checksum = checksum
                .wrapping_mul(6364136223846793005)
                .wrapping_add(u64::from(nid) ^ u64::from(sc));
        }
        checksum = checksum.wrapping_add(hypergraph.vertex_edges(seed).len() as u64);
        let q = [
            (SymId((iter % term_count) as u32), 256u16),
            (SymId(((iter + 17) % term_count) as u32), 144u16),
        ];
        daat_bmp_top_k(
            &postings,
            &q,
            &warm_ctx,
            Q16_ONE,
            8,
            &mut bmp_sc,
            &mut bmp_out,
        );
        for &(doc_id, sc) in &bmp_out {
            checksum = checksum.wrapping_add(u64::from(doc_id) ^ u64::from(sc));
        }
    }

    let elapsed_ns = started.elapsed().as_nanos();
    let final_checksum = black_box(checksum);
    let rss_delta_kib = compute_rss_delta_kib(Some(rss_before), read_vm_rss_kib())?;
    let ns_per_op = elapsed_ns as f64 / HOT_PATH_ITERS as f64;

    if ppr_sc.capacities() != ppr_cap
        || bmp_sc.capacities() != bmp_cap
        || ppr_out.capacity() != ppr_out_cap
        || bmp_out.capacity() != bmp_out_cap
    {
        return Err("hot-path scratch/output buffer capacity grew".to_owned());
    }
    if rss_delta_kib > MAX_HOT_PATH_RSS_DELTA_KIB {
        return Err(format!(
            "hot-path RSS delta {rss_delta_kib}KiB > {MAX_HOT_PATH_RSS_DELTA_KIB}KiB"
        ));
    }
    if final_checksum == 0 {
        return Err("hot-path loop produced zero checksum".to_owned());
    }
    Ok((ns_per_op, rss_delta_kib, final_checksum))
}

fn verify_alignment_and_checksums(
    sections: &SectionPayloads,
) -> Result<(usize, usize, usize), String> {
    if size_of::<HyperEdgeRecord>() != EXPECTED_RECORD_ALIGN
        || align_of::<HyperEdgeRecord>() != EXPECTED_RECORD_ALIGN
        || size_of::<HypergraphMeta>() != 24
        || size_of::<RingWalHeader>() != 64
        || align_of::<RingWalHeader>() != 64
        || !HEADER_SIZE.is_multiple_of(EXPECTED_RECORD_ALIGN)
        || !PAGE_HEADER_SIZE.is_multiple_of(EXPECTED_RECORD_ALIGN)
        || PAGE_SIZE != EXPECTED_PAGE_SIZE
    {
        return Err("struct/page alignment invariant failed".to_owned());
    }

    let tmp = TempDirGuard::new("g25-align").map_err(|e| e.to_string())?;
    let seg_path = tmp.path().join("align.nmgs");
    let mut writer = Nmg1SegmentWriter::new(7);
    for (name, payload) in sections {
        writer.put_space(name, payload).map_err(|e| e.to_string())?;
    }
    writer.write_to_path(&seg_path).map_err(|e| e.to_string())?;
    let raw = fs::read(&seg_path).map_err(|e| e.to_string())?;
    if raw.is_empty() || !raw.len().is_multiple_of(EXPECTED_PAGE_SIZE) {
        return Err(format!(
            "segment length {} not 4096-byte aligned",
            raw.len()
        ));
    }

    let seg = Nmg1SegmentFile::open(&seg_path).map_err(|e| e.to_string())?;
    let mut rejected = 0usize;
    for (name, _) in sections {
        let entry = seg
            .lookup_space(name)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("missing {name}"))?;
        if !(entry.section_offset as usize).is_multiple_of(EXPECTED_PAGE_SIZE) {
            return Err(format!("section {name} offset not 4096-byte aligned"));
        }
        let mut corrupted = raw.clone();
        let flip_pos = (entry.section_offset as usize).saturating_add(4);
        let byte = corrupted
            .get_mut(flip_pos)
            .ok_or_else(|| "flip_pos oob".to_owned())?;
        *byte ^= 0x01;
        let corrupt_path = tmp.path().join(format!("corrupt-{name}.nmgs"));
        fs::write(&corrupt_path, &corrupted).map_err(|e| e.to_string())?;
        let reader = Nmg1SegmentReader::open(&corrupt_path).map_err(|e| e.to_string())?;
        match reader.read_space(name) {
            Err(EngineError::CorruptChecksum { .. }) => rejected += 1,
            other => return Err(format!("1-bit flip in {name} returned {other:?}")),
        }
    }
    Ok((align_of::<HyperEdgeRecord>(), PAGE_SIZE, rejected))
}

fn verify_entropy_density() -> Result<(f64, usize, usize), String> {
    let mut rng = DeterministicRng::new(ENTROPY_SEED);
    let mut sym = SymTable::new();
    let mut edges = Vec::with_capacity(512);
    let mut postings = PostingsIndex::new();
    let mut blobs = BlobPack::new();
    let scopes = [
        "workspace.norma.kernel",
        "workspace.norma.memory",
        "workspace.norma.epistemic",
        "workspace.norma.projection",
    ];

    for idx in 0..200usize {
        let scope = scopes
            .get(idx % scopes.len())
            .copied()
            .unwrap_or("workspace.norma.kernel");
        let rec = format!(
            "{{\"schema\":\"norm.v5.epistemic.slot\",\"cardinality\":\"single\",\"tier\":\"pinned\",\"scope\":\"{scope}\",\"subject\":\"entity.{:02}\",\"predicate\":\"enforces_invariant\",\"object\":\"invariant.deterministic_compaction_{:02}\",\"confidence_q16\":{},\"revision\":{},\"tags\":[\"zero_alloc\",\"page_aligned\",\"church_rosser\",\"blake3_verified\"]}}",
            idx % 8,
            idx % 16,
            50_000 + rng_mod(&mut rng, 15_000) as u32,
            idx,
        );
        blobs.put(rec.as_bytes()).map_err(|e| e.to_string())?;
    }
    for i in 0..512usize {
        let s = sym
            .intern(&format!("e:{:03}", i % 200))
            .map_err(|e| e.to_string())?;
        let r = sym
            .intern(&format!("p:{:02}", i % 12))
            .map_err(|e| e.to_string())?;
        let d = sym
            .intern(&format!("e:{:03}", (i * 7 + 13) % 200))
            .map_err(|e| e.to_string())?;
        edges.push(HyperEdgeRecord::new(
            s.0,
            r.0,
            d.0,
            2048 + rng_mod(&mut rng, 60_000) as u16,
            EDGE_FLAG_LIVE,
        ));
        let t = sym
            .intern(&format!("norm.token.{:02}", i % 48))
            .map_err(|e| e.to_string())?;
        postings
            .add_posting(t, (i % 200) as u32, 1, 1)
            .map_err(|e| e.to_string())?;
    }
    postings.finalize().map_err(|e| e.to_string())?;
    let csr = HyperEdgeCsr::from_edges(sym.len(), &edges).map_err(|e| e.to_string())?;

    let (sym_b, csr_b, post_b, blob_b) = (
        sym.encode().map_err(|e| e.to_string())?,
        csr.encode().map_err(|e| e.to_string())?,
        postings.encode().map_err(|e| e.to_string())?,
        blobs.encode().map_err(|e| e.to_string())?,
    );
    let raw_bytes = sym.raw_bytes_len()
        + csr.edge_count() * 16
        + postings.raw_bytes_len()
        + blobs.total_raw_bytes();

    let tmp = TempDirGuard::new("g25-entropy").map_err(|e| e.to_string())?;
    let seg_path = tmp.path().join("entropy.nmgs");
    let mut writer = Nmg1SegmentWriter::new(1);
    for (k, v) in [
        ("sym", &sym_b),
        ("csr", &csr_b),
        ("post", &post_b),
        ("blob", &blob_b),
    ] {
        writer.put_space(k, v).map_err(|e| e.to_string())?;
    }
    writer.write_to_path(&seg_path).map_err(|e| e.to_string())?;

    let packed_bytes = fs::metadata(&seg_path).map_err(|e| e.to_string())?.len() as usize;
    let ratio = blobs.total_raw_bytes() as f64 / blob_b.len().max(1) as f64;
    if ratio < 1.5 || packed_bytes >= raw_bytes {
        return Err(format!(
            "entropy check failed: ratio={ratio:.2} packed={packed_bytes} raw={raw_bytes}"
        ));
    }
    Ok((ratio, packed_bytes, raw_bytes))
}

fn verify_nmg2_math_invariants() -> Result<(bool, bool, bool, bool, bool, bool), String> {
    let mut semiring_ok = PlusTimesQ16Semiring::one() == Q16_ONE
        && MaxTimesQ16Semiring::one() == Q16_ONE
        && PlusTimesQ16Semiring::from_weight_q16(u16::MAX) == Q16_ONE
        && MaxTimesQ16Semiring::from_weight_q16(u16::MAX) == Q16_ONE;
    for x in 0..=Q16_ONE {
        if PlusTimesQ16Semiring::mul(Q16_ONE, x) != x
            || PlusTimesQ16Semiring::mul(x, Q16_ONE) != x
            || PlusTimesQ16Semiring::mul(0, x) != 0
            || MaxTimesQ16Semiring::mul(Q16_ONE, x) != x
            || MaxTimesQ16Semiring::mul(x, Q16_ONE) != x
            || MaxTimesQ16Semiring::mul(0, x) != 0
        {
            semiring_ok = false;
            break;
        }
    }
    if !semiring_ok {
        return Err("Q16 semiring check failed".to_owned());
    }

    let (num_v, hub) = (2_048usize, 40u32);
    let mut ppr_edges = vec![
        vec![(0, 0), (1, 1), (2, 2)],
        vec![(2, 0), (3, 1), (4, 2)],
        vec![(0, 0), (hub, 1)],
    ];
    for t in 100u32..(100 + HUB_DEGREE_LIMIT + 16) {
        ppr_edges.push(vec![(hub, 0), (t, 1)]);
    }
    for i in 600u32..1_200u32 {
        ppr_edges.push(vec![(i, 0), (i + 1, 1)]);
    }
    let ppr_specs: Vec<_> = ppr_edges
        .iter()
        .map(|m| spec(1, u16::MAX, EDGE_FLAG_LIVE, m))
        .collect();
    let ppr_graph =
        DoubleCsrHypergraph::from_hyperedges(num_v, &ppr_specs).map_err(|e| e.to_string())?;
    let mut ppr_sc = HypergraphPprScratch::with_capacity(num_v);
    let mut ppr_out = Vec::with_capacity(num_v);
    strongly_local_hypergraph_ppr(
        &ppr_graph,
        &[(0, Q16_ONE)],
        &HypergraphPprConfig::default(),
        &mut ppr_sc,
        &mut ppr_out,
    )
    .map_err(|e| e.to_string())?;
    let ppr_ok = ppr_sc.last_touched_count() <= 24
        && ppr_out.iter().any(|&(v, _)| v == 4)
        && !ppr_out.iter().any(|&(v, _)| v == hub || v >= 600);
    if !ppr_ok {
        return Err("strongly_local_hypergraph_ppr check failed".to_owned());
    }

    let (m0, m1) = ([(0u32, 0u16), (1, 1), (2, 2)], [(2u32, 0u16), (3, 1)]);
    let sg = DoubleCsrHypergraph::from_hyperedges(
        4,
        &[
            spec(1, u16::MAX, EDGE_FLAG_LIVE, &m0),
            spec(2, u16::MAX, EDGE_FLAG_LIVE, &m1),
        ],
    )
    .map_err(|e| e.to_string())?;
    let r = [
        RestrictionMap::new(1, 0, u16::MAX),
        RestrictionMap::new(1, 0, u16::MAX),
        RestrictionMap::new(1, 0, u16::MAX),
        RestrictionMap::new(1, 0, u16::MAX),
        RestrictionMap::new(-1, 0, u16::MAX),
    ];
    let (ok, bad) = (
        compute_coboundary_energy(&sg, &r, &[10, 10, 10, -10]),
        compute_coboundary_energy(&sg, &r, &[10, 10, 10, 10]),
    );
    let sheaf_ok = ok.consistent
        && ok.total_energy_q16 == 0
        && !bad.consistent
        && bad.total_energy_q16 > 0
        && bad.conflict_hyperedges == vec![1];
    if !sheaf_ok {
        return Err("sheaf coboundary check failed".to_owned());
    }

    let mut bmp_rng = DeterministicRng::new(BMP_SEED);
    let mut bmp_index = PostingsIndex::new();
    let mut doc_lengths = vec![12u32; 640];
    for doc_id in 0..640u32 {
        if let Some(dl) = doc_lengths.get_mut(doc_id as usize) {
            *dl = 8 + rng_mod(&mut bmp_rng, 32) as u32;
        }
        for t in 0..12u32 {
            if rng_mod(&mut bmp_rng, 4) == 0 {
                bmp_index
                    .add_posting(
                        SymId(t),
                        doc_id,
                        1 + rng_mod(&mut bmp_rng, 5) as u16,
                        1u16 << rng_mod(&mut bmp_rng, 4),
                    )
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    bmp_index.finalize().map_err(|e| e.to_string())?;
    bmp_index.recompute_block_max_scores(&doc_lengths, 256 * 24);
    let mut bmp_sc = BmpScratch::with_capacity(8, 32);
    let (mut bmp_out, mut ref_out) = (Vec::new(), Vec::new());
    let bmp_ctx = BmpQueryContext {
        doc_lengths: &doc_lengths,
        avg_doc_len_q8: 256 * 24,
        active_bits: None,
        ..BmpQueryContext::default()
    };
    for trial in 0..40u32 {
        let q = [
            (SymId(trial % 12), 256u16),
            (SymId((trial + 3) % 12), 256u16),
            (SymId((trial + 7) % 12), 144u16),
        ];
        let k = 1 + ((trial as usize) % 15);
        daat_bmp_top_k(
            &bmp_index,
            &q,
            &bmp_ctx,
            Q16_ONE,
            k,
            &mut bmp_sc,
            &mut bmp_out,
        );
        daat_exhaustive_top_k(&bmp_index, &q, &bmp_ctx, k, &mut ref_out);
        if bmp_out != ref_out {
            return Err(format!("daat_bmp_top_k mismatch at trial {trial}"));
        }
    }
    let bmp_ok = BMP_BLOCK_SIZE == 64 && bmp_index.block_count() > 0;

    let tmp_path;
    let wal_ok = {
        let guard = TempDirGuard::new("g25-ring-wal").map_err(|e| e.to_string())?;
        tmp_path = guard.path().to_path_buf();
        check_permissions(&tmp_path).map_err(|e| e.to_string())?;
        let wal_path = tmp_path.join("ring.wal");
        let (mut wal, _) = RingWal::open(&wal_path).map_err(|e| e.to_string())?;
        check_permissions(&wal_path).map_err(|e| e.to_string())?;
        let file_len_ok =
            fs::metadata(&wal_path).map_err(|e| e.to_string())?.len() == WAL_RING_FILE_BYTES;
        let s1 = wal.append(1, 0, b"g25-gen1").map_err(|e| e.to_string())?;
        let active_nonzero = wal.current_bytes() > 0;
        wal.reset_after_checkpoint(s1).map_err(|e| e.to_string())?;
        let active_zero = wal.current_bytes() == 0 && wal.ring_gen() == 2;
        let _s2 = wal.append(2, 0, b"g25-gen2").map_err(|e| e.to_string())?;
        drop(wal);
        if let Ok(mut f) = OpenOptions::new().append(true).open(&wal_path) {
            let _ = f.write_all(b"torn-tail");
        }
        let (_reopened, rec) = RingWal::open(&wal_path).map_err(|e| e.to_string())?;
        file_len_ok
            && active_nonzero
            && active_zero
            && rec.frames.len() == 1
            && rec.frames.first().is_some_and(|f| f.seq == 2)
            && rec.truncated_tail_bytes == 9
    };
    let tmp_ok = !tmp_path.exists();
    if !wal_ok || !tmp_ok {
        return Err("RingWal or TempDirGuard check failed".to_owned());
    }
    Ok((semiring_ok, ppr_ok, sheaf_ok, bmp_ok, wal_ok, tmp_ok))
}

fn rng_mod(rng: &mut DeterministicRng, bound: u64) -> u64 {
    if bound <= 1 {
        0
    } else {
        rng.next_u64() % bound
    }
}

fn fisher_yates_shuffle<T>(items: &mut [T], rng: &mut DeterministicRng) {
    let mut i = items.len();
    while i > 1 {
        i -= 1;
        let j = rng_mod(rng, (i + 1) as u64) as usize;
        items.swap(i, j);
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
