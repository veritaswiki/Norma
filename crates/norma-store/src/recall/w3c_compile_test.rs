use std::time::Instant;

use norma_core::{
    AtomKind, AtomValue, BlobKind, Cardinality, MAX_ATOM_TOKENS, ScopeKey, WitnessKind,
    estimate_tokens,
};

use crate::bulk::{BulkAtomInput, BulkIngestItem};
use crate::{AssertRequest, CompileRequest, NormaStore, PutBlobRequest, StoreConfig};

fn open_w3c_store(tag: &str) -> (NormaStore, crate::TempDirGuard) {
    let dir = crate::TempDirGuard::new(&format!("norma-w3c-{tag}")).expect("tempdir");
    let store = NormaStore::open(StoreConfig::new(dir.path())).expect("open store");
    (store, dir)
}

#[test]
fn w3c_single_fact_160tok_paragraph_not_shredded_and_budget_well_packed() {
    let (store, _dir) = open_w3c_store("pack");
    let target_answer = "The chief architect of the Caldera Observatory was Dr. Henrik Lindqvist, who completed the dome optics in 1987.";
    let target_para = format!(
        "Caldera Observatory sits atop a volcanic plateau overlooking the northern fjord, where clear winter skies attract international astronomers every season. \
         Construction began after a regional consortium secured alpine instrumentation grants and built a narrow funicular railway up the granite ridge. \
         {target_answer} \
         Subsequent upgrades added adaptive infrared spectrometers and automated weather domes that monitor atmospheric turbulence."
    );
    let para_toks = estimate_tokens(&target_para);
    assert!(
        (135..=185).contains(&para_toks),
        "expected ~160-token Wikipedia paragraph, got {para_toks}"
    );

    let mut items = Vec::new();
    items.push(BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
        "sp_wiki",
        ScopeKey::global(),
        AtomKind::State {
            subject: "wiki:caldera_observatory".into(),
            slot: "article".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(target_para),
        },
        WitnessKind::ToolReceipt,
    ))));
    for i in 1..=9usize {
        let distractor = format!(
            "Observatory Bulletin #{i}: Caldera regional astronomy teams cataloged seasonal atmospheric readings across station sector {i} during autumn calibrations. \
             Engineers inspected mirror mounts, optical baffling rings, dome shutter hydraulics, and telemetry cables along the eastern ridge before winter storms arrived. \
             Archive technicians recorded routine humidity curves, wind-shear tables, and power generator maintenance logs for observatory site {i} without altering core telescope optics. \
             Additional field notes document snowpack clearance schedules and radio link tests between valley relays and mountain huts."
        );
        items.push(BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
            "sp_wiki",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("wiki:observatory_note_{i}"),
                slot: "article".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(distractor),
            },
            WitnessKind::ToolReceipt,
        ))));
    }
    store.ingest_batch(items).expect("ingest wiki");

    let mut req = CompileRequest::new("sp_wiki");
    req.query = "Who completed the Caldera Observatory dome optics in 1987?".into();
    req.budget_tokens = 1_200;
    let res = store.compile(req).expect("compile wiki");

    assert!(
        res.delta_block.contains(target_answer),
        "160-token SingleFact paragraph must not be shredded:\n{}",
        res.delta_block
    );
    assert!(
        !res.delta_block.contains("[ACTIVE_FACT]"),
        "SingleFact prose prompt must not be polluted by [ACTIVE_FACT]:\n{}",
        res.delta_block
    );
    assert!(
        (850..=1_200).contains(&res.tokens_used),
        "expected 1200-token compile to pack 850..=1200 tokens, got {}",
        res.tokens_used
    );
}

