use super::{find_high_entropy_spans, has_high_entropy_spans, shannon_entropy};
use crate::budget::{
    KnapsackItem, MAX_BUDGET_TOKENS, MIN_BUDGET_TOKENS, estimate_tokens, select_knapsack,
};
use crate::redact::Redactor;
use crate::tokenize::{
    damerau_levenshtein_within, is_cjk_char, is_within_edit_distance_1, normalize_fullwidth_char,
    tokenize_query,
};

struct SplitMix64(u64);

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    fn range_usize(&mut self, lo: usize, hi_inclusive: usize) -> usize {
        debug_assert!(lo <= hi_inclusive);
        lo + self.next_usize(hi_inclusive - lo + 1)
    }

    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }
}

fn gen_ascii_word(rng: &mut SplitMix64, min_len: usize, max_len: usize) -> String {
    let len = rng.range_usize(min_len, max_len);
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        let b = b'a' + (rng.next_usize(26) as u8);
        out.push(b as char);
    }
    out
}

fn gen_cjk_string(rng: &mut SplitMix64, min_chars: usize, max_chars: usize) -> String {
    let len = rng.range_usize(min_chars, max_chars);
    let mut out = String::with_capacity(len * 3);
    for _ in 0..len {
        let cp = 0x4E00u32 + ((rng.next_u64() as u32) % 20_902);
        if let Some(ch) = char::from_u32(cp) {
            out.push(ch);
        }
    }
    out
}

fn gen_high_entropy_base64(rng: &mut SplitMix64, len: usize) -> String {
    let mut alphabet = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(len);
    while out.len() < len {
        for i in (1..alphabet.len()).rev() {
            let j = rng.next_usize(i + 1);
            alphabet.swap(i, j);
        }
        for &b in &alphabet {
            if out.len() == len {
                break;
            }
            out.push(b as char);
        }
    }
    out
}

fn gen_hex_string(rng: &mut SplitMix64, len: usize) -> String {
    let mut alphabet = *b"0123456789abcdef";
    let mut out = String::with_capacity(len);
    while out.len() < len {
        for i in (1..alphabet.len()).rev() {
            let j = rng.next_usize(i + 1);
            alphabet.swap(i, j);
        }
        for &b in &alphabet {
            if out.len() == len {
                break;
            }
            out.push(b as char);
        }
    }
    out
}

fn gen_contextual_hex(rng: &mut SplitMix64, hex_len: usize) -> String {
    let hex = gen_hex_string(rng, hex_len);
    let mut out = String::with_capacity(hex_len + 16);
    out.push_str("hmac_");
    out.push_str("token=");
    out.push_str(&hex);
    out
}

fn capitalize_ascii(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => {
            let mut out = String::with_capacity(word.len());
            out.push(first.to_ascii_uppercase());
            out.push_str(chars.as_str());
            out
        }
        None => String::new(),
    }
}

fn gen_benign_token(rng: &mut SplitMix64) -> String {
    match rng.next_usize(8) {
        0 => {
            let a = gen_hex_string(rng, 8);
            let b = gen_hex_string(rng, 4);
            let c = gen_hex_string(rng, 3);
            let d = gen_hex_string(rng, 3);
            let e = gen_hex_string(rng, 12);
            format!("{a}-{b}-4{c}-8{d}-{e}")
        }
        1 => {
            const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
            let mut out = String::with_capacity(26);
            for _ in 0..26 {
                out.push(CROCKFORD[rng.next_usize(32)] as char);
            }
            out
        }
        2 => format!("sha256:{}", gen_hex_string(rng, 64)),
        3 => format!("b3:{}", gen_hex_string(rng, 64)),
        4 => format!(
            "v{}.{}.{}",
            rng.range_usize(0, 9),
            rng.range_usize(0, 29),
            rng.range_usize(0, 99)
        ),
        5 => format!(
            "/var/lib/norma/{}/{}.rs",
            gen_ascii_word(rng, 4, 8),
            gen_ascii_word(rng, 4, 10)
        ),
        6 => format!(
            "{}_{}_{}",
            gen_ascii_word(rng, 3, 7),
            gen_ascii_word(rng, 3, 7),
            gen_ascii_word(rng, 3, 7)
        ),
        _ => format!(
            "{}{}{}",
            gen_ascii_word(rng, 3, 6),
            capitalize_ascii(&gen_ascii_word(rng, 3, 6)),
            capitalize_ascii(&gen_ascii_word(rng, 3, 6))
        ),
    }
}

