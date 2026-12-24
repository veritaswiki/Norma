use std::borrow::Cow;

use super::contains_any;
use super::cues::{contains_bytes_icase, contains_phrase_bounded_icase, strip_few_shot_wrapper};
use super::text_guards::{
    has_first_person_user_voice, has_third_person_reference, looks_like_code_or_legal_text,
    strip_quoted_segments,
};

fn sanitize_preference_query(query: &str) -> Option<(Cow<'_, str>, super::QueryIntent)> {
    let clean = strip_few_shot_wrapper(query);
    let trimmed = clean.trim();
    if trimmed.is_empty() || looks_like_code_or_legal_text(trimmed) {
        return None;
    }
    let intent = super::classify_query_intent(trimmed);
    if matches!(
        intent,
        super::QueryIntent::AbstentionCheck
            | super::QueryIntent::InContextClassification
            | super::QueryIntent::LongDocumentSummary
            | super::QueryIntent::TemporalReasoning
    ) {
        return None;
    }
    let unquoted = strip_quoted_segments(trimmed);
    if unquoted.trim().is_empty() {
        return None;
    }
    let owned = match unquoted {
        Cow::Borrowed(s) => Cow::Owned(s.to_owned()),
        Cow::Owned(s) => Cow::Owned(s),
    };
    Some((owned, intent))
}

