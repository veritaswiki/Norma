#![forbid(unsafe_code)]

pub mod bitemporal;
pub mod blob_pack;
pub mod bm25f;
pub mod bmp;
pub mod epistemic;
pub mod error;
pub mod format;
pub mod frame_store;
pub mod fs_perm;
pub mod graph_recall;
pub mod graphblas;
pub mod hyperedge;
pub mod hypergraph_ppr;
pub mod jsonl_io;
pub mod ledger;
pub mod native_db;
pub mod postings;
pub mod relation_state;
pub mod segment;
pub mod sheaf;
pub mod sym_table;
pub mod tempdir;
pub mod turn_chain;
pub mod wal;

pub use crate::bitemporal::{
    BitemporalBounds, BitemporalIntervalTree, EavAssertionInput, EntityStateEntry,
    SupersededSlotEntry,
};
pub use crate::blob_pack::{BlobHash, BlobPack};
pub use crate::bm25f::{
    BM25F_DEFAULT_AVG_Q8, BM25F_FIELD_B_Q8, BM25F_FIELD_WEIGHTS_Q8, FIELD_ATTACHMENT_META,
    FIELD_BLOB_TILE, FIELD_BODY, FIELD_ENTITY, FIELD_INHERITED_ENTITY, FIELD_MASK_ALL_12,
    FIELD_NUMBER_UNIT, FIELD_ONTOLOGY_ISA, FIELD_ONTOLOGY_SYN, FIELD_SLOT_CANONICAL,
    FIELD_TEMPORAL_ISO, FIELD_TITLE, FIELD_TRIGRAM, MultiFieldTfSidecar, NUM_BM25F_FIELDS,
    bm25f_plus_raw, compute_avg_field_lens_q8,
};
pub use crate::bmp::{
    BmpQueryContext, BmpScratch, daat_bmp_top_k, daat_exhaustive_top_k, score_posting_q16,
};
pub use crate::error::{EngineError, EngineResult};
pub use crate::format::{
    HEADER_SIZE, NMG1_MAGIC, NMG1_VERSION, Nmg1Header, PAGE_HEADER_SIZE, PAGE_MAGIC, PAGE_SIZE,
    RECORD_ALIGN, SectionTag,
};
pub use crate::graphblas::{
    GraphBlasScratch, MaxPlusSemiring, MaxTimesQ16Semiring, MinPlusSemiring, PlusTimesQ16Semiring,
    Q16_ONE, Semiring, multi_hop_recall_into, spmv_into, top_k_in_place,
};
pub use crate::hyperedge::{
    DoubleCsrHypergraph, EDGE_FLAG_LIVE, EDGE_FLAG_PINNED, EDGE_FLAG_TOMBSTONED, HyperEdgeCsr,
    HyperEdgeRecord, HyperedgeSpec, HypergraphMeta,
};
pub use crate::hypergraph_ppr::{
    HypergraphPprConfig, HypergraphPprScratch, hypervertex_hub_damping_q16,
    strongly_local_hypergraph_ppr,
};
pub use crate::native_db::aux::{AuxBlobRecord, AuxIdempotencyReceipt, GlobalEventInput};
pub use crate::native_db::soa::{SoaBlockHeader, SpaceSoaArena};
pub use crate::native_db::soa_meta::SoaMetaIndex;
pub use crate::native_db::soa_slab::{SealedSoaSlab, THP_SLAB_THRESHOLD_BYTES};
pub use crate::native_db::wal_codec::{
    EngineDurabilityMode, GLOBAL_SEQ_FILE_NAME, GLOBAL_SEQ_MAGIC, GLOBAL_SEQ_STUB_BYTES,
    GlobalSeqLog, GlobalSeqStub, RingWal, RingWalHeader, SPACE_WAL_DEFAULT_BYTES, SpaceWalShard,
    WAL_RING_DATA_CAP, WAL_RING_FILE_BYTES, WAL_RING_FRAME_HEADER_SIZE, WAL_RING_HEADER_SIZE,
    WAL_RING_MAGIC, WAL_RING_VERSION, WAL_SHARDS_DIR_NAME, encoded_batch_bytes,
    encoded_frame_bytes,
};
pub use crate::native_db::{AutoCheckpointDeferGuard, NativeDb, SpaceRecallView};
pub use crate::postings::{BMP_BLOCK_SIZE, PostingEntry, PostingsIndex, TermBlocks};
pub use crate::sheaf::{RestrictionMap, SheafConsistencyReport, compute_coboundary_energy};
pub use crate::sym_table::{SymId, SymTable};
pub use crate::tempdir::TempDirGuard;
