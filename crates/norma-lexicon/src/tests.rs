use crate::{
    GeoLevel, GeoNode, LexemeSynRef, NO_GEO_PARENT, Nlx1Builder, Nlx1Lexicon, RelKind, SurfaceKind,
    SynsetEdge, WhTarget, detect_wh_targets,
};

fn build_mini_pack() -> Vec<u8> {
    let mut b = Nlx1Builder::new();
    let lex_meat = b.intern_lexeme("meat");
    let lex_poultry = b.intern_lexeme("poultry");
    let lex_chicken = b.intern_lexeme("chicken");
    let lex_beef = b.intern_lexeme("beef");
    let lex_favorite = b.intern_lexeme("favorite");
    let lex_buy = b.intern_lexeme("buy");
    let lex_purchase = b.intern_lexeme("purchase");
    let lex_paris = b.intern_lexeme("paris");
    let lex_france = b.intern_lexeme("france");
    let lex_europe = b.intern_lexeme("europe");
    let lex_bank = b.intern_lexeme("bank");
    let lex_river = b.intern_lexeme("river");
    let lex_shore = b.intern_lexeme("shore");
    let lex_finance = b.intern_lexeme("finance");
    let lex_vault = b.intern_lexeme("vault");
    let lex_tilt = b.intern_lexeme("tilt");

    b.add_surface("fave", lex_favorite, SurfaceKind::Abbreviation);
    b.add_surface("bought", lex_buy, SurfaceKind::Inflection);

    let syn_meat = b.alloc_synset(vec![lex_meat]);
    let syn_poultry = b.alloc_synset(vec![lex_poultry]);
    let syn_chicken = b.alloc_synset(vec![lex_chicken]);
    let syn_beef = b.alloc_synset(vec![lex_beef]);
    let syn_buy = b.alloc_synset(vec![lex_buy, lex_purchase]);

    let syn_bank_fin = b.alloc_synset(vec![lex_bank, lex_vault]);
    let syn_bank_riv = b.alloc_synset(vec![lex_bank, lex_shore]);
    let syn_bank_tilt = b.alloc_synset(vec![lex_bank, lex_tilt]);
    let syn_river = b.alloc_synset(vec![lex_river]);
    let syn_finance = b.alloc_synset(vec![lex_finance]);

    b.add_lex_syn(
        lex_meat,
        LexemeSynRef {
            syn_id: syn_meat,
            pos_and_rank: LexemeSynRef::pack_pos_rank(0, 0),
            prior_q8: 240,
        },
    );
    b.add_lex_syn(
        lex_poultry,
        LexemeSynRef {
            syn_id: syn_poultry,
            pos_and_rank: LexemeSynRef::pack_pos_rank(0, 0),
            prior_q8: 220,
        },
    );
    b.add_lex_syn(
        lex_chicken,
        LexemeSynRef {
            syn_id: syn_chicken,
            pos_and_rank: LexemeSynRef::pack_pos_rank(0, 0),
            prior_q8: 230,
        },
    );
    b.add_lex_syn(
        lex_beef,
        LexemeSynRef {
            syn_id: syn_beef,
            pos_and_rank: LexemeSynRef::pack_pos_rank(0, 0),
            prior_q8: 225,
        },
    );
    b.add_lex_syn(
        lex_buy,
        LexemeSynRef {
            syn_id: syn_buy,
            pos_and_rank: LexemeSynRef::pack_pos_rank(1, 0),
            prior_q8: 240,
        },
    );

    b.add_lex_syn(
        lex_bank,
        LexemeSynRef {
            syn_id: syn_bank_fin,
            pos_and_rank: LexemeSynRef::pack_pos_rank(0, 0),
            prior_q8: 200,
        },
    );
    b.add_lex_syn(
        lex_bank,
        LexemeSynRef {
            syn_id: syn_bank_riv,
            pos_and_rank: LexemeSynRef::pack_pos_rank(0, 1),
            prior_q8: 150,
        },
    );
    b.add_lex_syn(
        lex_bank,
        LexemeSynRef {
            syn_id: syn_bank_tilt,
            pos_and_rank: LexemeSynRef::pack_pos_rank(1, 2),
            prior_q8: 100,
        },
    );
    b.add_lex_syn(
        lex_river,
        LexemeSynRef {
            syn_id: syn_river,
            pos_and_rank: LexemeSynRef::pack_pos_rank(0, 0),
            prior_q8: 230,
        },
    );
    b.add_lex_syn(
        lex_finance,
        LexemeSynRef {
            syn_id: syn_finance,
            pos_and_rank: LexemeSynRef::pack_pos_rank(0, 0),
            prior_q8: 230,
        },
    );

    b.add_syn_edge(
        syn_meat,
        SynsetEdge {
            target_syn: syn_poultry,
            rel_kind: RelKind::Hyponym as u8,
            weight_q8: 220,
            depth_hint: 1,
        },
    );
    b.add_syn_edge(
        syn_meat,
        SynsetEdge {
            target_syn: syn_beef,
            rel_kind: RelKind::Hyponym as u8,
            weight_q8: 220,
            depth_hint: 1,
        },
    );
    b.add_syn_edge(
        syn_poultry,
        SynsetEdge {
            target_syn: syn_chicken,
            rel_kind: RelKind::Hyponym as u8,
            weight_q8: 220,
            depth_hint: 1,
        },
    );
    b.add_syn_edge(
        syn_chicken,
        SynsetEdge {
            target_syn: syn_poultry,
            rel_kind: RelKind::Hypernym as u8,
            weight_q8: 220,
            depth_hint: 1,
        },
    );
    b.add_syn_edge(
        syn_poultry,
        SynsetEdge {
            target_syn: syn_meat,
            rel_kind: RelKind::Hypernym as u8,
            weight_q8: 220,
            depth_hint: 1,
        },
    );
    b.add_syn_edge(
        syn_bank_riv,
        SynsetEdge {
            target_syn: syn_river,
            rel_kind: RelKind::DomainTopic as u8,
            weight_q8: 200,
            depth_hint: 1,
        },
    );
    b.add_syn_edge(
        syn_bank_fin,
        SynsetEdge {
            target_syn: syn_finance,
            rel_kind: RelKind::DomainTopic as u8,
            weight_q8: 200,
            depth_hint: 1,
        },
    );

    let g_europe = b.add_geo_node(GeoNode {
        lex_id: lex_europe,
        parent_geo_id: NO_GEO_PARENT,
        level: GeoLevel::Continent as u8,
        country_iso2: *b"  ",
        continent: 2,
    });
    let g_france = b.add_geo_node(GeoNode {
        lex_id: lex_france,
        parent_geo_id: g_europe,
        level: GeoLevel::Country as u8,
        country_iso2: *b"FR",
        continent: 2,
    });
    let _g_paris = b.add_geo_node(GeoNode {
        lex_id: lex_paris,
        parent_geo_id: g_france,
        level: GeoLevel::City as u8,
        country_iso2: *b"FR",
        continent: 2,
    });

    b.build_bytes().expect("build mini nlx1")
}

