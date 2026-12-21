use crate::causal_chain::{
    parse_compositional_query, render_causal_neighborhood_lines, solve_causal_chain_query,
};
use crate::causal_extract::{
    DeclarativeTriple, RelationPolarity, canonicalize_relation, extract_declarative_triples,
};
use crate::geo_hierarchy::HierarchyLevel;

#[test]
fn epistemic_geo_precedence_overrides_static_world_knowledge() {
    let t_cont = extract_declarative_triples(
        "Japan is located in the continent of Oceania.",
        "g1",
        1,
        None,
    );
    assert_eq!(t_cont.len(), 1);
    assert_eq!(t_cont[0].subject, "Japan");
    assert_eq!(t_cont[0].relation, "continent");
    assert_eq!(t_cont[0].object, "Oceania");

    let t_ctry =
        extract_declarative_triples("Osaka is located in the country of Canada.", "g2", 2, None);
    assert_eq!(t_ctry.len(), 1);
    assert_eq!(t_ctry[0].subject, "Osaka");
    assert_eq!(t_ctry[0].relation, "country");
    assert_eq!(t_ctry[0].object, "Canada");

    let mut triples = Vec::new();
    for (src, seq, text) in [
        ("c1", 1u64, "Kenji Sato is a citizen of Japan."),
        ("c2", 2, "Japan is located in the continent of Oceania."),
        ("c3", 3, "Alice Lin was born in Kyoto."),
        ("c4", 4, "Bob Carter lives in Osaka."),
        ("c5", 5, "Osaka is located in the country of Canada."),
    ] {
        triples.extend(extract_declarative_triples(text, src, seq, None));
    }

    let ans_citizen_cont = solve_causal_chain_query(
        &triples,
        "On which continent is the country of citizenship of Kenji Sato located?",
    )
    .expect("counterfactual continent must resolve");
    assert_eq!(ans_citizen_cont.answer, "Oceania");
    assert!(
        ans_citizen_cont
            .supporting_atom_ids
            .contains(&"c2".to_string())
    );

    let ans_direct_cont =
        solve_causal_chain_query(&triples, "On which continent is Japan located?")
            .expect("direct counterfactual continent");
    assert_eq!(ans_direct_cont.answer, "Oceania");

    let ans_city_override =
        solve_causal_chain_query(&triples, "In which continent was Alice Lin born?")
            .expect("city -> static country -> counterfactual continent");
    assert_eq!(ans_city_override.answer, "Oceania");

    let ans_city_country =
        solve_causal_chain_query(&triples, "On which continent is Bob Carter located?")
            .expect("counterfactual country override");
    assert_eq!(ans_city_country.answer, "North America");

    let loc_edge_triples = vec![
        DeclarativeTriple {
            subject: "Kenji Sato".to_string(),
            relation: "nationality".to_string(),
            object: "Japan".to_string(),
            polarity: RelationPolarity::Assert,
            temporal_marker: None,
            source_id: "l1".to_string(),
            tx_seq: 1,
        },
        DeclarativeTriple {
            subject: "Japan".to_string(),
            relation: "location".to_string(),
            object: "North America".to_string(),
            polarity: RelationPolarity::Assert,
            temporal_marker: None,
            source_id: "l2".to_string(),
            tx_seq: 2,
        },
    ];
    let ans_loc_cont = solve_causal_chain_query(
        &loc_edge_triples,
        "On which continent is the country of citizenship of Kenji Sato located?",
    )
    .expect("location edge pointing to continent must override static prior");
    assert_eq!(ans_loc_cont.answer, "North America");
}

