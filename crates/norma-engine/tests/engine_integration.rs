#![forbid(unsafe_code)]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::mem::{align_of, size_of};

use norma_engine::fs_perm::check_permissions;
use norma_engine::graph_recall::HUB_DEGREE_LIMIT;
use norma_engine::segment::{Nmg1SegmentFile, Nmg1SegmentReader, Nmg1SegmentWriter};
use norma_engine::{
    BMP_BLOCK_SIZE, BlobHash, BlobPack, BmpQueryContext, BmpScratch, DoubleCsrHypergraph,
    EDGE_FLAG_LIVE, EDGE_FLAG_PINNED, EDGE_FLAG_TOMBSTONED, EngineError, EngineResult,
    GraphBlasScratch, HEADER_SIZE, HyperEdgeCsr, HyperEdgeRecord, HyperedgeSpec, HypergraphMeta,
    HypergraphPprConfig, HypergraphPprScratch, MaxPlusSemiring, MaxTimesQ16Semiring,
    MinPlusSemiring, NMG1_MAGIC, NMG1_VERSION, PAGE_HEADER_SIZE, PAGE_SIZE, PlusTimesQ16Semiring,
    PostingEntry, PostingsIndex, Q16_ONE, RECORD_ALIGN, RestrictionMap, RingWal, RingWalHeader,
    Semiring, SymId, SymTable, TempDirGuard, WAL_RING_DATA_CAP, WAL_RING_FILE_BYTES,
    WAL_RING_HEADER_SIZE, WAL_RING_MAGIC, compute_coboundary_energy, daat_bmp_top_k,
    daat_exhaustive_top_k, multi_hop_recall_into, spmv_into, strongly_local_hypergraph_ppr,
    top_k_in_place,
};

#[test]
fn hyperedge_record_and_ring_header_alignment() -> EngineResult<()> {
    assert_eq!(size_of::<HyperEdgeRecord>(), 16);
    assert_eq!(align_of::<HyperEdgeRecord>(), 16);
    assert_eq!(size_of::<HypergraphMeta>(), 24);
    assert_eq!(size_of::<RingWalHeader>(), 64);
    assert_eq!(align_of::<RingWalHeader>(), 64);
    assert_eq!(RECORD_ALIGN, 16);
    assert_eq!(size_of::<HyperEdgeRecord>() % RECORD_ALIGN, 0);
    assert_ne!(EDGE_FLAG_LIVE, EDGE_FLAG_TOMBSTONED);
    assert_ne!(EDGE_FLAG_PINNED, EDGE_FLAG_TOMBSTONED);
    assert_eq!(HEADER_SIZE % RECORD_ALIGN, 0);
    assert_eq!(PAGE_HEADER_SIZE % RECORD_ALIGN, 0);
    assert_eq!(NMG1_MAGIC, *b"NMG1");
    assert_eq!(NMG1_VERSION, 1);
    assert_eq!(WAL_RING_MAGIC, *b"WLR2");
    assert_eq!(WAL_RING_FILE_BYTES, 256 * 1024);
    assert_eq!(WAL_RING_HEADER_SIZE, 64);
    assert_eq!(WAL_RING_DATA_CAP, 256 * 1024 - 64);
    assert_eq!(BMP_BLOCK_SIZE, 64);
    assert_eq!(Q16_ONE, 65_536);
    Ok(())
}