#[test]
fn nlx1_roundtrip_determinism_and_queries() {
    let bytes1 = build_mini_pack();
    let bytes2 = build_mini_pack();
    assert_eq!(bytes1, bytes2);

    let lex = Nlx1Lexicon::from_bytes(bytes1).expect("load nlx1");
    assert_eq!(lex.lemmatize("fave"), Some("favorite"));
    assert_eq!(lex.lemmatize("bought"), Some("buy"));

    let anc = lex.geo_ancestors("paris");
    assert_eq!(anc.len(), 3);
    assert_eq!(anc[0].0, "paris");
    assert_eq!(anc[1].0, "france");
    assert_eq!(anc[2].0, "europe");

    let mut tags = Vec::new();
    lex.index_time_tags("paris", true, &mut tags);
    assert!(tags.iter().any(|t| t.term == "france"));
    assert!(
        tags.iter()
            .any(|t| t.term == WhTarget::Country.tag() && t.is_slot_canonical)
    );

    tags.clear();
    lex.index_time_tags("paris", false, &mut tags);
    assert!(!tags.iter().any(|t| t.term == WhTarget::Country.tag()));

    tags.clear();
    lex.index_time_tags("bought", false, &mut tags);
    assert!(tags.iter().any(|t| t.term == "buy"));

    let exp = lex.expand_query_sense_gated("which meat belongs in kelpo stew", &["meat", "kelpo"]);
    assert!(exp.iter().any(|e| e.term == "chicken"));
    assert!(exp.iter().any(|e| e.term == "beef"));

    let wh = detect_wh_targets(
        "for the museum collection, in what country did riva buy the telescope polaris?",
    );
    assert_eq!(wh, vec![WhTarget::Country]);

    let exp_bank_alone = lex.expand_query_sense_gated("bank", &["bank"]);
    assert!(!exp_bank_alone.iter().any(|e| e.term == "shore"));
    assert!(!exp_bank_alone.iter().any(|e| e.term == "tilt"));

    let exp_bank_river = lex.expand_query_sense_gated("river bank", &["river", "bank"]);
    assert!(exp_bank_river.iter().any(|e| e.term == "shore"));
}

