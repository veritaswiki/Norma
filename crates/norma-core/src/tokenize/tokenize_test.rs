use super::types::MAX_DOC_CJK_UNIGRAMS;
use super::*;
use crate::fxhash::FxHashMap;
use crate::fxhash::FxHashSet;

fn doc_term_hashes(doc: &str) -> FxHashSet<u64> {
    tokenize_document(doc).into_iter().map(|t| t.hash).collect()
}

fn query_hits_doc(query: &str, doc: &str) -> bool {
    let d_hashes = doc_term_hashes(doc);
    let q_terms = tokenize_query(query);
    !q_terms.is_empty() && q_terms.iter().any(|qt| d_hashes.contains(&qt.hash))
}

fn overlap_score(query: &str, doc: &str) -> u64 {
    let d_map: FxHashMap<u64, u16> = tokenize_document(doc)
        .into_iter()
        .map(|t| (t.hash, t.weight_milli))
        .collect();
    tokenize_query(query)
        .into_iter()
        .filter_map(|qt| {
            d_map
                .get(&qt.hash)
                .map(|&dw| u64::from(dw) * u64::from(qt.weight_milli) / 1_000)
        })
        .sum()
}

#[test]
fn eff01_eff02_all_nine_previously_failing_queries_match_cleanly() {
    let corpus: &[(&str, &str)] = &[
        ("ip_port", "127.0.0.1:19420"),
        ("cjk_kernel", "海镜台节点内存内核确定性编译"),
        ("mixed_cjk_en", "Norma内核监听19420端口支持调试器"),
        (
            "file_path",
            "/srv/fixture/Workspaces/norma/crates/norma-core/src/redact.rs",
        ),
        ("sym_slot", "svc:norma.bind_addr"),
        ("kebab_crate", "norma-eval adversarial harness"),
        ("git_sha", "commit e6e5ce2 landed on main"),
        ("cjk_model", "短曝光测量使用虹镜头执行"),
    ];

    let expected_hits: &[(&str, &str)] = &[
        ("海镜台", "cjk_kernel"),
        ("内存内核", "cjk_kernel"),
        ("19420", "ip_port"),
        ("19420", "mixed_cjk_en"),
        ("Norma", "mixed_cjk_en"),
        ("redact.rs", "file_path"),
        ("bind_addr", "sym_slot"),
        ("调试器", "mixed_cjk_en"),
        ("norma_eval", "kebab_crate"),
        ("127.0.0.1", "ip_port"),
        ("e6e5ce2", "git_sha"),
        ("虹镜头", "cjk_model"),
    ];

    for &(query, target_id) in expected_hits {
        let target_doc = corpus
            .iter()
            .find(|(id, _)| *id == target_id)
            .map(|(_, doc)| *doc)
            .expect("target doc must exist");

        assert!(
            query_hits_doc(query, target_doc),
            "query {query:?} failed to match doc {target_id} ({target_doc:?})"
        );

        // Also verify `fts_index_text` exposes matching tokens for SQLite FTS5.
        let expanded = fts_index_text(target_doc);
        let q_terms = fts_query_terms(query);
        assert!(
            q_terms.iter().any(|qt| expanded.contains(qt.as_str())),
            "fts_index_text for {target_id} missing query term for {query:?}: expanded={expanded:?}, q_terms={q_terms:?}"
        );
    }

    // Exact compound match must score decisively above plain sub-token overlap.
    let exact_score = overlap_score("127.0.0.1:19420", "127.0.0.1:19420");
    let port_only_score = overlap_score("127.0.0.1:19420", "Norma内核监听19420端口支持调试器");
    assert!(
        exact_score > port_only_score * 2,
        "exact compound score ({exact_score}) should decisively exceed partial ({port_only_score})"
    );

    // Mixed bilingual CJK+EN+symbol queries must rank the matching mixed document highest.
    let mixed_doc = "海镜台节点 Norma内核监听127.0.0.1:19420 支持调试器与虹镜头 redact.rs";
    let noise_doc = "legacy server listening on port 8080 in staging environment";
    assert!(overlap_score("Norma调试器内核", mixed_doc) > 3_000);
    assert_eq!(overlap_score("Norma调试器内核", noise_doc), 0);
    assert!(overlap_score("海镜台 19420 redact.rs", mixed_doc) > 5_000);
    assert_eq!(overlap_score("海镜台 19420 redact.rs", noise_doc), 0);
}