fn norma_bm25_idf(doc_count: f64, doc_freq: f64) -> f64 {
    (1.0 + (doc_count - doc_freq + 0.5).max(0.0) / (doc_freq + 0.5))
        .ln()
        .max(0.15)
}

fn norma_bm25_term_score(idf: f64, tf: f64, dl: f64, avg_dl: f64) -> f64 {
    idf * ((tf * 2.2) / (tf + 0.6 + dl * (0.6 / avg_dl)))
}

#[test]
fn proptest_entropy_bounds_and_cjk_char_boundary_safety() {
    let mut rng = SplitMix64::new(0x5EED_E170_0001_u64);

    for case in 0..300usize {
        let mut parts: Vec<String> = Vec::new();
        let mode = case % 3;

        let word_count = rng.range_usize(1, 6);
        for _ in 0..word_count {
            match mode {
                0 => parts.push(gen_ascii_word(&mut rng, 3, 12)),
                1 => parts.push(gen_cjk_string(&mut rng, 2, 8)),
                _ => {
                    if rng.next_bool() {
                        parts.push(gen_ascii_word(&mut rng, 3, 10));
                    } else {
                        parts.push(gen_cjk_string(&mut rng, 2, 6));
                    }
                }
            }
        }

        if rng.next_bool() {
            parts.push(gen_benign_token(&mut rng));
        }
        if rng.next_bool() {
            if rng.next_bool() {
                let len = rng.range_usize(28, 56);
                parts.push(gen_high_entropy_base64(&mut rng, len));
            } else {
                let len = rng.range_usize(40, 64);
                parts.push(gen_contextual_hex(&mut rng, len));
            }
        }
        if mode != 0 && rng.next_bool() {
            parts.push(gen_cjk_string(&mut rng, 1, 5));
        }

        let sep = if mode == 1 && rng.next_bool() {
            "\u{3000}"
        } else {
            " "
        };
        let s = parts.join(sep);

        let ent_first = shannon_entropy(&s);
        let ent_second = shannon_entropy(&s);
        assert!(
            ent_first.is_finite() && (0.0..=8.0).contains(&ent_first),
            "case {case}: shannon_entropy out of [0.0, 8.0]: {ent_first}"
        );
        assert_eq!(
            ent_first.to_bits(),
            ent_second.to_bits(),
            "case {case}: shannon_entropy must be deterministic"
        );

        let spans = find_high_entropy_spans(&s);
        let spans_repeat = find_high_entropy_spans(&s);
        assert_eq!(
            spans, spans_repeat,
            "case {case}: find_high_entropy_spans must be deterministic"
        );
        assert_eq!(
            has_high_entropy_spans(&s),
            !spans.is_empty(),
            "case {case}: has_high_entropy_spans disagreed with find_high_entropy_spans"
        );

        let mut prev_hi: Option<usize> = None;
        for &(lo, hi) in &spans {
            assert!(
                lo < hi && hi <= s.len(),
                "case {case}: invalid span ({lo}, {hi}) for len {}",
                s.len()
            );
            assert!(
                s.is_char_boundary(lo),
                "case {case}: span start {lo} is not a UTF-8 char boundary"
            );
            assert!(
                s.is_char_boundary(hi),
                "case {case}: span end {hi} is not a UTF-8 char boundary"
            );
            if let Some(prev) = prev_hi {
                assert!(
                    lo >= prev,
                    "case {case}: spans not sorted/non-overlapping: prev_hi={prev}, lo={lo}"
                );
            }
            assert!(s.get(lo..hi).is_some());
            prev_hi = Some(hi);
        }
    }
}

