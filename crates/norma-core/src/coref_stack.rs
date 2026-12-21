use crate::fxhash::FxHashSet;

pub const ANIMACY_HUMAN_M: u8 = 1 << 0;
pub const ANIMACY_HUMAN_F: u8 = 1 << 1;
pub const ANIMACY_PLURAL: u8 = 1 << 2;
pub const ANIMACY_INANIMATE_OR_ANIMAL: u8 = 1 << 3;
pub const ANIMACY_ANY: u8 =
    ANIMACY_HUMAN_M | ANIMACY_HUMAN_F | ANIMACY_PLURAL | ANIMACY_INANIMATE_OR_ANIMAL;

const MAX_STACK_CAPACITY: usize = 8;
const MAX_CARRY_TURNS: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SalientEntity {
    pub canonical_name: String,
    pub head_noun_synset: u32,
    pub animacy_mask: u8,
    pub turn_idx: u32,
    pub grammatical_role_bonus: u8,
}

#[derive(Clone, Debug, Default)]
pub struct SalienceStack {
    entries: Vec<SalientEntity>,
    entry_speakers: Vec<(String, u32, String)>,
    last_question_focus: Vec<(u32, String)>,
}

fn is_sentence_starter_stop(word: &str) -> bool {
    matches!(
        word,
        "I" | "The"
            | "A"
            | "An"
            | "This"
            | "That"
            | "These"
            | "Those"
            | "It"
            | "He"
            | "She"
            | "They"
            | "We"
            | "You"
            | "My"
            | "Your"
            | "His"
            | "Her"
            | "Their"
            | "Our"
            | "Yes"
            | "No"
            | "Yeah"
            | "Oh"
            | "Well"
            | "So"
            | "And"
            | "But"
            | "Or"
            | "If"
            | "When"
            | "Where"
            | "What"
            | "Which"
            | "Who"
            | "Why"
            | "How"
            | "User"
            | "Assistant"
            | "System"
            | "Also"
            | "Actually"
            | "Really"
            | "Thanks"
            | "Thank"
            | "Hey"
            | "Hi"
            | "Hello"
            | "Sure"
            | "Just"
            | "Maybe"
            | "Probably"
            | "However"
            | "Today"
            | "Yesterday"
            | "Tomorrow"
            | "Monday"
            | "Tuesday"
            | "Wednesday"
            | "Thursday"
            | "Friday"
            | "Saturday"
            | "Sunday"
            | "January"
            | "February"
            | "March"
            | "April"
            | "May"
            | "June"
            | "July"
            | "August"
            | "September"
            | "October"
            | "November"
            | "December"
    )
}

fn is_known_female_name(lower: &str) -> bool {
    matches!(
        lower,
        "maria"
            | "elena"
            | "caroline"
            | "melanie"
            | "alice"
            | "sarah"
            | "emma"
            | "sophia"
            | "olivia"
            | "anna"
            | "emily"
            | "lisa"
            | "laura"
            | "hannah"
            | "julia"
            | "claire"
            | "rachel"
            | "helen"
            | "grace"
            | "diana"
            | "karen"
            | "nancy"
            | "betty"
            | "susan"
            | "margaret"
            | "elizabeth"
            | "jessica"
            | "jennifer"
            | "amanda"
            | "rebecca"
            | "nicole"
            | "victoria"
            | "natalie"
            | "chloe"
            | "zoe"
            | "maya"
            | "nina"
            | "rosa"
            | "lucia"
            | "carmen"
            | "sofia"
            | "gina"
            | "joanna"
            | "mary"
            | "jane"
            | "kate"
            | "amy"
    )
}

