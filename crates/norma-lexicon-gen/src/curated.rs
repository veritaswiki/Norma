use norma_lexicon::{LexemeSynRef, Nlx1Builder, RelKind, SurfaceKind, SynsetEdge};

#[path = "vocabulary.rs"]
mod vocabulary;

const SHORT_FORMS: &[(&str, &str)] = &[
    ("argument", "arg args"),
    ("command", "cmd cmds"),
    ("directory", "dir dirs"),
    ("environment", "env envs"),
    ("favorite", "fav fave faves favs"),
    ("message", "msg msgs"),
    ("package", "pkg pkgs"),
    ("parameter", "param params"),
    ("transaction", "txn txns"),
];

const TOPICS: &[(&str, &str)] = &[
    ("allergy", "asthma cockroach mite mold pollen"),
    (
        "dance",
        "ballet ballroom contemporary jazz modern swing tap",
    ),
];

fn sense(builder: &mut Nlx1Builder, word: &str, prior_q8: u16) -> u32 {
    let lid = builder.intern_lexeme(word);
    let syn_id = builder.alloc_synset(vec![lid]);
    builder.add_lex_syn(
        lid,
        LexemeSynRef {
            syn_id,
            pos_and_rank: LexemeSynRef::pack_pos_rank(0, 0),
            prior_q8,
        },
    );
    syn_id
}

pub fn apply_curated_layers(builder: &mut Nlx1Builder) {
    for (rows, kind) in [
        (SHORT_FORMS, SurfaceKind::Abbreviation),
        (vocabulary::TRANSLATIONS, SurfaceKind::Bilingual),
    ] {
        for &(canonical, forms) in rows {
            let lid = builder.intern_lexeme(canonical);
            for form in forms.split_ascii_whitespace() {
                builder.add_surface(form, lid, kind);
            }
        }
    }

    for (rows, relation) in [
        (vocabulary::CATEGORIES, RelKind::Hyponym),
        (TOPICS, RelKind::DomainTopic),
    ] {
        for &(head, members) in rows {
            let source = sense(builder, head, 250);
            for word in members.split_ascii_whitespace() {
                let target = sense(builder, word, 240);
                let edge = SynsetEdge {
                    target_syn: target,
                    rel_kind: relation as u8,
                    weight_q8: 230,
                    depth_hint: 1,
                };
                builder.add_syn_edge(source, edge);
                if relation == RelKind::Hyponym {
                    builder.add_syn_edge(
                        target,
                        SynsetEdge {
                            target_syn: source,
                            rel_kind: RelKind::Hypernym as u8,
                            ..edge
                        },
                    );
                }
            }
        }
    }
}

#[test]
fn built_in_layers_distinguish_topics_from_subtypes_without_external_files() {
    let mut builder = Nlx1Builder::new();
    apply_curated_layers(&mut builder);
    let lex = norma_lexicon::Nlx1Lexicon::from_bytes(builder.build_bytes().expect("build"))
        .expect("load");
    assert_eq!(lex.lemmatize("巴黎"), Some("paris"));
    assert_eq!(lex.lemmatize("猫"), Some("cat"));
    assert_eq!(lex.lemmatize("fave"), Some("favorite"));
    for (head, term, is_isa) in [
        ("meat", "chicken", true),
        ("instrument", "harp", true),
        ("allergy", "asthma", false),
        ("dance", "contemporary", false),
    ] {
        let expansion = lex.expand_query_sense_gated(head, &[head]);
        assert!(
            expansion
                .iter()
                .any(|e| e.term == term && e.is_isa == is_isa)
        );
    }
}