#[test]
fn proptest_bilingual_cjk_en_typo_tolerance() {
    let mut rng = SplitMix64::new(0x5EED_C1A0_0002_u64);

    for case in 0..300usize {
        let mut word_bytes = gen_ascii_word(&mut rng, 5, 14).into_bytes();
        let edit_kind = case % 4;

        let mutated = match edit_kind {
            0 => {
                let mut m = word_bytes.clone();
                let idx = rng.next_usize(m.len());
                let delta = 1u8 + (rng.next_usize(25) as u8);
                m[idx] = b'a' + ((m[idx] - b'a' + delta) % 26);
                String::from_utf8(m).unwrap_or_default()
            }
            1 => {
                let mut m = word_bytes.clone();
                let idx = rng.next_usize(m.len());
                m.remove(idx);
                String::from_utf8(m).unwrap_or_default()
            }
            2 => {
                let mut m = word_bytes.clone();
                let idx = rng.next_usize(m.len() + 1);
                let ch = b'a' + (rng.next_usize(26) as u8);
                m.insert(idx, ch);
                String::from_utf8(m).unwrap_or_default()
            }
            _ => {
                let idx = rng.next_usize(word_bytes.len() - 1);
                if word_bytes[idx] == word_bytes[idx + 1] {
                    word_bytes[idx + 1] = b'a' + ((word_bytes[idx + 1] - b'a' + 1) % 26);
                }
                let mut m = word_bytes.clone();
                m.swap(idx, idx + 1);
                String::from_utf8(m).unwrap_or_default()
            }
        };

        let word = String::from_utf8(word_bytes).unwrap_or_default();

        assert!(
            damerau_levenshtein_within(&word, &mutated, 1).is_some(),
            "case {case}: expected DL<=1 for kind={edit_kind} ({word:?} vs {mutated:?})"
        );
        assert!(
            damerau_levenshtein_within(&mutated, &word, 1).is_some(),
            "case {case}: expected symmetric DL<=1 for kind={edit_kind} ({mutated:?} vs {word:?})"
        );
        assert!(
            damerau_levenshtein_within(&word, &mutated, 2).is_some(),
            "case {case}: expected DL<=2 for kind={edit_kind} ({word:?} vs {mutated:?})"
        );

        if edit_kind < 3 {
            assert!(
                is_within_edit_distance_1(&word, &mutated),
                "case {case}: expected edit_distance_1 for kind={edit_kind} ({word:?} vs {mutated:?})"
            );
            assert!(
                is_within_edit_distance_1(&mutated, &word),
                "case {case}: expected symmetric edit_distance_1 for kind={edit_kind}"
            );
        }

        let digit_offset = rng.next_usize(10) as u32;
        let fw_digit = char::from_u32(0xFF10 + digit_offset).unwrap_or('０');
        let ascii_digit = char::from_u32(u32::from(b'0') + digit_offset).unwrap_or('0');
        assert_eq!(
            normalize_fullwidth_char(fw_digit),
            ascii_digit,
            "case {case}: fullwidth digit {fw_digit} did not normalize to {ascii_digit}"
        );

        let upper_offset = rng.next_usize(26) as u32;
        let fw_upper = char::from_u32(0xFF21 + upper_offset).unwrap_or('Ａ');
        let ascii_upper = char::from_u32(u32::from(b'A') + upper_offset).unwrap_or('A');
        let norm_upper = normalize_fullwidth_char(fw_upper);
        assert!(
            norm_upper.is_ascii() && norm_upper.eq_ignore_ascii_case(&ascii_upper),
            "case {case}: fullwidth letter {fw_upper} normalized to unexpected char {norm_upper:?}"
        );

        let cjk_part = gen_cjk_string(&mut rng, 2, 6);
        let en_part = gen_ascii_word(&mut rng, 4, 10);
        let query = format!("{cjk_part} {en_part} {fw_upper}{fw_digit}");

        let tokens = tokenize_query(&query);
        let tokens_repeat = tokenize_query(&query);
        assert!(
            !tokens.is_empty(),
            "case {case}: tokenize_query returned empty for {query:?}"
        );
        assert_eq!(
            tokens, tokens_repeat,
            "case {case}: tokenize_query must be deterministic"
        );
        assert!(
            tokens.iter().any(|tok| tok.text.chars().any(is_cjk_char)),
            "case {case}: expected at least one CJK token from {query:?}"
        );
    }
}