#[test]
fn fullwidth_camelcase_and_single_char_cjk_fallback() {
    // Fullwidth ASCII & ideographic space normalize cleanly.
    let fw = tokenize_query("１２７．０．０．１：１９４２０　Ｎｏｒｍａ");
    let hw = tokenize_query("127.0.0.1:19420 Norma");
    assert_eq!(fw, hw);

    // Single-char CJK fallback hits multi-char CJK doc, while 3-char CJK query does NOT match
    // an unrelated doc sharing only 1 character.
    assert!(query_hits_doc("虹", "短曝光测量使用虹镜头执行"));
    assert!(!query_hits_doc("海镜台", "今天天气不错"));

    // camelCase / PascalCase splits cleanly while keeping exact symbol.
    let camel_terms: Vec<String> = tokenize_document("getHTTPResponse NormaCoreEngine")
        .into_iter()
        .map(|t| t.text)
        .collect();
    for expected in [
        "gethttpresponse",
        "get",
        "http",
        "response",
        "norma",
        "core",
        "engine",
    ] {
        assert!(
            camel_terms.iter().any(|t| t == expected),
            "missing expected camelCase token {expected:?} in {camel_terms:?}"
        );
    }

    // Pure hex SHA must NOT fragment into meaningless letter/digit chunks.
    let sha_terms: Vec<String> = tokenize_document("e6e5ce2")
        .into_iter()
        .map(|t| t.text)
        .collect();
    assert_eq!(sha_terms, vec!["e6e5ce2".to_string()]);
}

#[test]
fn deterministic_hashes_char_trigrams_and_damerau_levenshtein() {
    let h1 = hash_term_u64("127.0.0.1:19420");
    let h2 = hash_token_u64(LEXICAL_HASH_TAG, b"127.0.0.1:19420");
    let h3 = hash_term_u64("127.0.0.1:19421");
    assert_eq!(h1, h2);
    assert_ne!(h1, h3);

    // Char trigrams are distinct from lexical hash tag and capture typos.
    let t_norma = extract_char_trigrams("norma");
    let t_nroma = extract_char_trigrams("nroma");
    assert_eq!(t_norma.len(), 5); // ^no, nor, orm, rma, ma$
    assert!(t_norma.iter().any(|h| t_nroma.contains(h)));

    // Damerau-Levenshtein <= 1 handles exact, substitution, insertion, deletion, transposition.
    assert_eq!(damerau_levenshtein_within("norma", "norma", 1), Some(0));
    assert_eq!(damerau_levenshtein_within("norma", "nroma", 1), Some(1));
    assert_eq!(damerau_levenshtein_within("norma", "norm", 1), Some(1));
    assert_eq!(damerau_levenshtein_within("norma", "normas", 1), Some(1));
    assert_eq!(damerau_levenshtein_within("norma", "normx", 1), Some(1));
    assert_eq!(damerau_levenshtein_within("norma", "nromx", 1), None);
    assert_eq!(damerau_levenshtein_within("norma", "nromx", 2), Some(2));
    assert!(is_within_edit_distance_1("海镜台", "海镜台"));
    assert!(is_within_edit_distance_1("海镜台", "海台镜"));
    assert!(!is_within_edit_distance_1("海镜台", "调试器"));
}