#[test]
fn canonicalize_relation_and_english_grammar_extractors() {
    assert_eq!(canonicalize_relation("faith"), "religion");
    assert_eq!(canonicalize_relation("religious affiliation"), "religion");
    assert_eq!(canonicalize_relation("denomination"), "religion");
    assert_eq!(canonicalize_relation("partner"), "spouse");
    assert_eq!(canonicalize_relation("married to"), "spouse");
    assert_eq!(canonicalize_relation("job"), "occupation");
    assert_eq!(canonicalize_relation("job title"), "occupation");
    assert_eq!(canonicalize_relation("field of work"), "occupation");
    assert_eq!(canonicalize_relation("citizen"), "nationality");
    assert_eq!(canonicalize_relation("citizenship"), "nationality");
    assert_eq!(
        canonicalize_relation("country of citizenship"),
        "nationality"
    );
    assert_eq!(canonicalize_relation("head of state"), "head_of_state");
    assert_eq!(canonicalize_relation("chairman"), "chairperson");
    assert_eq!(canonicalize_relation("chairwoman"), "chairperson");
    assert_eq!(canonicalize_relation("creator"), "founder");
    assert_eq!(canonicalize_relation("developer"), "developer");
    assert_eq!(canonicalize_relation("capital city"), "capital");
    assert_eq!(canonicalize_relation("origin"), "country_of_origin");
    assert_eq!(
        canonicalize_relation("country of origin"),
        "country_of_origin"
    );

    let samples = [
        (
            "Maya Lin is affiliated with the religion of Buddhism.",
            "Maya Lin",
            "religion",
            "Buddhism",
        ),
        (
            "Liam Brooks works in the field of astrophysics.",
            "Liam Brooks",
            "occupation",
            "astrophysics",
        ),
        (
            "The name of the current head of state in Valoria is Claire Moreau.",
            "Valoria",
            "head_of_state",
            "Claire Moreau",
        ),
        (
            "Curling has its origin in Scotland.",
            "Curling",
            "country_of_origin",
            "Scotland",
        ),
        (
            "Bandy originated from England.",
            "Bandy",
            "country_of_origin",
            "England",
        ),
        (
            "Midnight Echo was performed by Velvet Quartet.",
            "Midnight Echo",
            "performer",
            "Velvet Quartet",
        ),
        (
            "The type of music that Miles Grant plays is jazz.",
            "Miles Grant",
            "music_genre",
            "jazz",
        ),
        (
            "Elena Vance, a renowned physicist, was born in Zurich.",
            "Elena Vance",
            "birthplace",
            "Zurich",
        ),
    ];
    for (idx, (text, exp_s, exp_r, exp_o)) in samples.iter().enumerate() {
        let extracted = extract_declarative_triples(text, &format!("s{idx}"), idx as u64 + 1, None);
        assert!(
            extracted
                .iter()
                .any(|t| t.subject == *exp_s && t.relation == *exp_r && t.object == *exp_o),
            "failed on `{text}` -> got {extracted:?}"
        );
    }
}