fn is_known_male_name(lower: &str) -> bool {
    matches!(
        lower,
        "carlos"
            | "mateo"
            | "bob"
            | "sam"
            | "evan"
            | "john"
            | "david"
            | "michael"
            | "james"
            | "robert"
            | "william"
            | "richard"
            | "joseph"
            | "thomas"
            | "charles"
            | "daniel"
            | "matthew"
            | "anthony"
            | "mark"
            | "paul"
            | "steven"
            | "andrew"
            | "kevin"
            | "brian"
            | "george"
            | "edward"
            | "peter"
            | "jack"
            | "alex"
            | "eric"
            | "luke"
            | "lucas"
            | "noah"
            | "liam"
            | "ethan"
            | "jacob"
            | "benjamin"
            | "henry"
            | "adam"
            | "ryan"
    )
}

fn infer_animacy_mask(entity: &str, prev_word_lower: Option<&str>, context_lower: &str) -> u8 {
    let lower = entity.to_ascii_lowercase();
    if matches!(
        prev_word_lower,
        Some(
            "in" | "at"
                | "to"
                | "from"
                | "near"
                | "around"
                | "via"
                | "through"
                | "visited"
                | "visit"
        )
    ) {
        return ANIMACY_INANIMATE_OR_ANIMAL;
    }
    if matches!(
        prev_word_lower,
        Some(
            "brother"
                | "father"
                | "dad"
                | "son"
                | "husband"
                | "uncle"
                | "nephew"
                | "boyfriend"
                | "mr"
                | "mr."
                | "sir"
                | "king"
                | "prince"
                | "guy"
        )
    ) || is_known_male_name(&lower)
    {
        return ANIMACY_HUMAN_M;
    }
    if matches!(
        prev_word_lower,
        Some(
            "sister"
                | "mother"
                | "mom"
                | "daughter"
                | "wife"
                | "aunt"
                | "niece"
                | "girlfriend"
                | "ms"
                | "ms."
                | "mrs"
                | "mrs."
                | "miss"
                | "queen"
                | "princess"
        )
    ) || is_known_female_name(&lower)
    {
        return ANIMACY_HUMAN_F;
    }
    if lower.ends_with('s') && !lower.ends_with("ss") && lower.len() >= 4 {
        return ANIMACY_PLURAL | ANIMACY_INANIMATE_OR_ANIMAL;
    }
    if context_lower.contains(" he ")
        || context_lower.contains(" his ")
        || context_lower.contains(" him ")
    {
        return ANIMACY_HUMAN_M;
    }
    if context_lower.contains(" she ") || context_lower.contains(" her ") {
        return ANIMACY_HUMAN_F;
    }
    ANIMACY_ANY
}

fn parse_turn_header_and_speaker(text: &str) -> (Option<String>, &str) {
    let mut trimmed = text.trim_start();
    let mut hdr_speaker: Option<String> = None;
    if trimmed.starts_with('[')
        && let Some(end) = trimmed.find(']')
        && end < 160
        && let Some(hdr) = trimmed.get(1..end)
        && let Some(rest) = trimmed.get(end + 1..)
    {
        if let Some(last_seg) = hdr.rsplit('|').next() {
            let sp = last_seg.trim().to_ascii_lowercase();
            if !sp.is_empty() {
                hdr_speaker = Some(sp);
            }
        }
        trimmed = rest.trim_start();
    }
    if let Some(colon) = trimmed.find(':')
        && colon > 0
        && colon <= 40
        && let Some(prefix) = trimmed.get(..colon)
        && let Some(rest) = trimmed.get(colon + 1..)
    {
        let p_trim = prefix.trim();
        let words: Vec<&str> = p_trim.split_whitespace().collect();
        if (1..=3).contains(&words.len())
            && words.iter().all(|w| {
                w.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                    && w.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '\'')
            })
        {
            let pref_speaker = Some(p_trim.to_ascii_lowercase());
            return (pref_speaker.or(hdr_speaker), rest.trim_start());
        }
    }
    (hdr_speaker, trimmed)
}