#[test]
fn tokenize_query_into_matches_tokenize_query_and_tracks_parent_ownership() {
    let samples = [
        "",
        "127.0.0.1:19420",
        "snapshot_engine 198.51.100.77:22000",
        "/srv/fixture/Workspaces/norma/crates/norma-core/src/redact.rs",
        "ops-plugin-hub.internal:9306",
        "海镜台节点确定性三层编译内核",
        "Antigravity内核 19420端口",
        "虹镜头 / IR = Cove 7 Iris",
        "１２７．０．０．１：１９４２０　Ｎｏｒｍａ",
        "getHTTPResponse NormaCoreEngine e6e5ce2",
        "中",
        "内存 内核",
        "norma-eval norma",
        "127.0.0.1:19420 19420",
        "café naïve résumé über",
        "a0 b1 c2 d3 e4 f5 g6 h7 i8 j9 k0 l1 m2 n3 o4 p5 q6 r7 s8 t9 u0 v1 w2 x3 y4 z5",
    ];

    let mut scratch = QueryTokenScratch::default();
    for q in samples {
        let expected = tokenize_query(q);
        tokenize_query_into(q, &mut scratch);
        let got: Vec<TokenizedTerm> = scratch
            .terms()
            .iter()
            .map(|t| TokenizedTerm {
                hash: t.hash,
                text: scratch.term_text(t).to_owned(),
                kind: t.kind,
                weight_milli: t.weight_milli,
                tf: t.tf,
            })
            .collect();
        assert_eq!(got, expected, "parity mismatch for query {q:?}");
    }

    // Verify decomposed sub-tokens carry parent_exact_idx, while standalone tokens clear it.
    tokenize_query_into("127.0.0.1:19420", &mut scratch);
    let ip_full_idx = scratch
        .terms()
        .iter()
        .position(|t| scratch.term_text(t) == "127.0.0.1:19420")
        .expect("full ip:port");
    let ip_sub = scratch
        .terms()
        .iter()
        .find(|t| scratch.term_text(t) == "127.0.0.1")
        .expect("sub ip");
    assert_eq!(usize::from(ip_sub.parent_exact_idx), ip_full_idx);

    tokenize_query_into("norma-eval norma", &mut scratch);
    let standalone_norma = scratch
        .terms()
        .iter()
        .find(|t| scratch.term_text(t) == "norma")
        .expect("norma");
    assert_eq!(standalone_norma.parent_exact_idx, NO_PARENT_IDX);

    // Verify CJK trigram span ownership on 3+ char run vs 2-char standalone run.
    tokenize_query_into("海镜台节点", &mut scratch);
    let tri = scratch
        .terms()
        .iter()
        .find(|t| t.kind == TokenKind::CjkTrigram)
        .expect("trigram");
    let bi = scratch
        .terms()
        .iter()
        .find(|t| t.kind == TokenKind::CjkBigram)
        .expect("bigram");
    assert_ne!(tri.cjk_tri_span, NO_PARENT_IDX);
    assert_eq!(bi.cjk_tri_span, tri.cjk_tri_span);

    tokenize_query_into("海镜", &mut scratch);
    let bi2 = scratch
        .terms()
        .iter()
        .find(|t| t.kind == TokenKind::CjkBigram)
        .expect("standalone bigram");
    assert_eq!(bi2.cjk_tri_span, NO_PARENT_IDX);

    // Verify pure-ASCII char trigram fast path matches fullwidth Unicode path bit-for-bit.
    assert_eq!(
        extract_char_trigrams("Norma"),
        extract_char_trigrams("Ｎｏｒｍａ")
    );
    assert_eq!(extract_char_trigrams("a"), extract_char_trigrams("ａ"));
    assert_eq!(extract_char_trigrams("ab"), extract_char_trigrams("ａｂ"));
}