#[test]
fn proptest_high_idf_rare_term_dominance_over_low_idf_distractors() {
    let mut rng = SplitMix64::new(0x5EED_1DF0_0003_u64);

    for case in 0..250usize {
        let n = rng.range_usize(50, 5_000);
        let df_rare = rng.range_usize(1, 5);
        let df_common = rng.range_usize(n / 4, n);

        let idf_rare = norma_bm25_idf(n as f64, df_rare as f64);
        let idf_common = norma_bm25_idf(n as f64, df_common as f64);

        assert!(
            idf_rare.is_finite() && idf_common.is_finite(),
            "case {case}: non-finite IDF values"
        );
        assert!(
            idf_common >= 0.15,
            "case {case}: IDF floor violated: {idf_common}"
        );
        assert!(
            idf_rare > idf_common,
            "case {case}: rare IDF ({idf_rare}) must strictly exceed common IDF ({idf_common})"
        );

        let tf = rng.range_usize(1, 8) as f64;
        let avg_dl = rng.range_usize(20, 500) as f64;
        let dl = rng.range_usize(10, 1_000) as f64;

        let score_rare = norma_bm25_term_score(idf_rare, tf, dl, avg_dl);
        let score_common = norma_bm25_term_score(idf_common, tf, dl, avg_dl);

        assert!(
            score_rare > score_common,
            "case {case}: rare-term BM25 ({score_rare}) must strictly outscore common distractor ({score_common})"
        );

        let exact_weight_milli = rng.range_usize(1_000, 3_000) as f64;
        let subtoken_weight_milli = rng.range_usize(200, 999) as f64;

        let exact_compound_score = score_rare * (exact_weight_milli / 1_000.0) * 2.5;
        let subtoken_distractor_score = score_common * (subtoken_weight_milli / 1_000.0);
        let subtoken_same_idf_score = score_rare * (subtoken_weight_milli / 1_000.0);

        assert!(
            exact_compound_score > subtoken_distractor_score,
            "case {case}: exact compound score must dominate subtoken distractor"
        );
        assert!(
            exact_compound_score > subtoken_same_idf_score,
            "case {case}: exact compound score must dominate same-IDF subtoken"
        );
    }
}

#[test]
fn proptest_strict_token_and_entropy_budget_compliance() {
    let mut rng = SplitMix64::new(0x5EED_B0D6_0004_u64);
    let redactor = Redactor::default();

    for case in 0..300usize {
        let budget = rng.range_usize(MIN_BUDGET_TOKENS as usize, MAX_BUDGET_TOKENS as usize) as u32;
        let candidate_count = rng.range_usize(4, 18);

        let mut texts: Vec<String> = Vec::with_capacity(candidate_count);
        let mut items: Vec<KnapsackItem> = Vec::with_capacity(candidate_count);
        for idx in 0..candidate_count {
            let mut segments = Vec::new();
            let seg_count = rng.range_usize(2, 6);
            for _ in 0..seg_count {
                match rng.next_usize(4) {
                    0 => segments.push(gen_ascii_word(&mut rng, 4, 12)),
                    1 => segments.push(gen_cjk_string(&mut rng, 2, 7)),
                    2 => segments.push(gen_benign_token(&mut rng)),
                    _ => {
                        let tok = if rng.next_bool() {
                            let len = rng.range_usize(32, 52);
                            gen_high_entropy_base64(&mut rng, len)
                        } else {
                            let len = rng.range_usize(40, 64);
                            gen_contextual_hex(&mut rng, len)
                        };
                        segments.push(tok);
                    }
                }
            }

            let raw_text = segments.join(" ");
            let redacted = redactor.redact_text(&raw_text);
            let redacted_repeat = redactor.redact_text(&raw_text);
            assert_eq!(
                redacted, redacted_repeat,
                "case {case} cand {idx}: redaction must be deterministic"
            );
            assert!(
                !has_high_entropy_spans(&redacted),
                "case {case} cand {idx}: redaction left high-entropy spans in {redacted:?}"
            );

            let tokens = estimate_tokens(&redacted);
            let tokens_repeat = estimate_tokens(&redacted);
            assert_eq!(
                tokens, tokens_repeat,
                "case {case} cand {idx}: estimate_tokens must be deterministic"
            );
            assert!(
                (tokens as usize) <= redacted.len().saturating_add(4),
                "case {case} cand {idx}: estimate_tokens ({tokens}) exceeded byte bound"
            );

            let gain_micro = rng.range_usize(1, 10_000) as u64;
            items.push(KnapsackItem {
                index: idx,
                gain_micro,
                tokens,
                mandatory: false,
            });
            texts.push(redacted);
        }

        let selected_a = select_knapsack(&items, budget);
        let selected_b = select_knapsack(&items, budget);
        assert_eq!(
            selected_a, selected_b,
            "case {case}: select_knapsack must be deterministic"
        );

        let used_tokens: u32 = selected_a
            .iter()
            .map(|&idx| items[idx].tokens)
            .fold(0u32, u32::saturating_add);
        assert!(
            used_tokens <= budget,
            "case {case}: selected tokens ({used_tokens}) exceeded budget ({budget})"
        );

        let combined = selected_a
            .iter()
            .map(|&idx| texts[idx].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !has_high_entropy_spans(&combined),
            "case {case}: combined packed context contained high-entropy spans"
        );
    }
}