#[test]
fn double_csr_church_rosser_and_segment_bitflip_detection() -> EngineResult<()> {
    let dir = TempDirGuard::new("nmg2-church-rosser")?;
    let m0 = [(0u32, 0u16), (1, 1), (2, 2)];
    let m1 = [(1u32, 0u16), (3, 1), (4, 2)];
    let m2 = [(0u32, 0u16), (4, 1)];
    let m3 = [(2u32, 0u16), (3, 1)];

    let raw_specs = [
        HyperedgeSpec {
            rel: 1,
            weight_q16: 40_000,
            flags: EDGE_FLAG_LIVE,
            scope_hash: 11,
            timestamp_ms: 100,
            members: &m0,
        },
        HyperedgeSpec {
            rel: 2,
            weight_q16: 50_000,
            flags: EDGE_FLAG_LIVE,
            scope_hash: 12,
            timestamp_ms: 200,
            members: &m1,
        },
        HyperedgeSpec {
            rel: 3,
            weight_q16: 30_000,
            flags: EDGE_FLAG_LIVE | EDGE_FLAG_PINNED,
            scope_hash: 13,
            timestamp_ms: 300,
            members: &m2,
        },
        HyperedgeSpec {
            rel: 1,
            weight_q16: 0,
            flags: EDGE_FLAG_TOMBSTONED,
            scope_hash: 11,
            timestamp_ms: 150,
            members: &m0,
        },
        HyperedgeSpec {
            rel: 4,
            weight_q16: 60_000,
            flags: EDGE_FLAG_LIVE,
            scope_hash: 14,
            timestamp_ms: 400,
            members: &m3,
        },
    ];

    let rev_specs: Vec<HyperedgeSpec<'_>> = raw_specs.iter().copied().rev().collect();
    let hg_fwd = DoubleCsrHypergraph::from_hyperedges(8, &raw_specs)?.canonicalize()?;
    let hg_rev = DoubleCsrHypergraph::from_hyperedges(8, &rev_specs)?.canonicalize()?;
    let bytes_fwd = hg_fwd.encode()?;
    let bytes_rev = hg_rev.encode()?;
    assert_eq!(bytes_fwd, bytes_rev);
    assert_eq!(DoubleCsrHypergraph::decode(&bytes_fwd)?, hg_fwd);

    let seg_path = dir.path().join("nmg2.nmgs");
    let mut writer = Nmg1SegmentWriter::new(1);
    writer.put_space("alpha", &bytes_fwd)?;
    writer.write_to_path(&seg_path)?;
    let seg = Nmg1SegmentFile::open(&seg_path)?;
    assert_eq!(seg.read_space("alpha")?, Some(bytes_fwd.clone()));

    let mut raw_seg = fs::read(&seg_path)?;
    assert_eq!(raw_seg.len() % PAGE_SIZE, 0);
    let entry = seg
        .lookup_space("alpha")?
        .ok_or(EngineError::Codec("missing alpha".into()))?;
    raw_seg[entry.section_offset as usize + 5] ^= 0x01;
    let corrupt_path = dir.path().join("corrupt.nmgs");
    fs::write(&corrupt_path, &raw_seg)?;
    let reader = Nmg1SegmentReader::open(&corrupt_path)?;
    assert!(matches!(
        reader.read_space("alpha"),
        Err(EngineError::CorruptChecksum { .. })
    ));

    Ok(())
}