#[test]
fn nlx1_real_pack_coverage_and_latency() {
    let Some(lex) = crate::default_lexicon() else {
        return;
    };
    assert!(lex.lexeme_count() > 150_000);
    assert!(lex.synset_count() > 100_000);
    assert!(lex.geo_count() > 50_000);

    assert_eq!(lex.lemmatize("fave"), Some("favorite"));
    assert_eq!(lex.lemmatize("bought"), Some("buy"));
    assert_eq!(lex.lemmatize("cockroaches"), Some("cockroach"));

    let paris = lex.geo_ancestors("paris");
    assert!(paris.iter().any(|(n, _, _)| n == "france"));
    assert!(paris.iter().any(|(n, _, _)| n == "europe"));

    let meat_exp = lex.expand_query_sense_gated(
        "which meat goes into the kelpo festival stew?",
        &["meat", "kelpo", "festival", "stew"],
    );
    assert!(meat_exp.iter().any(|e| e.term == "chicken"));

    let dance_exp = lex.expand_query_sense_gated(
        "describe orin's favorite dance workshop at the festival?",
        &["orin", "favorite", "workshop", "dance"],
    );
    assert!(dance_exp.iter().any(|e| e.term == "contemporary"));

    let allergy_exp = lex.expand_query_sense_gated(
        "what belongs in the archive exhibit about indoor allergies?",
        &["archive", "exhibit", "indoor", "allergies"],
    );
    assert!(allergy_exp.iter().any(|e| e.term == "asthma"));
    assert!(allergy_exp.iter().any(|e| e.term == "cockroach"));

    let wh_exp = lex.expand_query_sense_gated(
        "in what country did riva buy the telescope polaris for the museum?",
        &["riva", "buy", "telescope", "polaris"],
    );
    assert!(wh_exp.iter().any(|e| e.term == WhTarget::Country.tag()));

    let mut samples_ns = Vec::with_capacity(500);
    let mut syns = Vec::with_capacity(8);
    let mut edges = Vec::with_capacity(16);
    for _ in 0..500 {
        let t0 = std::time::Instant::now();
        let lk = lex.lookup_surface("bought").expect("lookup bought");
        lex.lexeme_synsets(lk.lex_id, &mut syns);
        if let Some(s) = syns.first() {
            lex.synset_edges(s.syn_id, &mut edges);
        }
        let _ = lex.lookup_geo_by_lex_id(lk.lex_id);
        let lk_geo = lex.lookup_surface("paris").expect("lookup paris");
        let _ = lex.lookup_geo_by_lex_id(lk_geo.lex_id);
        samples_ns.push(t0.elapsed().as_nanos());
    }
    samples_ns.sort_unstable();
    let p50_ns = samples_ns[samples_ns.len() / 2];
    if !cfg!(debug_assertions) {
        assert!(
            p50_ns <= 2_000,
            "NLX1 single lookup p50={p50_ns}ns exceeds 2000ns (2.0us) ceiling"
        );
    }
}