fn fnv1a_32(s: &str) -> u32 {
    let mut h = 0x811c_9dc5u32;
    for b in s.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn extract_salient_candidates(body: &str, turn_idx: u32) -> Vec<SalientEntity> {
    let mut out = Vec::new();
    let mut seen: FxHashSet<String> = FxHashSet::default();
    let lower_ctx = format!(" {} ", body.to_ascii_lowercase());

    let mut tokens: Vec<(&str, bool)> = Vec::new();
    for raw in body.split_whitespace() {
        let ends_colon = raw.ends_with(':');
        let cleaned =
            raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '\'');
        if !cleaned.is_empty() {
            tokens.push((cleaned, ends_colon));
        }
    }

    let mut i = 0usize;
    while i < tokens.len() {
        let (tok, tok_colon) = tokens.get(i).copied().unwrap_or(("", false));
        let first_upper = tok.chars().next().is_some_and(|c| c.is_ascii_uppercase());
        if first_upper && tok.len() >= 2 && !is_sentence_starter_stop(tok) {
            let start = i;
            let mut phrase = tok.to_owned();
            let mut j = i + 1;
            let mut speaker_label = start == 0 && tok_colon;
            if !speaker_label {
                while j < tokens.len() && j < start + 4 {
                    let (next, next_colon) = tokens.get(j).copied().unwrap_or(("", false));
                    let next_upper = next.chars().next().is_some_and(|c| c.is_ascii_uppercase());
                    if next_upper && !is_sentence_starter_stop(next) {
                        phrase.push(' ');
                        phrase.push_str(next);
                        j += 1;
                        if start == 0 && next_colon {
                            speaker_label = true;
                            break;
                        }
                    } else {
                        break;
                    }
                }
            }
            let prev_lower = start
                .checked_sub(1)
                .and_then(|p| tokens.get(p))
                .map(|(w, _)| w.to_ascii_lowercase());
            let canon = phrase.to_ascii_lowercase();
            if !speaker_label && seen.insert(canon.clone()) {
                let role_bonus = if start <= 3 {
                    3
                } else if start <= 10 {
                    2
                } else {
                    1
                };
                out.push(SalientEntity {
                    head_noun_synset: fnv1a_32(&canon),
                    animacy_mask: infer_animacy_mask(&phrase, prev_lower.as_deref(), &lower_ctx),
                    canonical_name: canon,
                    turn_idx,
                    grammatical_role_bonus: role_bonus,
                });
            }
            i = j;
            continue;
        }
        i += 1;
    }

    let mut quote_scan = body;
    while let Some(q1) = quote_scan.find('"') {
        let Some(after) = quote_scan.get(q1 + 1..) else {
            break;
        };
        let Some(q2) = after.find('"') else {
            break;
        };
        if let Some(quoted) = after.get(..q2) {
            let trimmed = quoted.trim();
            if trimmed.len() >= 3 && trimmed.len() <= 64 {
                let canon = trimmed.to_ascii_lowercase();
                if seen.insert(canon.clone()) {
                    out.push(SalientEntity {
                        head_noun_synset: fnv1a_32(&canon),
                        animacy_mask: ANIMACY_INANIMATE_OR_ANIMAL,
                        canonical_name: canon,
                        turn_idx,
                        grammatical_role_bonus: 3,
                    });
                }
            }
        }
        quote_scan = after.get(q2 + 1..).unwrap_or("");
    }

    out
}

fn detect_requested_animacy_mask(body_lower: &str) -> u8 {
    let mut mask = 0u8;
    let padded = format!(" {body_lower} ");
    let groups: &[(&[&str], u8)] = &[
        (&[" he ", " him ", " his ", " himself "], ANIMACY_HUMAN_M),
        (&[" she ", " her ", " hers ", " herself "], ANIMACY_HUMAN_F),
        (&[" they ", " them ", " their "], ANIMACY_PLURAL),
        (
            &[
                " it ",
                " its ",
                " itself ",
                " me too",
                " same here",
                " mine too",
            ],
            ANIMACY_INANIMATE_OR_ANIMAL,
        ),
    ];
    for (pats, bit) in groups {
        if pats.iter().any(|p| padded.contains(p)) {
            mask |= *bit;
        }
    }
    mask
}