#[test]
fn graphblas_semirings_exact_q16_and_zero_realloc_hot_path() -> EngineResult<()> {
    for x in [0u32, 1, 7, 32_768, 65_535, Q16_ONE, Q16_ONE + 1, 1_000_000] {
        assert_eq!(PlusTimesQ16Semiring::mul(PlusTimesQ16Semiring::one(), x), x);
        assert_eq!(PlusTimesQ16Semiring::mul(x, PlusTimesQ16Semiring::one()), x);
        assert_eq!(
            PlusTimesQ16Semiring::mul(PlusTimesQ16Semiring::zero(), x),
            0
        );
        assert_eq!(MaxTimesQ16Semiring::mul(MaxTimesQ16Semiring::one(), x), x);
        assert_eq!(MaxTimesQ16Semiring::mul(x, MaxTimesQ16Semiring::one()), x);
        assert_eq!(MaxTimesQ16Semiring::mul(MaxTimesQ16Semiring::zero(), x), 0);
    }

    let edges = [
        HyperEdgeRecord::new(0, 0, 1, 32_768, EDGE_FLAG_LIVE),
        HyperEdgeRecord::new(0, 0, 2, 16_384, EDGE_FLAG_LIVE),
        HyperEdgeRecord::new(1, 0, 3, 32_768, EDGE_FLAG_LIVE),
        HyperEdgeRecord::new(2, 0, 3, 65_535, EDGE_FLAG_LIVE),
    ];
    let csr = HyperEdgeCsr::from_edges(4, &edges)?;

    let seed_two = [(1u32, Q16_ONE), (2u32, 32_768u32)];
    let mut scratch_u32 = GraphBlasScratch::with_capacity(64, 0u32);
    let mut out_u32 = Vec::with_capacity(64);

    spmv_into::<PlusTimesQ16Semiring>(&csr, &seed_two, None, &mut scratch_u32, &mut out_u32)?;
    assert_eq!(out_u32, vec![(3, Q16_ONE)]);

    spmv_into::<MaxTimesQ16Semiring>(&csr, &seed_two, None, &mut scratch_u32, &mut out_u32)?;
    assert_eq!(out_u32, vec![(3, 32_768)]);

    let mut scratch_i64 = GraphBlasScratch::with_capacity(64, i64::MIN / 4);
    let mut out_i64 = Vec::with_capacity(64);
    let seed_max_plus = [(1u32, 100i64), (2u32, 250i64)];
    spmv_into::<MaxPlusSemiring>(&csr, &seed_max_plus, None, &mut scratch_i64, &mut out_i64)?;
    assert_eq!(out_i64, vec![(3, 65_785)]);

    let mut scratch_min = GraphBlasScratch::with_capacity(64, u32::MAX);
    let seed_min_plus = [(1u32, 100u32), (2u32, 250u32)];
    spmv_into::<MinPlusSemiring>(&csr, &seed_min_plus, None, &mut scratch_min, &mut out_u32)?;
    assert_eq!(out_u32, vec![(3, 251)]);

    let seeds = [(0u32, Q16_ONE)];
    multi_hop_recall_into::<PlusTimesQ16Semiring>(
        &csr,
        &seeds,
        2,
        None,
        &mut scratch_u32,
        &mut out_u32,
    )?;
    assert!(!out_u32.is_empty());

    let mut top_buf = vec![(0u32, 10u32), (1u32, 50u32), (2u32, 30u32), (3u32, 40u32)];
    top_k_in_place(&mut top_buf, 2);
    assert_eq!(top_buf, vec![(1, 50), (3, 40)]);

    let initial_scratch_caps = scratch_u32.capacities();
    let initial_out_cap = out_u32.capacity();
    for _ in 0..1_000 {
        multi_hop_recall_into::<PlusTimesQ16Semiring>(
            &csr,
            &seeds,
            2,
            None,
            &mut scratch_u32,
            &mut out_u32,
        )?;
        assert_eq!(scratch_u32.capacities(), initial_scratch_caps);
        assert_eq!(out_u32.capacity(), initial_out_cap);
    }

    Ok(())
}

#[test]
fn hypergraph_ppr_and_sheaf_coboundary_integration() -> EngineResult<()> {
    let num_vertices = 512usize;
    let hub = 20u32;
    let mut specs_buf: Vec<Vec<(u32, u16)>> = vec![
        vec![(0, 0), (1, 1), (2, 2)],
        vec![(2, 0), (3, 1), (4, 2)],
        vec![(0, 0), (hub, 1)],
    ];
    for t in 100u32..(100 + HUB_DEGREE_LIMIT + 10) {
        specs_buf.push(vec![(hub, 0), (t, 1)]);
    }
    let specs: Vec<HyperedgeSpec<'_>> = specs_buf
        .iter()
        .map(|m| HyperedgeSpec {
            rel: 1,
            weight_q16: u16::MAX,
            flags: EDGE_FLAG_LIVE,
            scope_hash: 0,
            timestamp_ms: 0,
            members: m.as_slice(),
        })
        .collect();
    let graph = DoubleCsrHypergraph::from_hyperedges(num_vertices, &specs)?;

    let mut ppr_scratch = HypergraphPprScratch::with_capacity(num_vertices);
    let mut ppr_out = Vec::with_capacity(num_vertices);
    strongly_local_hypergraph_ppr(
        &graph,
        &[(0, Q16_ONE)],
        &HypergraphPprConfig::default(),
        &mut ppr_scratch,
        &mut ppr_out,
    )?;
    assert!(ppr_scratch.last_touched_count() <= 16);
    assert!(ppr_out.iter().any(|&(v, _)| v == 4));
    assert!(!ppr_out.iter().any(|&(v, _)| v == hub));
    assert!(!ppr_out.iter().any(|&(v, _)| v >= 100));

    let m0 = [(0u32, 0u16), (1, 1), (2, 2)];
    let m1 = [(2u32, 0u16), (3, 1)];
    let sheaf_specs = [
        HyperedgeSpec {
            rel: 1,
            weight_q16: u16::MAX,
            flags: EDGE_FLAG_LIVE,
            scope_hash: 0,
            timestamp_ms: 0,
            members: &m0,
        },
        HyperedgeSpec {
            rel: 2,
            weight_q16: u16::MAX,
            flags: EDGE_FLAG_LIVE,
            scope_hash: 0,
            timestamp_ms: 0,
            members: &m1,
        },
    ];
    let sg = DoubleCsrHypergraph::from_hyperedges(4, &sheaf_specs)?;
    let restrictions = [
        RestrictionMap::new(1, 0, u16::MAX),
        RestrictionMap::new(1, 0, u16::MAX),
        RestrictionMap::new(1, 0, u16::MAX),
        RestrictionMap::new(1, 0, u16::MAX),
        RestrictionMap::new(-1, 0, u16::MAX),
    ];
    let ok = compute_coboundary_energy(&sg, &restrictions, &[5, 5, 5, -5]);
    assert!(ok.consistent);
    assert_eq!(ok.total_energy_q16, 0);

    let bad = compute_coboundary_energy(&sg, &restrictions, &[5, 5, 5, 5]);
    assert!(!bad.consistent);
    assert!(bad.total_energy_q16 > 0);
    assert_eq!(bad.conflict_hyperedges, vec![1]);
    Ok(())
}