fn has_past_tense_did_word(bytes: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 3 <= bytes.len() {
        if let Some(win) = bytes.get(i..i + 3)
            && win.eq_ignore_ascii_case(b"did")
        {
            let left_ok = i == 0 || !bytes.get(i - 1).is_some_and(u8::is_ascii_alphanumeric);
            let right_ok = i + 3 == bytes.len()
                || bytes
                    .get(i + 3)
                    .is_some_and(|&b| !b.is_ascii_alphanumeric() && b != b'\'');
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn has_second_person_or_imperative_advisory_en(s: &str, bytes: &[u8]) -> bool {
    if has_past_tense_did_word(bytes) {
        return false;
    }
    const DIRECT_ADVISORY_EN: &[&[u8]] = &[
        b"do you recommend",
        b"would you recommend",
        b"can you recommend",
        b"could you recommend",
        b"do you suggest",
        b"would you suggest",
        b"can you suggest",
        b"could you suggest",
        b"any recommendations",
        b"any suggestions",
        b"any advice",
        b"any ideas",
    ];
    if DIRECT_ADVISORY_EN
        .iter()
        .any(|pat| contains_phrase_bounded_icase(bytes, pat))
    {
        return true;
    }
    let lower_head = s.trim_start();
    const IMPERATIVE_STARTS: &[&str] = &[
        "recommend ",
        "suggest ",
        "please recommend ",
        "please suggest ",
        "give some advice",
        "give some ideas",
    ];
    IMPERATIVE_STARTS.iter().any(|pfx| {
        lower_head
            .get(..pfx.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(pfx))
    })
}

#[must_use]
pub fn has_open_preference_advisory_cues(query: &str) -> bool {
    let Some((clean, _)) = sanitize_preference_query(query) else {
        return false;
    };
    let s = clean.as_ref();
    let bytes = s.as_bytes();
    let has_fp = has_first_person_user_voice(s);
    let has_tp = has_third_person_reference(s);
    if has_tp && !has_fp {
        return false;
    }
    let has_past_did = has_past_tense_did_word(bytes);

    // Self-contained first-person advisory phrases
    const SELF_ADVISORY_EN: &[&[u8]] = &[
        b"match my",
        b"matches my",
        b"fit my",
        b"fits my",
        b"suit me",
        b"suits me",
        b"what should i",
        b"which should i",
        b"what could i",
        b"where should i",
        b"help me choose",
        b"help me decide",
        b"help me pick",
        b"would i like",
        b"would i enjoy",
        b"based on my preferences",
        b"based on my tastes",
        b"tailored to my",
        b"tailored for me",
        b"personalized for me",
        b"personalised for me",
        b"align with my",
        b"aligned with my",
        b"aligns with my",
    ];
    if !has_past_did
        && SELF_ADVISORY_EN
            .iter()
            .any(|pat| contains_phrase_bounded_icase(bytes, pat))
    {
        return true;
    }

    // General advisory phrases require first-person voice OR explicit 2nd-person/imperative framing,
    // and must not be past-tense factual reporting ("What book did Alice recommend?", "What did the doctor suggest?").
    const GENERAL_ADVISORY_EN: &[&[u8]] = &[
        b"recommend",
        b"recommendation",
        b"recommendations",
        b"suggest",
        b"suggestion",
        b"suggestions",
        b"suggest new ideas",
        b"new ideas",
        b"tailored",
        b"personalized",
        b"personalised",
        b"align with",
        b"aligned with",
        b"aligns with",
        b"any advice",
        b"need some advice",
        b"advice for",
        b"advice on",
        b"any ideas",
        b"ideas for",
        b"tips for",
    ];
    let has_general_en = GENERAL_ADVISORY_EN
        .iter()
        .any(|pat| contains_phrase_bounded_icase(bytes, pat));
    if has_general_en
        && !has_past_did
        && (has_fp || has_second_person_or_imperative_advisory_en(s, bytes))
    {
        return true;
    }

    if has_fp
        && !has_past_did
        && (contains_phrase_bounded_icase(bytes, b"for me")
            || contains_phrase_bounded_icase(bytes, b"my preferences")
            || contains_phrase_bounded_icase(bytes, b"my tastes"))
        && (contains_phrase_bounded_icase(bytes, b"idea")
            || contains_phrase_bounded_icase(bytes, b"option")
            || contains_phrase_bounded_icase(bytes, b"options")
            || contains_phrase_bounded_icase(bytes, b"plan")
            || contains_phrase_bounded_icase(bytes, b"pick")
            || contains_phrase_bounded_icase(bytes, b"choose")
            || contains_phrase_bounded_icase(bytes, b"best")
            || contains_phrase_bounded_icase(bytes, b"good"))
    {
        return true;
    }

    if !s.is_ascii() {
        const SELF_REC_ZH: &[&str] = &[
            "适合我",
            "符合我",
            "贴合我",
            "量身定制",
            "为我定制",
            "帮我选",
            "帮我挑",
            "给我一些想法",
            "给我点灵感",
            "给点建议",
            "我应该选",
            "我该选",
            "合我口味",
            "根据我的偏好",
            "结合我的习惯",
            "按我的喜好",
            "推荐给我",
            "给我推荐",
            "为我推荐",
            "帮我推荐",
            "建议我",
        ];
        if contains_any(s, SELF_REC_ZH) {
            return true;
        }
        let zh_past_report = s.contains("推荐了") || s.contains("建议了");
        const GENERAL_REC_ZH: &[&str] = &["推荐", "建议"];
        const DIRECT_ZH: &[&str] = &[
            "你推荐",
            "你能推荐",
            "可以推荐",
            "请推荐",
            "推荐一下",
            "推荐几个",
            "推荐一些",
            "有什么推荐",
            "有啥推荐",
            "求推荐",
            "你建议",
            "有什么建议",
            "请建议",
        ];
        if !zh_past_report
            && contains_any(s, GENERAL_REC_ZH)
            && (has_fp || contains_any(s, DIRECT_ZH))
        {
            return true;
        }
    }
    false
}

#[must_use]
pub fn has_evolution_reason_cues(query: &str) -> bool {
    let Some((clean, _)) = sanitize_preference_query(query) else {
        return false;
    };
    let s = clean.as_ref();
    let bytes = s.as_bytes();
    let has_fp = has_first_person_user_voice(s);
    if !has_fp {
        return false;
    }

    const CHANGE_EN: &[&[u8]] = &[
        b"used to",
        b"switched to",
        b"switched from",
        b"switch to",
        b"switch from",
        b"switching to",
        b"switching from",
        b"no longer",
        b"changed my mind",
        b"change my mind",
        b"trying to avoid",
        b"can't stand",
        b"cannot stand",
        b"stop",
        b"stopped",
        b"quit",
        b"give up",
        b"gave up",
        b"cut out",
        b"cut back",
        b"drop",
        b"dropped",
        b"return to",
        b"returned to",
        b"evolve",
        b"evolved",
        b"evolution",
        b"shift",
        b"shifted",
        b"changed",
        b"change",
        b"avoid",
        b"prefer",
        b"preference",
        b"preferences",
        b"habit",
        b"habits",
        b"diet",
        b"allergic",
        b"dislike",
        b"hate",
    ];
    const REASON_EN: &[&[u8]] = &[
        b"why did i",
        b"why do i",
        b"why have i",
        b"reason behind",
        b"reason why i",
        b"reason i",
        b"what made me",
        b"how did my",
        b"how has my",
        b"evolution of my",
        b"history of my",
    ];
    let has_reason_en = REASON_EN
        .iter()
        .any(|pat| contains_phrase_bounded_icase(bytes, pat));
    let has_change_en = CHANGE_EN
        .iter()
        .any(|pat| contains_phrase_bounded_icase(bytes, pat));
    if has_reason_en && has_change_en {
        return true;
    }

    if !s.is_ascii() {
        const REASON_ZH: &[&str] = &[
            "为什么",
            "为何",
            "什么原因",
            "原因是什么",
            "背后的原因",
            "出于什么原因",
            "怎么会",
            "怎么就",
            "怎么变",
            "如何演变",
            "变化历程",
            "前后变化",
            "演变",
        ];
        const CHANGE_ZH: &[&str] = &[
            "改喝",
            "改吃",
            "改用",
            "改成",
            "换成",
            "转用",
            "转向",
            "不再",
            "放弃",
            "戒",
            "改变主意",
            "改了主意",
            "以前",
            "原来",
            "曾经",
            "偏好",
            "口味",
            "习惯",
            "喜好",
            "讨厌",
            "避免",
            "受不了",
            "转变",
            "变",
        ];
        if contains_any(s, REASON_ZH) && contains_any(s, CHANGE_ZH) {
            return true;
        }
    }
    false
}

#[must_use]
pub fn has_preference_query_cues(query: &str) -> bool {
    if has_open_preference_advisory_cues(query) || has_evolution_reason_cues(query) {
        return true;
    }
    let Some((clean, _)) = sanitize_preference_query(query) else {
        return false;
    };
    let s = clean.as_ref();
    let bytes = s.as_bytes();
    let has_fp = has_first_person_user_voice(s);
    if !has_fp {
        return false;
    }
    const PREF_TOPIC_EN: &[&[u8]] = &[
        b"prefer",
        b"preference",
        b"preferences",
        b"favorite",
        b"favourite",
        b"allerg",
        b"used to",
        b"switched to",
        b"switched from",
        b"no longer",
        b"changed my mind",
        b"trying to avoid",
        b"can't stand",
        b"cannot stand",
        b"dislike",
        b"hate",
        b"avoid",
        b"dietary",
        b"vegan",
        b"vegetarian",
    ];
    if PREF_TOPIC_EN.iter().any(|pat| {
        if *pat == b"allerg" {
            contains_bytes_icase(bytes, pat)
        } else {
            contains_phrase_bounded_icase(bytes, pat)
        }
    }) {
        return true;
    }
    if !s.is_ascii() {
        const PREF_TOPIC_ZH: &[&str] = &[
            "喜欢",
            "偏好",
            "最爱",
            "口味",
            "喜好",
            "习惯",
            "忌口",
            "过敏",
            "素食",
            "讨厌",
            "受不了",
            "不再",
            "改喝",
            "改吃",
            "改用",
            "换成",
            "改变主意",
            "尽量避免",
            "以前喜欢",
            "原来喜欢",
        ];
        if contains_any(s, PREF_TOPIC_ZH) {
            return true;
        }
    }
    false
}