fn extract_question_focus_phrases(body: &str) -> Vec<String> {
    if !body.contains('?') {
        return Vec::new();
    }
    let lower = body.to_ascii_lowercase();
    let mut out = Vec::new();
    for marker in [
        "favorite ",
        "favourite ",
        "fave ",
        "investment ",
        "competition ",
        "style ",
        "book ",
        "hobby ",
        "instrument ",
        "pet ",
        "sport ",
    ] {
        if let Some(pos) = lower.find(marker)
            && let Some(slice) = lower.get(pos..)
        {
            let phrase: String = slice
                .split(['?', '.', '!', ',', ';'])
                .next()
                .unwrap_or("")
                .split_whitespace()
                .take(4)
                .collect::<Vec<_>>()
                .join(" ");
            if phrase.len() >= 4 && !out.contains(&phrase) {
                out.push(phrase);
            }
        }
    }
    out
}

impl SalienceStack {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn entries(&self) -> &[SalientEntity] {
        &self.entries
    }

    pub fn observe_turn(&mut self, turn_idx: u32, raw_text: &str) -> Vec<String> {
        let (speaker, body) = parse_turn_header_and_speaker(raw_text);
        let body_lower = body.to_ascii_lowercase();
        let req_mask = detect_requested_animacy_mask(&body_lower);
        let is_personal_pronoun = (req_mask & (ANIMACY_HUMAN_M | ANIMACY_HUMAN_F)) != 0;

        let mut inherited = Vec::new();
        let mut seen_inherited: FxHashSet<String> = FxHashSet::default();

        if req_mask != 0 {
            let mut candidates: Vec<&SalientEntity> = self
                .entries
                .iter()
                .filter(|e| {
                    let speaker_ok = if is_personal_pronoun {
                        match speaker.as_deref() {
                            Some(cur_spk) => self
                                .entry_speakers
                                .iter()
                                .rev()
                                .find(|(name, tid, _)| {
                                    *tid == e.turn_idx && name == &e.canonical_name
                                })
                                .is_some_and(|(_, _, ent_spk)| {
                                    ent_spk == cur_spk
                                        || (cur_spk == "assistant" && ent_spk == "user")
                                }),
                            None => true,
                        }
                    } else {
                        true
                    };
                    speaker_ok
                        && turn_idx.saturating_sub(e.turn_idx) <= MAX_CARRY_TURNS
                        && e.turn_idx < turn_idx
                        && (e.animacy_mask & req_mask) != 0
                })
                .collect();
            candidates.sort_by(|a, b| {
                b.turn_idx
                    .cmp(&a.turn_idx)
                    .then_with(|| b.grammatical_role_bonus.cmp(&a.grammatical_role_bonus))
            });
            for c in candidates.into_iter().take(4) {
                if !body_lower.contains(&c.canonical_name)
                    && seen_inherited.insert(c.canonical_name.clone())
                {
                    inherited.push(c.canonical_name.clone());
                }
            }
        }

        let extracted = extract_salient_candidates(body, turn_idx);
        let is_short_reply = body.split_whitespace().count() <= 10 && !body.contains('?');
        if req_mask != 0 || is_short_reply {
            for (q_turn, phrase) in &self.last_question_focus {
                if turn_idx > *q_turn
                    && turn_idx.saturating_sub(*q_turn) <= 2
                    && !body_lower.contains(phrase.as_str())
                    && seen_inherited.insert(phrase.clone())
                {
                    inherited.push(phrase.clone());
                }
            }
        }

        let spk_tag = speaker.unwrap_or_default();
        for ent in extracted {
            self.entry_speakers
                .push((ent.canonical_name.clone(), ent.turn_idx, spk_tag.clone()));
            if let Some(existing) = self
                .entries
                .iter_mut()
                .find(|e| e.canonical_name == ent.canonical_name)
            {
                existing.turn_idx = ent.turn_idx;
                existing.grammatical_role_bonus = existing
                    .grammatical_role_bonus
                    .max(ent.grammatical_role_bonus);
                existing.animacy_mask |= ent.animacy_mask;
            } else {
                self.entries.push(ent);
            }
        }

        self.entries
            .retain(|e| turn_idx.saturating_sub(e.turn_idx) <= MAX_CARRY_TURNS);
        self.entry_speakers
            .retain(|(_, tid, _)| turn_idx.saturating_sub(*tid) <= MAX_CARRY_TURNS);
        if self.entries.len() > MAX_STACK_CAPACITY {
            self.entries.sort_by(|a, b| {
                b.turn_idx
                    .cmp(&a.turn_idx)
                    .then_with(|| b.grammatical_role_bonus.cmp(&a.grammatical_role_bonus))
            });
            self.entries.truncate(MAX_STACK_CAPACITY);
        }

        self.last_question_focus
            .retain(|(t, _)| turn_idx.saturating_sub(*t) <= 2);
        for qp in extract_question_focus_phrases(body) {
            self.last_question_focus.push((turn_idx, qp));
        }

        inherited
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carries_forward_salient_entity_across_pronoun_turn() {
        let mut stack = SalienceStack::new();
        let inh0 = stack.observe_turn(
            0,
            "[2023-03-04 | s1 | user] I restored Halcyon, a folding kayak.",
        );
        assert!(inh0.is_empty());
        let inh1 = stack.observe_turn(1, "[2023-03-04 | s1 | user] It handles well in the rapids.");
        assert!(inh1.iter().any(|e| e == "halcyon"));
    }

    #[test]
    fn carries_question_focus_to_answer_turn() {
        let mut stack = SalienceStack::new();
        let _ = stack.observe_turn(
            0,
            "[2023-03-04 | s1 | user] What is your favorite dance style?",
        );
        let inh1 = stack.observe_turn(1, "[2023-03-04 | s1 | assistant] Contemporary and ballet!");
        assert!(inh1.iter().any(|e| e.contains("favorite dance style")));
    }

    #[test]
    fn respects_three_turn_window_and_capacity() {
        let mut stack = SalienceStack::new();
        let _ = stack.observe_turn(
            0,
            "Alpha Beta Gamma Delta Epsilon Zeta Eta Theta Iota Kappa.",
        );
        assert!(stack.entries().len() <= MAX_STACK_CAPACITY);
        let inh = stack.observe_turn(5, "It was great.");
        assert!(inh.is_empty());
    }

    #[test]
    fn speaker_label_does_not_leak_into_inanimate_pronoun_turn() {
        let mut stack = SalienceStack::new();
        let _ = stack.observe_turn(0, "Sam: My old Tidewatch stopped ticking.");
        let inh = stack.observe_turn(1, "Evan: I wound my new Tidewatch and it keeps time.");
        assert!(
            !inh.iter().any(|e| e == "sam"),
            "previous speaker label must not match inanimate 'it': {inh:?}"
        );
    }

    #[test]
    fn speaker_cross_contamination_blocked_for_personal_pronouns() {
        let mut stack = SalienceStack::new();
        assert!(stack.observe_turn(0, "Maria: I love green tea.").is_empty());
        let inh1 = stack.observe_turn(1, "Carlos: He drinks espresso every morning.");
        assert!(!inh1.iter().any(|e| e == "maria"), "{inh1:?}");

        let mut s2 = SalienceStack::new();
        let _ = s2.observe_turn(
            0,
            "[2024-03-10 | s1 | Maria] My colleague Elena moved to Berlin.",
        );
        let _ = s2.observe_turn(
            1,
            "[2024-03-11 | s1 | Carlos] My brother Mateo moved to Madrid.",
        );
        let inh2 = s2.observe_turn(
            2,
            "[2024-03-12 | s1 | Maria] He loves the sunny weather there.",
        );
        let inh3 = s2.observe_turn(
            3,
            "[2024-03-13 | s1 | Carlos] She visits museums every weekend.",
        );
        assert!(inh2.is_empty() && inh3.is_empty(), "h={inh2:?} s={inh3:?}");
    }
}