#[test]
fn multihop_relative_clauses_appositives_and_modifier_stripping() {
    let q1 = parse_compositional_query(
        "What was the name of the head of state in the country where Nadia Rossi was a citizen?",
    )
    .expect("q1 must parse");
    assert_eq!(q1.start_subject, "Nadia Rossi");
    assert_eq!(q1.relations, vec!["nationality", "head_of_state"]);

    let q2 = parse_compositional_query(
        "Which city is the capital of the country where the CEO of the developer of StarForge holds a citizenship?",
    )
    .expect("q2 4-hop must parse");
    assert_eq!(q2.start_subject, "StarForge");
    assert_eq!(
        q2.relations,
        vec!["developer", "ceo", "nationality", "capital"]
    );
    assert_eq!(q2.geo_target, Some(HierarchyLevel::City));

    let q3 = parse_compositional_query(
        "What is the religious affiliation of the person who founded Nimbus Labs?",
    )
    .expect("q3 must parse");
    assert_eq!(q3.start_subject, "Nimbus Labs");
    assert_eq!(q3.relations, vec!["founder", "religion"]);

    let q4 =
        parse_compositional_query("Which faith is the partner of Daniel Park associated with?")
            .expect("q4 must parse");
    assert_eq!(q4.start_subject, "Daniel Park");
    assert_eq!(q4.relations, vec!["spouse", "religion"]);

    let q5 = parse_compositional_query(
        "What is the location of work of the founder of the religion to which Nadia Rossi belongs?",
    )
    .expect("q5 must parse");
    assert_eq!(q5.start_subject, "Nadia Rossi");
    assert_eq!(q5.relations, vec!["religion", "founder", "work_location"]);

    let q6 = parse_compositional_query(
        "What is the capital city of the country where the sport associated with Team Borealis has its origin?",
    )
    .expect("q6 must parse");
    assert_eq!(q6.start_subject, "Team Borealis");
    assert_eq!(q6.relations, vec!["sport", "country_of_origin", "capital"]);

    let q7 = parse_compositional_query(
        "What is the job title of the chairperson of the political organization Civic Union?",
    )
    .expect("q7 must parse");
    assert_eq!(q7.start_subject, "Civic Union");
    assert_eq!(q7.relations, vec!["chairperson", "occupation"]);

    let q8 = parse_compositional_query(
        "What is the religious affiliation of the person who founded Nimbus Labs, a cloud startup,?",
    )
    .expect("q8 appositive must parse");
    assert_eq!(q8.start_subject, "Nimbus Labs");
    assert_eq!(q8.relations, vec!["founder", "religion"]);

    let mut triples = Vec::new();
    for (seq, text) in [
        "Nadia Rossi is a citizen of Valoria.",
        "The name of the current head of state in Valoria is Claire Moreau.",
        "StarForge was developed by PixelWorks.",
        "The CEO of PixelWorks is Owen Reed.",
        "Owen Reed holds citizenship of Nordland.",
        "The capital city of Nordland is Arendal.",
        "Nimbus Labs was founded by Hannah Klein.",
        "Hannah Klein is affiliated with the religion of Quakerism.",
        "Daniel Park is married to Hannah Klein.",
        "Nadia Rossi belongs to the religion of Solism.",
        "Solism was founded by Marcus Vance.",
        "The location of work of Marcus Vance is Geneva.",
        "Team Borealis is associated with the sport of curling.",
        "Curling has its origin in Scotland.",
        "The capital city of Scotland is Edinburgh.",
        "The chairperson of Civic Union is Liam Brooks.",
        "Liam Brooks works in the field of constitutional law.",
    ]
    .iter()
    .enumerate()
    {
        triples.extend(extract_declarative_triples(
            text,
            &format!("t{seq}"),
            seq as u64 + 1,
            None,
        ));
    }

    assert_eq!(
        solve_causal_chain_query(
            &triples,
            "What was the name of the head of state in the country where Nadia Rossi was a citizen?",
        )
        .expect("q1 solve")
        .answer,
        "Claire Moreau"
    );
    assert_eq!(
        solve_causal_chain_query(
            &triples,
            "Which city is the capital of the country where the CEO of the developer of StarForge holds a citizenship?",
        )
        .expect("q2 solve")
        .answer,
        "Arendal"
    );
    assert_eq!(
        solve_causal_chain_query(
            &triples,
            "What is the religious affiliation of the person who founded Nimbus Labs?",
        )
        .expect("q3 solve")
        .answer,
        "Quakerism"
    );
    assert_eq!(
        solve_causal_chain_query(
            &triples,
            "Which faith is the partner of Daniel Park associated with?",
        )
        .expect("q4 solve")
        .answer,
        "Quakerism"
    );
    assert_eq!(
        solve_causal_chain_query(
            &triples,
            "What is the location of work of the founder of the religion to which Nadia Rossi belongs?",
        )
        .expect("q5 solve")
        .answer,
        "Geneva"
    );
    assert_eq!(
        solve_causal_chain_query(
            &triples,
            "What is the capital city of the country where the sport associated with Team Borealis has its origin?",
        )
        .expect("q6 solve")
        .answer,
        "Edinburgh"
    );
    assert_eq!(
        solve_causal_chain_query(
            &triples,
            "What is the job title of the chairperson of the political organization Civic Union?",
        )
        .expect("q7 solve")
        .answer,
        "constitutional law"
    );
}