#[test]
fn doc_scratch_fts_embed_and_cjk_unigram_cap_invariants() {
    // Single-char CJK doc keeps its unigram in `fts_index_text`; multi-char CJK doc omits unigrams.
    assert_eq!(fts_index_text("虹"), "虹 虹");
    let multi = fts_index_text("海镜台");
    assert!(multi.starts_with("海镜台 "));
    assert!(multi.contains("海镜"));
    assert!(multi.contains("镜台"));
    assert!(multi.contains("海镜台 "));
    assert!(
        !multi
            .split_whitespace()
            .skip(1)
            .any(|tok| tok == "海" || tok == "镜" || tok == "台"),
        "multi-char CJK FTS expansion must not emit bare unigrams: {multi:?}"
    );

    // Fullwidth ASCII normalization (both pure fullwidth and mixed halfwidth+fullwidth) matches halfwidth expansion.
    assert_eq!(
        fts_index_text("１２７．０．０．１：１９４２０"),
        fts_index_text("127.0.0.1:19420")
    );
    assert_eq!(
        fts_index_text("海镜台 127.0.0.1：19420"),
        fts_index_text("海镜台 127.0.0.1:19420")
    );

    // Long CJK document caps distinct CJK unigrams at `MAX_DOC_CJK_UNIGRAMS` (64).
    let long_cjk: String = (0x4E00u32..0x4E60u32).filter_map(char::from_u32).collect();
    let doc_terms = tokenize_document(&long_cjk);
    let unigram_count = doc_terms
        .iter()
        .filter(|t| t.kind == TokenKind::CjkUnigram)
        .count();
    assert_eq!(unigram_count, MAX_DOC_CJK_UNIGRAMS);

    // Verify `for_each_embed_feature` matches exact feature stream over `tokenize_document`.
    let sample =
        "海镜台节点 NormaCore port19420 127.0.0.1:19420 /etc/norma/cfg.toml HTTPServer E6E5ce2";
    let mut streamed = Vec::new();
    for_each_embed_feature(sample, |h, w| streamed.push((h, w.to_bits())));
    let mut expected = Vec::new();
    for term in tokenize_document(sample) {
        expected.push((term.hash, (f32::from(term.weight_milli) / 1000.0).to_bits()));
        if matches!(
            term.kind,
            TokenKind::SubToken | TokenKind::SepFolded | TokenKind::ExactCompound
        ) && term.text.is_ascii()
            && term.text.len() >= 3
            && term.text.len() <= 32
        {
            for_each_char_trigram(&term.text, |tri| expected.push((tri, 0.55f32.to_bits())));
        }
    }
    assert_eq!(streamed, expected);

    // Verify re-entrant call inside `for_each_embed_feature` callback does not panic.
    let mut nested_seen = 0usize;
    for_each_embed_feature("norma core", |_, _| {
        if nested_seen == 0 {
            assert!(!tokenize_document("reentrant test").is_empty());
        }
        nested_seen += 1;
    });
    assert!(nested_seen > 0);

    // Verify plain word, acronym, camelCase, alpha-digit, and hex SHA edge cases.
    let edge_terms = tokenize_document("HTTP HTTPServer port19420 v2 E6E5ce2");
    let texts: Vec<&str> = edge_terms.iter().map(|t| t.text.as_str()).collect();
    assert!(texts.contains(&"http"));
    assert!(texts.contains(&"httpserver"));
    assert!(texts.contains(&"server"));
    assert!(texts.contains(&"port19420"));
    assert!(texts.contains(&"port"));
    assert!(texts.contains(&"19420"));
    assert!(texts.contains(&"v2"));
    assert!(texts.contains(&"e6e5ce2"));
    assert!(!texts.contains(&"ce2"));
}

#[test]
fn english_inflection_stem_normalizes_common_suffixes_without_touching_symbols_or_cjk() {
    let mut buf = [0u8; 40];
    assert_eq!(stem_english_inflection("painted", &mut buf), Some("paint"));
    assert_eq!(stem_english_inflection("painting", &mut buf), Some("paint"));
    assert_eq!(stem_english_inflection("paints", &mut buf), Some("paint"));
    assert_eq!(
        stem_english_inflection("sunrises", &mut buf),
        Some("sunrise")
    );
    assert_eq!(stem_english_inflection("studies", &mut buf), Some("study"));
    assert_eq!(stem_english_inflection("studied", &mut buf), Some("study"));
    assert_eq!(stem_english_inflection("stopped", &mut buf), Some("stop"));
    assert_eq!(stem_english_inflection("watches", &mut buf), Some("watch"));
    assert_eq!(stem_english_inflection("status", &mut buf), None);
    assert_eq!(stem_english_inflection("e6e5ce2", &mut buf), None);
    assert_eq!(stem_english_inflection("bind_addr", &mut buf), None);
    assert_eq!(stem_english_inflection("@blob:b3:abc", &mut buf), None);
    assert_eq!(stem_english_inflection("海镜台", &mut buf), None);
}