#[test]
fn w3c_large_blob_capped_48_tiles_and_fast_bloom_compile() {
    let (store, _dir) = open_w3c_store("blob48");
    let mut big = String::with_capacity(420_000);
    for i in 0..6_000usize {
        big.push_str(&format!(
            "Record {i:04}: standard archival telemetry entry with nominal baseline metrics.\n"
        ));
    }
    big.push_str(
        "Final Addendum: The harmonic resonance frequency of Beacon Delta is 8472.5 MHz calibrated in Oslo.\n",
    );

    let blob = store
        .put_blob(PutBlobRequest {
            space_id: "sp_big".into(),
            kind: BlobKind::TextUtf8,
            hint: "beacon_manual.txt".into(),
            data: big.into_bytes(),
            actor_harness: "test".into(),
            actor_agent: "w3c".into(),
            session_id: "s1".into(),
            now_ms: Some(1_700_000_000_000),
        })
        .expect("put 420kb blob");

    let mut areq = AssertRequest::new(
        "sp_big",
        ScopeKey::global(),
        AtomKind::State {
            subject: "doc:beacon_manual".into(),
            slot: "summary".into(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal("Beacon Delta archival manual pointer".into()),
        },
        WitnessKind::ToolReceipt,
    );
    areq.deref_blobs = vec![blob.blob_id.clone()];
    store.assert_atom(areq).expect("assert pointer");

    let (blob_ids, per_doc) = store
        .db
        .with_space_soa("sp_big", |soa, ep| {
            crate::derived_cache::collect_doc_blob_refs_from_soa(soa, ep, &soa.meta.blob_docs)
        })
        .expect("collect blob refs");
    let mut bt = crate::derived_cache_build::build_blob_token_cache_for_space(&store.db, &blob_ids);
    crate::derived_cache::populate_blob_doc_tile_index(&mut bt, &per_doc);
    let norm_bid = crate::projection::normalize_blob_id(&blob.blob_id);
    let tiles = bt
        .get(norm_bid.as_str())
        .map_or(&[][..], |c| c.tiles.as_ref());
    assert!(
        !tiles.is_empty() && tiles.len() <= 48,
        "expected 1..=48 capped tiles, got {}",
        tiles.len()
    );
    assert!(tiles.iter().all(|t| t.bloom != 0 && !t.hashes.is_empty()));

    let mut req = CompileRequest::new("sp_big");
    req.query = "What is the harmonic resonance frequency of Beacon Delta 8472.5?".into();
    req.budget_tokens = 1_024;
    let started = Instant::now();
    let res = store.compile(req).expect("compile big blob");
    let elapsed_ms = started.elapsed().as_millis();
    assert!(
        res.delta_block.contains("8472.5 MHz"),
        "expected blob excerpt in delta:\n{}",
        res.delta_block
    );
    assert!(
        elapsed_ms < 250,
        "bloom-accelerated blob compile took too long: {elapsed_ms}ms"
    );
}

#[test]
fn w3c_multihop_4hop_bfs_active_facts_and_noise_filter() {
    let (store, _dir) = open_w3c_store("bfs4");
    let facts = [
        ("Orion Corp", "partner", "Atlas Labs"),
        ("Atlas Labs", "parent", "Horizon Grid"),
        ("Horizon Grid", "operator", "Solaris Station"),
        ("Solaris Station", "location", "Geneva"),
        (
            "It",
            "location",
            "should be filtered out because subject is a pronoun",
        ),
        (
            "Orion Corp",
            "notes",
            "This object is intentionally far longer than seventy two bytes and eight words so it must be filtered out cleanly",
        ),
    ];
    for (idx, (subj, slot, val)) in facts.iter().enumerate() {
        let req = AssertRequest::new(
            "sp_hop",
            ScopeKey::global(),
            AtomKind::State {
                subject: (*subj).into(),
                slot: (*slot).into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal((*val).into()),
            },
            WitnessKind::ToolReceipt,
        );
        let _ = (idx, store.assert_atom(req).expect("assert hop"));
    }

    let mut creq = CompileRequest::new("sp_hop");
    creq.query = "Where is Orion Corp's partner's parent's operator located?".into();
    creq.budget_tokens = 1_200;
    let cres = store.compile(creq).expect("compile 4hop");

    let active_fact_lines: Vec<&str> = cres
        .delta_block
        .lines()
        .filter(|l| l.starts_with("[ACTIVE_FACT]"))
        .collect();
    assert!(
        active_fact_lines
            .iter()
            .any(|l| l.contains("Solaris Station :: location = Geneva")),
        "expected 4th hop in [ACTIVE_FACT] BFS output:\n{}",
        cres.delta_block
    );
    assert!(
        !active_fact_lines.iter().any(|l| l.contains("It ::")),
        "pronoun subject must be filtered from [ACTIVE_FACT]:\n{}",
        cres.delta_block
    );
    assert!(
        !active_fact_lines
            .iter()
            .any(|l| l.contains("seventy two bytes")),
        "oversized object must be filtered from [ACTIVE_FACT]:\n{}",
        cres.delta_block
    );
}

#[test]
fn w3c_exemplar_classifier_fallback_and_bulk_auto_tile_hygiene() {
    let (store, _dir) = open_w3c_store("clf");
    let exemplars = [
        ("Invoice charge duplicate refund billing payment", "billing"),
        ("Credit card statement fee invoice dispute", "billing"),
        ("Subscription renewal receipt billing charge", "billing"),
        ("Payment failed invoice amount tax billing", "billing"),
        ("Package tracking delivery courier shipment", "shipping"),
        ("Parcel delayed warehouse transit shipping", "shipping"),
        ("Express courier box arrived damaged delivery", "shipping"),
        ("Shipment customs clearance tracking delivery", "shipping"),
    ];
    let mut items = Vec::new();
    for (idx, (text, label)) in exemplars.iter().enumerate() {
        items.push(BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
            "sp_clf",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("ex:{idx}"),
                slot: "sample".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("{text} -> {label}")),
            },
            WitnessKind::ToolReceipt,
        ))));
    }
    store.ingest_batch(items).expect("ingest exemplars");

    let mut creq = CompileRequest::new("sp_clf");
    creq.query = "Input: duplicate invoice payment charge refund\nLabel:".into();
    creq.budget_tokens = 1_024;
    let cres = store.compile(creq).expect("compile classification");
    assert_eq!(
        cres.tier0_direct_answer.as_deref(),
        Some("billing"),
        "expected classifier fallback to solve Label: prompt"
    );

    let mut long_items = Vec::new();
    let long_turn =
        "Detailed conversational turn about mountain trail gear, titanium cookware, ultralight tents, and alpine safety checks. "
            .repeat(40);
    assert!(long_turn.len() > 4_096);
    for i in 0..4usize {
        long_items.push(BulkIngestItem::Atom(Box::new(BulkAtomInput::new(
            "sp_auto",
            ScopeKey::global(),
            AtomKind::State {
                subject: format!("turn:s1:{i}"),
                slot: "content".into(),
                cardinality: Cardinality::Single,
                value: AtomValue::Literal(format!("{long_turn} unique_tail_marker_{i}")),
            },
            WitnessKind::ToolReceipt,
        ))));
    }
    store.ingest_batch(long_items).expect("ingest long turns");

    assert!(
        store
            .db
            .space_synopses("sp_auto")
            .expect("synopses")
            .is_empty(),
        "auto_tile blobs must not trigger build_hierarchical_synopsis"
    );
    let atoms = store
        .list_all_atoms_in_space("sp_auto")
        .expect("list auto_tile atoms");
    assert!(atoms.len() > 4);
    assert!(
        atoms.iter().all(|a| a.token_len <= MAX_ATOM_TOKENS),
        "every fast-tiled atom must stay <= MAX_ATOM_TOKENS"
    );
    let (blob_ids, per_doc) = store
        .db
        .with_space_soa("sp_auto", |soa, ep| {
            crate::derived_cache::collect_doc_blob_refs_from_soa(soa, ep, &soa.meta.blob_docs)
        })
        .expect("collect blob refs");
    let mut bt = crate::derived_cache_build::build_blob_token_cache_for_space(&store.db, &blob_ids);
    crate::derived_cache::populate_blob_doc_tile_index(&mut bt, &per_doc);
    for a in &atoms {
        for bid in &a.deref_blobs {
            let norm = crate::projection::normalize_blob_id(bid);
            assert!(
                bt.get(norm.as_str()).is_none_or(|c| c.tiles.is_empty()),
                "auto_tile blobs must not be re-tiled in SpaceDerivedCache"
            );
        }
    }
}