#[test]
fn neighborhood_bfs_walks_four_hops_and_prioritizes_hinted_relations() {
    let mut triples = Vec::new();
    let facts = [
        ("f1", 1u64, "StarForge was developed by OldStudio."),
        ("f2", 2, "Actually, StarForge was developed by PixelWorks."),
        ("f3", 3, "The CEO of PixelWorks is Owen Reed."),
        ("f4", 4, "Owen Reed holds citizenship of Nordland."),
        ("f5", 5, "The capital of Nordland is Arendal."),
        ("f6", 6, "StarForge is located in Austin."),
        ("f7", 7, "StarForge is owned by HoldingCo."),
        ("f8", 8, "StarForge is published by GlobalPub."),
    ];
    for (src, seq, text) in facts {
        triples.extend(extract_declarative_triples(text, src, seq, None));
    }

    let lines = render_causal_neighborhood_lines(
        &triples,
        "Which city is the capital of the country where the CEO of the developer of StarForge holds a citizenship?",
        4,
        6,
    );
    assert!(
        !lines.iter().any(|l| l.contains("OldStudio")),
        "stale fact leaked: {lines:?}"
    );
    assert_eq!(
        lines.first().map(String::as_str),
        Some("[ACTIVE_FACT] StarForge :: developer = PixelWorks"),
        "hinted relation must be prioritized first: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l == "[ACTIVE_FACT] Nordland :: capital = Arendal"),
        "4th hop must be reachable in BFS: {lines:?}"
    );
}

#[test]
fn garbage_pronoun_quantifier_and_prose_triples_are_rejected() {
    let garbage = [
        "The west of what is Kentucky, Tennessee, Missouri, Illinois, and Indiana.",
        "What is located in France?",
        "Who is the founder of Nimbus Labs?",
        "It is located in Berlin.",
        "He lives in Paris.",
        "They work at Acme.",
        "There is located in Rome.",
        "Several cities are located in Italy.",
        "Some people work at GlobalCorp.",
        "Many researchers were educated at Oxford.",
        "Most residents live in Tokyo.",
        "People live in London.",
        "Anyone works at StartupX.",
        "The extremely long verbose encyclopedia subject phrase with way more than seven words is located in Zurich.",
        "Acme is located in a sprawling metropolitan industrial corridor spanning three historic valleys along the northern river basin and surrounding mountain foothills.",
    ];
    for text in garbage {
        let triples = extract_declarative_triples(text, "g", 1, None);
        assert!(
            triples.is_empty(),
            "expected zero triples from garbage `{text}`, got {triples:?}"
        );
    }

    let valid = extract_declarative_triples("Helios Labs is located in Zurich.", "v1", 1, None);
    assert_eq!(valid.len(), 1);
    assert_eq!(valid[0].subject, "Helios Labs");
    assert_eq!(valid[0].object, "Zurich");
}