#[test]
fn postings_delta_leb128_roundtrip_intersection_and_bmp() -> EngineResult<()> {
    let mut index = PostingsIndex::new();
    let t_a = SymId(1);
    let t_b = SymId(2);
    let t_c = SymId(3);
    let t_disjoint = SymId(4);

    let docs_a = [0u32, 1, 2, 129, 257, 16_641, 1_016_641];
    let docs_b = [2u32, 129, 512, 16_641, 1_016_641, 2_000_000];
    let docs_c = [129u32, 16_641, 1_016_641];
    let docs_disjoint = [7u32, 8, 9];

    for &doc in &docs_a {
        index.add_posting(t_a, doc, 1, 1)?;
    }
    for &doc in &docs_b {
        index.add_posting(t_b, doc, 2, 1)?;
    }
    for &doc in &docs_c {
        index.add_posting(t_c, doc, 3, 1)?;
    }
    for &doc in &docs_disjoint {
        index.add_posting(t_disjoint, doc, 1, 1)?;
    }

    index.finalize()?;
    let encoded = index.encode()?;
    let decoded = PostingsIndex::decode(&encoded)?;

    let decoded_a: Vec<u32> = decoded
        .lookup(t_a)
        .iter()
        .map(|entry| entry.doc_id)
        .collect();
    assert_eq!(decoded_a, docs_a);

    let mut out = Vec::with_capacity(16);
    decoded.intersect_into(&[t_a, t_b], &mut out);
    assert_eq!(out, vec![2, 129, 16_641, 1_016_641]);

    decoded.intersect_into(&[t_a, t_b, t_c], &mut out);
    assert_eq!(out, vec![129, 16_641, 1_016_641]);

    decoded.intersect_into(&[t_a, t_disjoint], &mut out);
    assert!(out.is_empty());

    let mut big_index = PostingsIndex::new();
    for doc_id in 0..320u32 {
        if doc_id % 2 == 0 {
            big_index.add_posting(t_a, doc_id, ((doc_id % 7) + 1) as u16, 1)?;
        }
        if doc_id % 3 == 0 {
            big_index.add_posting(t_b, doc_id, ((doc_id % 5) + 1) as u16, 2)?;
        }
        if doc_id % 5 == 0 {
            big_index.add_posting(t_c, doc_id, ((doc_id % 3) + 1) as u16, 4)?;
        }
    }
    big_index.finalize()?;
    assert!(big_index.block_count() >= 5);

    let mut bmp_scratch = BmpScratch::with_capacity(8, 16);
    let mut bmp_out = Vec::new();
    let mut ref_out = Vec::new();
    let query = [(t_a, 256u16), (t_b, 256u16), (t_c, 144u16)];
    let ctx = BmpQueryContext::default();
    daat_bmp_top_k(
        &big_index,
        &query,
        &ctx,
        Q16_ONE,
        12,
        &mut bmp_scratch,
        &mut bmp_out,
    );
    daat_exhaustive_top_k(&big_index, &query, &ctx, 12, &mut ref_out);
    assert_eq!(bmp_out, ref_out);
    assert_eq!(bmp_out.len(), 12);

    let mut sym = SymTable::new();
    let s1 = sym.intern("beta")?;
    let s2 = sym.intern("alpha")?;
    assert_ne!(s1, s2);
    let (canon, _remap) = sym.canonicalize()?;
    assert_eq!(canon.get_id("alpha"), Some(SymId(0)));
    let _p = PostingEntry {
        doc_id: 0,
        tf: 1,
        field_mask: 1,
    };

    Ok(())
}

