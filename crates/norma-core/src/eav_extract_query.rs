use crate::fxhash::FxHashSet;

use super::{ExtractedEavFact, canonicalize_eav_key, clean_value};

const USER_BACKGROUND_MARKERS: &[(&str, &str, bool)] = &[
    ("i am allergic to ", "allergies", false),
    ("i'm allergic to ", "allergies", false),
    ("allergy to ", "allergies", false),
    ("i am learning ", "language_learning", false),
    ("i'm learning ", "language_learning", false),
    ("practicing ", "language_learning", false),
    ("my favorite ", "favorite_pref", false),
    ("my favourite ", "favorite_pref", false),
    ("i prefer ", "preference", false),
    ("i avoid ", "preference", false),
    ("i really enjoy ", "hobby", false),
    ("is almost full", "resource_constraint", true),
    ("running low on ", "resource_constraint", false),
    ("running out of ", "resource_constraint", false),
];

fn expand_clause_left(body: &str, body_lower: &str, marker_pos: usize) -> usize {
    let prefix = body_lower.get(..marker_pos).unwrap_or("");
    let mut start = 0usize;
    for sep in [" and ", " but ", ", ", "; "] {
        if let Some(p) = prefix.rfind(sep) {
            start = start.max(p + sep.len());
        }
    }
    if body.is_char_boundary(start) {
        start
    } else {
        marker_pos
    }
}

pub(super) fn extract_user_background(
    body: &str,
    body_lower: &str,
    speaker_role: &str,
    abs_start: usize,
    abs_end: usize,
    anchor_day: Option<i32>,
    out: &mut Vec<ExtractedEavFact>,
) {
    if speaker_role.eq_ignore_ascii_case("assistant") || speaker_role.eq_ignore_ascii_case("system")
    {
        return;
    }
    let mut matched_slots: FxHashSet<&str> = FxHashSet::default();
    for &(marker, slot, expand_left) in USER_BACKGROUND_MARKERS {
        if matched_slots.contains(slot) {
            continue;
        }
        if let Some(pos) = body_lower.find(marker) {
            let start_pos = if expand_left {
                expand_clause_left(body, body_lower, pos)
            } else {
                pos
            };
            let val = clean_value(body.get(start_pos..).unwrap_or(body));
            if val.len() >= 4 && val.len() <= 120 {
                matched_slots.insert(slot);
                out.push(ExtractedEavFact {
                    subject: "user:self".to_owned(),
                    canonical_subject: "user:self".to_owned(),
                    slot: slot.to_owned(),
                    value: val,
                    byte_start: u16::try_from(abs_start).unwrap_or(u16::MAX),
                    byte_end: u16::try_from(abs_end).unwrap_or(u16::MAX),
                    is_user_background: true,
                    valid_from_day: anchor_day,
                });
            }
        }
    }
}

#[must_use]
pub fn detect_query_eav_focus(query: &str) -> Vec<(String, String)> {
    let lower = query.to_ascii_lowercase();
    let mut foci = Vec::new();

    if lower.contains("page") && (lower.contains("read") || lower.contains("how many")) {
        let subj = if let Some(q1) = query.find('\'').or_else(|| query.find('"'))
            && let Some(delim) = query.as_bytes().get(q1).copied()
            && let Some(after) = query.get(q1 + 1..)
            && let Some(q2) = after.find(delim as char)
            && let Some(quoted) = after.get(..q2)
        {
            canonicalize_eav_key(quoted)
        } else {
            "current_book".to_owned()
        };
        foci.push((subj, "pages_read".to_owned()));
    }

    if lower.contains("follower") {
        let platform = if lower.contains("instagram") {
            "instagram"
        } else if lower.contains("twitter") {
            "twitter"
        } else if lower.contains("tiktok") {
            "tiktok"
        } else if lower.contains("youtube") {
            "youtube"
        } else {
            "social"
        };
        foci.push((platform.to_owned(), "followers_count".to_owned()));
    }

    let slot_hints: &[(&str, &str, bool)] = &[
        ("famous for", "famous_for", false),
        ("known for", "famous_for", false),
        ("which sport", "sport_associated", false),
        ("what sport", "sport_associated", false),
        ("sport was", "sport_associated", false),
        ("sport is", "sport_associated", false),
        ("which sport", "associated_with", false),
        ("what sport", "associated_with", false),
        ("associated with", "associated_with", false),
        ("which continent", "origin_continent", false),
        ("what continent", "origin_continent", false),
        ("where do i live", "residence", true),
        ("do i live", "residence", true),
        ("where does", "residence", false),
        ("where did", "residence", false),
        ("住在哪", "residence", false),
        ("搬到哪", "residence", false),
        ("citizenship", "country_of_citizenship", false),
        ("nationality", "country_of_citizenship", false),
        ("job", "job_role", false),
        ("occupation", "job_role", false),
        ("work at", "employer", false),
        ("subscription", "active_subscription", false),
    ];

    let padded_lower = format!(" {lower} ");
    let has_first_person = padded_lower.contains(" i ")
        || padded_lower.contains(" my ")
        || padded_lower.contains(" do i ")
        || padded_lower.contains(" did i ")
        || padded_lower.contains(" have i ");

    const Q_STOPS: [&str; 11] = [
        "What", "Which", "Where", "Who", "When", "How", "From", "In", "On", "The", "I",
    ];
    for &(cue, slot, always_self) in slot_hints {
        if lower.contains(cue) {
            if always_self {
                let pair = ("user:self".to_owned(), slot.to_owned());
                if !foci.contains(&pair) {
                    foci.push(pair);
                }
                continue;
            }
            let mut proper_tokens = Vec::new();
            for raw in query.split_whitespace() {
                let cleaned =
                    raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '.' && c != '-');
                if cleaned.len() >= 2
                    && cleaned
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_uppercase)
                    && !Q_STOPS.contains(&cleaned)
                {
                    proper_tokens.push(cleaned);
                }
            }
            if !proper_tokens.is_empty() {
                let subj = canonicalize_eav_key(&proper_tokens.join(" "));
                if !subj.is_empty() {
                    let pair = (subj, slot.to_owned());
                    if !foci.contains(&pair) {
                        foci.push(pair);
                    }
                }
            }
            if proper_tokens.is_empty() || has_first_person {
                let pair = ("user:self".to_owned(), slot.to_owned());
                if !foci.contains(&pair) {
                    foci.push(pair);
                }
            }
        }
    }

    foci
}

#[must_use]
pub fn extract_exemplar_pairs(text: &str) -> Vec<(String, String)> {
    const IN_KEYS: [&str; 5] = ["input:", "question:", "dialogue:", "text:", "review:"];
    const LB_KEYS: [&str; 6] = [
        "label:",
        "answer:",
        "category:",
        "movieid:",
        "recommendation:",
        "output:",
    ];
    let mut pairs = Vec::new();
    let mut cur_input: Option<String> = None;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let lower = line.to_ascii_lowercase();
        let Some(colon) = line.find(':') else {
            continue;
        };
        let val = line.get(colon + 1..).unwrap_or("").trim();
        if val.is_empty() {
            continue;
        }
        if IN_KEYS.iter().any(|k| lower.starts_with(k)) {
            cur_input = Some(val.to_owned());
        } else if LB_KEYS.iter().any(|k| lower.starts_with(k))
            && val.len() <= 96
            && let Some(inp) = cur_input.take()
        {
            pairs.push((inp, val.to_owned()));
        }
    }
    pairs
}