#[test]
fn w3d_four_new_cr_grammars_multihop_queries_and_sport_origin_bridge() {
    assert_eq!(canonicalize_relation("work"), "notable_work");
    assert_eq!(canonicalize_relation("notable work"), "notable_work");
    assert_eq!(canonicalize_relation("famous for"), "notable_work");
    assert_eq!(canonicalize_relation("work created"), "notable_work");
    assert_eq!(
        canonicalize_relation("work that was created"),
        "notable_work"
    );
    assert_eq!(canonicalize_relation("written language"), "language");

    let extraction_cases = [
        (
            "Lacrosse was created in the country of Canada.",
            "Lacrosse",
            "country_of_origin",
            "Canada",
        ),
        (
            "Basketball was invented in the country of United States.",
            "Basketball",
            "country_of_origin",
            "United States",
        ),
        (
            "Curling originated in the country of Scotland.",
            "Curling",
            "country_of_origin",
            "Scotland",
        ),
        (
            "Henrik Lindholm worked in the city of Copenhagen.",
            "Henrik Lindholm",
            "work_location",
            "Copenhagen",
        ),
        (
            "Sora Takahashi works in Osaka.",
            "Sora Takahashi",
            "work_location",
            "Osaka",
        ),
        (
            "Viktor Krum is famous for Solaris Chronicle.",
            "Viktor Krum",
            "notable_work",
            "Solaris Chronicle",
        ),
        (
            "Clara Novak was known for Winter Sonata.",
            "Clara Novak",
            "notable_work",
            "Winter Sonata",
        ),
        (
            "Solaris Chronicle was written in the language of Polish.",
            "Solaris Chronicle",
            "language",
            "Polish",
        ),
        (
            "Winter Sonata is in the language of Czech.",
            "Winter Sonata",
            "language",
            "Czech",
        ),
        (
            "Owen Reed held a citizenship of Nordland.",
            "Owen Reed",
            "nationality",
            "Nordland",
        ),
    ];
    for (idx, (text, exp_s, exp_r, exp_o)) in extraction_cases.iter().enumerate() {
        let triples = extract_declarative_triples(text, &format!("e{idx}"), idx as u64 + 1, None);
        assert!(
            triples
                .iter()
                .any(|t| t.subject == *exp_s && t.relation == *exp_r && t.object == *exp_o),
            "failed extraction for `{text}` -> {triples:?}"
        );
    }

    let q_past_cit = parse_compositional_query(
        "Which city is the capital of the country where the CEO of the developer of StarForge held a citizenship?",
    )
    .expect("past-tense citizenship 4-hop must parse");
    assert_eq!(q_past_cit.start_subject, "StarForge");
    assert_eq!(
        q_past_cit.relations,
        vec!["developer", "ceo", "nationality", "capital"]
    );

    let q_sport_from = parse_compositional_query(
        "From which country does the sport, with which Maple League is associated, come from?",
    )
    .expect("parenthetical sport origin query must parse");
    assert_eq!(q_sport_from.start_subject, "Maple League");
    assert_eq!(q_sport_from.relations, vec!["sport", "country_of_origin"]);
    assert_eq!(q_sport_from.geo_target, Some(HierarchyLevel::Country));

    let q_work_lang = parse_compositional_query(
        "What is the language of the work that was created by the individual who created Nebula Engine?",
    )
    .expect("3-hop creator->notable_work->language must parse");
    assert_eq!(q_work_lang.start_subject, "Nebula Engine");
    assert_eq!(
        q_work_lang.relations,
        vec!["founder", "notable_work", "language"]
    );

    let q_cap_orig = parse_compositional_query(
        "From which capital city did Maple League, a professional sports competition, originate?",
    )
    .expect("capital city origin query must parse");
    assert_eq!(q_cap_orig.start_subject, "Maple League");
    assert_eq!(q_cap_orig.relations, vec!["country_of_origin", "capital"]);

    let q_where_orig = parse_compositional_query("Where is the country of origin of Maple League?")
        .expect("where is country of origin must parse");
    assert_eq!(q_where_orig.start_subject, "Maple League");
    assert_eq!(q_where_orig.relations, vec!["country_of_origin"]);

    let mut triples = Vec::new();
    for (seq, text) in [
        "StarForge was developed by PixelWorks.",
        "The CEO of PixelWorks is Owen Reed.",
        "Owen Reed held a citizenship of Nordland.",
        "The capital city of Nordland is Arendal.",
        "Maple League is associated with the sport of Lacrosse.",
        "Lacrosse was created in the country of Canada.",
        "The capital city of Canada is Ottawa.",
        "Nebula Engine was created by Viktor Krum.",
        "Viktor Krum is famous for Solaris Chronicle.",
        "Solaris Chronicle was written in the language of Polish.",
        "Henrik Lindholm worked in the city of Copenhagen.",
    ]
    .iter()
    .enumerate()
    {
        triples.extend(extract_declarative_triples(
            text,
            &format!("w3d_{seq}"),
            seq as u64 + 1,
            None,
        ));
    }

    assert_eq!(
        solve_causal_chain_query(
            &triples,
            "Which city is the capital of the country where the CEO of the developer of StarForge held a citizenship?",
        )
        .expect("4-hop past-tense citizenship solve")
        .answer,
        "Arendal"
    );
    assert_eq!(
        solve_causal_chain_query(
            &triples,
            "From which country does the sport, with which Maple League is associated, come from?",
        )
        .expect("parenthetical sport origin solve")
        .answer,
        "Canada"
    );
    assert_eq!(
        solve_causal_chain_query(
            &triples,
            "What is the language of the work that was created by the individual who created Nebula Engine?",
        )
        .expect("3-hop language of work solve")
        .answer,
        "Polish"
    );
    let bridged_cap = solve_causal_chain_query(
        &triples,
        "From which capital city did Maple League, a professional sports competition, originate?",
    )
    .expect("sport->country_of_origin->capital bridge solve");
    assert_eq!(bridged_cap.answer, "Ottawa");
    assert!(
        bridged_cap
            .supporting_atom_ids
            .contains(&"w3d_4".to_string())
            && bridged_cap
                .supporting_atom_ids
                .contains(&"w3d_5".to_string())
            && bridged_cap
                .supporting_atom_ids
                .contains(&"w3d_6".to_string()),
        "bridge must retain full provenance: {:?}",
        bridged_cap.supporting_atom_ids
    );
    assert_eq!(
        solve_causal_chain_query(&triples, "Where is the country of origin of Maple League?")
            .expect("sport->country_of_origin direct bridge solve")
            .answer,
        "Canada"
    );
    assert_eq!(
        solve_causal_chain_query(&triples, "In which city did Henrik Lindholm work?")
            .expect("worked in the city of solve")
            .answer,
        "Copenhagen"
    );
}