#[test]
fn ring_wal_256k_generation_wrap_and_crash_isolation() -> EngineResult<()> {
    let dir = TempDirGuard::new("nmg2-ring-wal")?;
    let wal_path = dir.path().join("ring.wal");

    let (mut wal, initial) = RingWal::open(&wal_path)?;
    assert!(initial.frames.is_empty());
    assert_eq!(wal.current_bytes(), 0);
    assert_eq!(wal.ring_gen(), 1);
    assert_eq!(fs::metadata(&wal_path)?.len(), WAL_RING_FILE_BYTES);
    check_permissions(&wal_path)?;

    let s1 = wal.append(1, 0, b"ring-gen1-frame-1")?;
    let s2 = wal.append(2, 0, b"ring-gen1-frame-2")?;
    assert_eq!(s1, 1);
    assert_eq!(s2, 2);
    assert!(wal.current_bytes() > 0);

    wal.reset_after_checkpoint(s2)?;
    assert_eq!(wal.current_bytes(), 0);
    assert_eq!(wal.ring_gen(), 2);
    assert_eq!(fs::metadata(&wal_path)?.len(), WAL_RING_FILE_BYTES);

    let s3 = wal.append(3, 0, b"ring-gen2-frame-3")?;
    assert_eq!(s3, 3);
    let expected_active = wal.current_bytes();
    drop(wal);

    {
        let mut f = OpenOptions::new().append(true).open(&wal_path)?;
        f.write_all(b"torn-trailing-garbage-bytes")?;
        f.sync_all()?;
    }

    let (reopened, rec) = RingWal::open(&wal_path)?;
    assert_eq!(rec.frames.len(), 1);
    assert_eq!(rec.frames[0].seq, 3);
    assert_eq!(rec.frames[0].payload, b"ring-gen2-frame-3");
    assert_eq!(rec.truncated_tail_bytes, 27);
    assert_eq!(reopened.current_bytes(), expected_active);
    assert_eq!(fs::metadata(&wal_path)?.len(), WAL_RING_FILE_BYTES);
    check_permissions(&wal_path)?;
    Ok(())
}

#[test]
fn blob_pack_cas_dedup_and_compression_density() -> EngineResult<()> {
    let mut pack = BlobPack::new();
    let payload_one =
        b"{\"kind\":\"fact\",\"space\":\"default\",\"value\":\"repeated-structured-memory-record\"}\n"
            .repeat(64);
    let payload_two =
        b"{\"kind\":\"rule\",\"space\":\"default\",\"value\":\"pinned-epistemic-constraint\"}\n"
            .repeat(48);

    let h1: BlobHash = pack.put(&payload_one)?;
    let h1_dup: BlobHash = pack.put(&payload_one)?;
    assert_eq!(h1, h1_dup);
    assert_eq!(pack.len(), 1);

    let h2: BlobHash = pack.put(&payload_two)?;
    assert_ne!(h1, h2);
    assert_eq!(pack.len(), 2);

    let encoded = pack.encode()?;
    let raw_total = payload_one.len() + payload_two.len();
    assert!(encoded.len() < raw_total / 2);

    let decoded = BlobPack::decode(&encoded)?;
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded.get(&h1)?, Some(payload_one));
    assert_eq!(decoded.get(&h2)?, Some(payload_two));

    Ok(())
}