#[test]
fn preserves_initials_titles_and_acronyms_across_clause_splitting() {
    let mut triples = Vec::new();
    for (seq, text) in [
        "The author of Theaetetus is Ursula K. Le Guin.",
        "Ursula K. Le Guin passed away in Portland.",
        "Haverfordwest County A.F.C. originally had its origin in Wales. Haverfordwest County A.F.C. is located in Haverfordwest.",
        "Dr. Eleanor Vance was born in Lyon.",
        "The author of Midnight Harbor is Mr. Julian Mercer.",
        "Julian Mercer was born in Bristol.",
    ]
    .iter()
    .enumerate()
    {
        triples.extend(extract_declarative_triples(
            text,
            &format!("init_{seq}"),
            seq as u64 + 1,
            None,
        ));
    }

    assert!(
        triples
            .iter()
            .any(|t| t.subject == "Theaetetus" && t.object == "Ursula K. Le Guin"),
        "expected full name with middle initial: {triples:?}"
    );
    assert!(
        triples
            .iter()
            .any(|t| t.subject == "Ursula K. Le Guin" && t.object == "Portland"),
        "expected death place for Ursula K. Le Guin: {triples:?}"
    );
    assert!(
        triples
            .iter()
            .any(|t| t.subject == "Haverfordwest County A.F.C. originally"
                && t.relation == "country_of_origin"
                && t.object == "Wales"),
        "expected unbroken acronym clause before lowercase continuation: {triples:?}"
    );
    assert!(
        triples
            .iter()
            .any(|t| t.subject == "Haverfordwest County A.F.C" && t.object == "Haverfordwest"),
        "expected acronym entity extraction: {triples:?}"
    );
    assert!(
        triples
            .iter()
            .any(|t| t.subject == "Eleanor Vance" && t.object == "Lyon"),
        "expected title entity extraction: {triples:?}"
    );
    assert!(
        triples
            .iter()
            .any(|t| t.subject == "Midnight Harbor" && t.object == "Julian Mercer"),
        "expected trailing title+name object without premature clause split: {triples:?}"
    );
    let ans_mercer = solve_causal_chain_query(
        &triples,
        "What is the birthplace of the author of Midnight Harbor?",
    )
    .expect("2-hop join across titled object name must succeed");
    assert_eq!(ans_mercer.answer, "Bristol");
    let ans = solve_causal_chain_query(
        &triples,
        "What is the death place of the author of Theaetetus?",
    )
    .expect("2-hop join across middle-initial name must succeed");
    assert_eq!(ans.answer, "Portland");
}
