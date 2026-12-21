use std::collections::BTreeSet;

use norma_core::distill_contract::{
    DistillCandidateInput, DistilledAtomDraft, MAX_DISTILL_SUBJECT_CHARS,
    canonicalize_distill_slot, cap_draft_value_to_atom_budget, normalize_value_iso_dates,
    resolve_coreference_text,
};
use norma_core::{Cardinality, Redactor, estimate_tokens, has_visible_text};

use super::rare_entities::extract_high_idf_rare_entity_drafts;

pub(super) fn truncate_utf8_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s.get(..idx).unwrap_or(s),
        None => s,
    }
}

pub const LONG_DOC_FOLD_MIN_BYTES: usize = 1_600;
const MAX_FOLDED_CHAPTERS: usize = 32;
const FALLBACK_CHAPTER_TARGET_BYTES: usize = 1_400;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConsolidationOptions {
    pub enabled: bool,
    pub fold_chapters: bool,
}

impl ConsolidationOptions {
    #[must_use]
    pub const fn opt_in() -> Self {
        Self {
            enabled: true,
            fold_chapters: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NarrativeChapterNode {
    pub chapter_index: usize,
    pub total_chapters: usize,
    pub heading: String,
    pub subject: String,
    pub slot: String,
    pub summary: String,
    pub carried_entities: Vec<String>,
    pub byte_start: usize,
    pub byte_end: usize,
}

fn any_pipe_kw(text: &str, low: &str, pipe_list: &str) -> bool {
    pipe_list
        .split('|')
        .any(|k| !k.is_empty() && (low.contains(k) || text.contains(k)))
}

pub(super) fn extract_leading_speaker(line: &str) -> (Option<String>, &str) {
    let mut t = line.trim();
    if let Some((prefix, rest)) = t.split_once(": ")
        && (prefix.contains('.') || prefix.contains(':'))
        && !prefix.contains(' ')
    {
        t = rest.trim();
    }
    if let Some(rest) = t.strip_prefix('[')
        && let Some((tag, body)) = rest.split_once(']')
    {
        let who = tag.split(':').next().unwrap_or(tag).trim();
        if !who.is_empty() && who.len() <= 32 {
            return (Some(who.to_string()), body.trim());
        }
    }
    if let Some((head, body)) = t.split_once(':').or_else(|| t.split_once('：')) {
        let who = head.trim();
        if !who.is_empty()
            && who.len() <= 28
            && who.split_whitespace().count() <= 3
            && !who.contains("http")
            && !who.contains('/')
        {
            return (Some(who.to_string()), body.trim());
        }
    }
    (None, t)
}

fn is_first_person_sentence(s: &str) -> bool {
    let t = s.trim();
    ["I ", "I'm ", "I've ", "I'd ", "my ", "My ", "我"]
        .iter()
        .any(|p| t.starts_with(p))
}

fn detect_leading_subject_entity(sentence: &str) -> Option<String> {
    const STOP: &str = "I|My|Me|We|Our|You|Your|He|She|They|It|This|That|These|Those|The|A|An|Actually|Now|Today|Yesterday|Tomorrow|Remember|Decision|User|Assistant|System|Chapter|Section|Part|Update|Note|Correction|Preference";
    let first_tok = sentence.split_whitespace().next()?;
    let clean = first_tok.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-');
    if !(2..=36).contains(&clean.len()) {
        return None;
    }
    let mut chars = clean.chars();
    let first = chars.next()?;
    (first.is_ascii_uppercase()
        && chars.any(|c| c.is_ascii_lowercase())
        && !STOP.split('|').any(|s| s == clean))
    .then(|| clean.to_string())
}

fn speaker_owner_subject(speaker: Option<&str>) -> String {
    speaker
        .filter(|s| !s.eq_ignore_ascii_case("user") && !s.eq_ignore_ascii_case("assistant"))
        .map(|s| format!("user:{}", s.to_ascii_lowercase().replace(' ', "_")))
        .unwrap_or_else(|| "user:profile".into())
}

fn infer_preference_facet(sentence: &str) -> Option<&'static str> {
    const PREF_CUES: &str = "prefer |prefer to|favorite|favourite|i love |really enjoy|dislike|hate |can't stand|allergic to|intolerant|vegetarian|vegan|gluten-free|dairy-free|keep it concise|keep it short|too verbose|bullet points|dark mode|always use|never use|don't eat|never drink|rather than|big fan of|not a fan of|i'd rather|trying to avoid|my go-to|don't really like|偏好|喜欢|最爱|讨厌|不喜欢|过敏|吃素|不吃|太啰嗦|直接给结论|习惯用|优先使用|一律使用";
    let low = sentence.to_ascii_lowercase();
    if !any_pipe_kw(sentence, &low, PREF_CUES) {
        return None;
    }
    if any_pipe_kw(
        sentence,
        &low,
        "eat|food|coffee|tea|drink|allergic|vegan|vegetarian|gluten|dairy|spicy|sushi|pizza|restaurant|cuisine|meal|breakfast|dinner|lunch|peanut|nut|shellfish|吃|食物|咖啡|茶|过敏|素食|辣|餐厅",
    ) {
        Some("preference_diet")
    } else if any_pipe_kw(
        sentence,
        &low,
        "concise|short|verbose|bullet|format|tone|brief|markdown|table|summary|reply|answer|explain|啰嗦|简洁|直接给|格式|中文|英文|风格",
    ) {
        Some("preference_style")
    } else if any_pipe_kw(
        sentence,
        &low,
        "rust|python|vim|neovim|vscode|dark mode|editor|cli|tool|model|ide|terminal|framework|library|工具|编辑器|主题|语言",
    ) {
        Some("preference_tool")
    } else if any_pipe_kw(
        sentence,
        &low,
        "hotel|flight|window seat|aisle seat|train|travel|trip|airline|vacation|酒店|航班|靠窗|旅行",
    ) {
        Some("preference_travel")
    } else if any_pipe_kw(
        sentence,
        &low,
        "music|movie|film|book|podcast|genre|sci-fi|jazz|rock|classical|音乐|电影|书|播客",
    ) {
        Some("preference_media")
    } else if any_pipe_kw(
        sentence,
        &low,
        "morning|evening|night owl|early bird|meeting|schedule|timezone|早上|晚上|熬夜|早起|会议",
    ) {
        Some("preference_schedule")
    } else {
        Some("preference_general")
    }
}

fn infer_update_slot_and_value(sentence: &str) -> Option<(String, String, bool)> {
    const RULES: &[(&str, &str)] = &[
        (
            "residence",
            "moved to |relocated to |now live in |now living in |live in |living in |based in |hometown is |address is |new address|搬到|搬去了|现在住在|住在|定居",
        ),
        (
            "occupation",
            "switched jobs to |now work at |now working at |now work as |work at |working at |work as |joined |promoted to |new job|job title is |works at |works as |换工作到|现在在|入职|职位变为|担任",
        ),
        (
            "budget",
            "budget is |budget to |budget increased to |budget decreased to |budget changed to |monthly budget|预算改为|预算调整为|预算是",
        ),
        (
            "salary",
            "salary is |salary to |salary increased to |salary changed to |earn |薪资涨到|工资改为|年薪",
        ),
        (
            "price",
            "price is |price to |now costs |costs |price dropped to |price increased to |fee is |价格改为|价格涨到|价格降到|费用是",
        ),
        (
            "count",
            "now have |now own |increased to |decreased to |dropped to |raised to |total is |count is |数量改为|增加到|减少到|共有",
        ),
        (
            "phone",
            "phone number is |new phone is |phone changed to |mobile is |手机号改为|电话改为",
        ),
        (
            "email",
            "email is |new email is |email changed to |邮箱改为",
        ),
        (
            "pet",
            "adopted a |got a new dog|got a new cat|pet is |my dog |my cat |养了一只|宠物是",
        ),
        (
            "car",
            "bought a new |now drive |drive a |car is |买了新车|现在开",
        ),
        (
            "status",
            "status is |status changed to |now active|now retired|now deprecated|cancelled|postponed to |rescheduled to |状态改为|已取消|改期到|延期到",
        ),
        (
            "active_config",
            "switched to |migrated to |upgraded to |replaced by |now using |changed to |updated to |default to |using |切换到|迁移到|升级到|替换为|改为|改成|变更为|现在用",
        ),
    ];
    let low = sentence.to_ascii_lowercase();
    RULES
        .iter()
        .find(|(_, cues)| any_pipe_kw(sentence, &low, cues))
        .map(|(slot, _)| ((*slot).to_string(), sentence.trim().to_string(), true))
}

#[must_use]
pub fn extract_deterministic_consolidations(
    input: &DistillCandidateInput,
) -> Vec<DistilledAtomDraft> {
    let redacted_text = Redactor::global().redact_cow(&input.text);
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let (mut active_entity, mut current_speaker): (Option<String>, Option<String>) = (None, None);

    for raw_line in redacted_text.lines() {
        let (spk, body) = extract_leading_speaker(raw_line);
        if let Some(s) = spk {
            current_speaker = Some(s);
        }
        if !has_visible_text(body) {
            continue;
        }
        let is_assistant = current_speaker
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("assistant"));
        if is_assistant {
            continue;
        }
        for seg in body.split(['.', '!', '?', '。', '！', '？', ';', '；']) {
            let trimmed = seg.trim();
            if trimmed.len() < 8 {
                continue;
            }
            let speaker_ref = current_speaker.as_deref();
            let first_person = is_first_person_sentence(trimmed);
            if !first_person && let Some(ent) = detect_leading_subject_entity(trimmed) {
                active_entity = Some(ent);
            }
            let resolved = resolve_coreference_text(trimmed, speaker_ref, active_entity.as_deref());
            let dated = normalize_value_iso_dates(&resolved, &input.anchor_iso_date);

            if let Some(pref_slot) = infer_preference_facet(&dated) {
                let subj = truncate_utf8_chars(
                    &speaker_owner_subject(speaker_ref),
                    MAX_DISTILL_SUBJECT_CHARS,
                )
                .to_string();
                let val = cap_draft_value_to_atom_budget(&subj, pref_slot, &dated);
                let dedup = format!("{subj}|{pref_slot}|{}", val.to_ascii_lowercase());
                if has_visible_text(&val) && seen.insert(dedup) {
                    out.push(DistilledAtomDraft {
                        subject: subj,
                        slot: pref_slot.into(),
                        cardinality: Cardinality::Single,
                        value: val,
                        confidence_milli: 860,
                        source_event_seq: Some(input.event_seq),
                        source_blob_id: input.blob_id.clone(),
                    });
                }
                continue;
            }

            if let Some((slot, val_raw, is_single)) = infer_update_slot_and_value(&dated) {
                let subj_raw = if first_person {
                    speaker_owner_subject(speaker_ref)
                } else if let Some(ent) = active_entity
                    .as_deref()
                    .filter(|e| !e.eq_ignore_ascii_case("user"))
                {
                    ent.to_ascii_lowercase().replace(' ', "_")
                } else {
                    speaker_owner_subject(speaker_ref)
                };
                let subj = truncate_utf8_chars(&subj_raw, MAX_DISTILL_SUBJECT_CHARS).to_string();
                let canon_slot = canonicalize_distill_slot(&slot);
                let val = cap_draft_value_to_atom_budget(&subj, &canon_slot, &val_raw);
                let dedup = format!("{subj}|{canon_slot}|{}", val.to_ascii_lowercase());
                if has_visible_text(&val) && seen.insert(dedup) {
                    out.push(DistilledAtomDraft {
                        subject: subj,
                        slot: canon_slot,
                        cardinality: if is_single {
                            Cardinality::Single
                        } else {
                            Cardinality::Set
                        },
                        value: val,
                        confidence_milli: 880,
                        source_event_seq: Some(input.event_seq),
                        source_blob_id: input.blob_id.clone(),
                    });
                }
            }
        }
    }
    for rare in extract_high_idf_rare_entity_drafts(input) {
        let dedup = format!(
            "{}|{}|{}",
            rare.subject,
            rare.slot,
            rare.value.to_ascii_lowercase()
        );
        if seen.insert(dedup) {
            out.push(rare);
        }
    }
    out
}

fn is_chapter_heading_line(line: &str) -> Option<String> {
    let t = line.trim();
    if t.is_empty() || t.len() > 140 {
        return None;
    }
    if let Some(rest) = t
        .strip_prefix("### ")
        .or_else(|| t.strip_prefix("## "))
        .or_else(|| t.strip_prefix("# "))
    {
        let h = rest.trim();
        return (!h.is_empty()).then(|| h.to_string());
    }
    let low = t.to_ascii_lowercase();
    for pref in ["chapter ", "part ", "section ", "act ", "episode "] {
        if low.starts_with(pref) {
            return Some(t.to_string());
        }
    }
    if t.starts_with('第') && (t.contains('章') || t.contains('节') || t.contains('回')) {
        return Some(t.to_string());
    }
    None
}

fn split_document_chapters_with_spans(
    text: &str,
    default_title: &str,
) -> Vec<(String, String, usize, usize)> {
    let mut chapters: Vec<(String, String, usize, usize)> = Vec::new();
    let mut cur_heading: Option<String> = None;
    let mut cur_body = String::new();
    let mut cur_start: usize = 0;
    let mut offset: usize = 0;

    for raw_line in text.split_inclusive('\n') {
        let line_start = offset;
        offset = offset.saturating_add(raw_line.len());
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if let Some(h) = is_chapter_heading_line(line) {
            if has_visible_text(&cur_body) {
                let heading = cur_heading
                    .take()
                    .unwrap_or_else(|| format!("{default_title} Intro"));
                chapters.push((
                    heading,
                    std::mem::take(&mut cur_body),
                    cur_start,
                    line_start,
                ));
            }
            cur_heading = Some(h);
            cur_start = line_start;
        } else {
            if cur_body.is_empty() && cur_heading.is_none() {
                cur_start = line_start;
            }
            cur_body.push_str(line);
            cur_body.push('\n');
        }
    }
    if has_visible_text(&cur_body) {
        let heading = cur_heading.unwrap_or_else(|| default_title.to_string());
        chapters.push((heading, cur_body, cur_start, text.len()));
    }

    if chapters.len() >= 2 {
        chapters.truncate(MAX_FOLDED_CHAPTERS);
        return chapters;
    }

    let mut fallback: Vec<(String, String, usize, usize)> = Vec::new();
    let mut acc = String::new();
    let mut acc_start = 0usize;
    let mut acc_end = 0usize;
    let mut idx = 1usize;
    let mut cursor = 0usize;
    for para in text.split("\n\n") {
        let p_start = cursor;
        let p_end = cursor.saturating_add(para.len()).min(text.len());
        cursor = p_end.saturating_add(2).min(text.len());
        let p = para.trim();
        if p.is_empty() {
            continue;
        }
        if !acc.is_empty() && acc.len().saturating_add(p.len()) > FALLBACK_CHAPTER_TARGET_BYTES {
            fallback.push((
                format!("Section {idx}"),
                std::mem::take(&mut acc),
                acc_start,
                acc_end,
            ));
            idx = idx.saturating_add(1);
            if fallback.len() >= MAX_FOLDED_CHAPTERS.saturating_sub(1) {
                break;
            }
        }
        if acc.is_empty() {
            acc_start = p_start;
        } else {
            acc.push_str("\n\n");
        }
        acc.push_str(p);
        acc_end = p_end;
    }
    if has_visible_text(&acc) {
        fallback.push((
            format!("Section {idx}"),
            acc,
            acc_start,
            acc_end.max(acc_start),
        ));
    }
    fallback
}

fn score_narrative_sentence(sent: &str) -> u32 {
    let len = sent.len();
    if !(16..=320).contains(&len) {
        return 0;
    }
    let low = sent.to_ascii_lowercase();
    let mut score = 10u32;
    if any_pipe_kw(
        sent,
        &low,
        "decided|discovered|revealed|escaped|arrived|moved|switched|changed|replaced|married|died|won|lost|failed|succeeded|concluded|resolved|because|therefore|however|finally|决定|发现|揭示|到达|改变|替换|最终|因为|因此|但是",
    ) {
        score = score.saturating_add(40);
    }
    if sent.bytes().any(|b| b.is_ascii_digit()) {
        score = score.saturating_add(18);
    }
    if detect_leading_subject_entity(sent).is_some() {
        score = score.saturating_add(15);
    }
    score
}

#[must_use]
pub fn fold_long_document_chapters(
    doc_id: &str,
    title: &str,
    text: &str,
    anchor_iso_date: &str,
) -> Vec<NarrativeChapterNode> {
    fold_long_document_chapters_with_blob(doc_id, title, text, anchor_iso_date, None)
}

#[must_use]
pub fn fold_long_document_chapters_with_blob(
    doc_id: &str,
    title: &str,
    text: &str,
    anchor_iso_date: &str,
    blob_id: Option<&str>,
) -> Vec<NarrativeChapterNode> {
    let redacted = Redactor::global().redact_cow(text);
    let raw_chapters = split_document_chapters_with_spans(redacted.as_ref(), title);
    let total = raw_chapters.len();
    if total == 0 {
        return Vec::new();
    }
    let doc_slug = doc_id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == ':' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect::<String>();
    let subject = truncate_utf8_chars(
        &format!("doc:{doc_slug}:narrative"),
        MAX_DISTILL_SUBJECT_CHARS,
    )
    .to_string();

    let mut running_entities: Vec<String> = Vec::new();
    let mut prev_anchor = String::new();
    let mut out = Vec::with_capacity(total);

    for (idx, (heading, body, byte_start, byte_end)) in raw_chapters.into_iter().enumerate() {
        let mut scored: Vec<(u32, usize, String)> = Vec::new();
        for (si, seg) in body
            .split(['.', '!', '?', '。', '！', '？', '\n'])
            .enumerate()
        {
            let clean = seg.split_whitespace().collect::<Vec<_>>().join(" ");
            let sc = score_narrative_sentence(&clean);
            if sc > 0 {
                if let Some(ent) = detect_leading_subject_entity(&clean)
                    && !running_entities.contains(&ent)
                    && running_entities.len() < 8
                {
                    running_entities.push(ent);
                }
                let dated = normalize_value_iso_dates(&clean, anchor_iso_date);
                scored.push((sc, si, dated));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.truncate(2);
        scored.sort_by_key(|x| x.1);

        let key_body = if scored.is_empty() {
            truncate_utf8_chars(body.trim(), 160).to_string()
        } else {
            scored
                .iter()
                .map(|(_, _, s)| s.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        };
        let slot = format!("ch_{:02}", idx + 1);
        let carry = if prev_anchor.is_empty() {
            String::new()
        } else {
            format!("prev={} | ", truncate_utf8_chars(&prev_anchor, 48))
        };
        let ent_tag = if running_entities.is_empty() {
            String::new()
        } else {
            format!(
                "actors={} | ",
                running_entities
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(",")
            )
        };
        let anchor_suffix = blob_id
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(|b| format!(" @blob:{b}[{byte_start}..{byte_end}]"))
            .unwrap_or_default();
        let raw_summary = format!(
            "[ch{:02}/{:02} {}] {carry}{ent_tag}{key_body}",
            idx + 1,
            total,
            truncate_utf8_chars(&heading, 40)
        );
        let summary = if anchor_suffix.is_empty() {
            cap_draft_value_to_atom_budget(&subject, &slot, &raw_summary)
        } else {
            let anchor_tok = estimate_tokens(&anchor_suffix);
            let body_cap = cap_draft_value_to_atom_budget(&subject, &slot, &raw_summary);
            let mut trimmed_body = body_cap.as_str();
            let mut chars_len = trimmed_body.chars().count();
            while estimate_tokens(trimmed_body).saturating_add(anchor_tok) > 84 && chars_len > 24 {
                chars_len = chars_len.saturating_sub(12).max(24);
                trimmed_body = truncate_utf8_chars(trimmed_body, chars_len);
            }
            format!("{trimmed_body}{anchor_suffix}")
        };
        prev_anchor = scored
            .last()
            .map(|(_, _, s)| s.clone())
            .unwrap_or_else(|| heading.clone());

        out.push(NarrativeChapterNode {
            chapter_index: idx + 1,
            total_chapters: total,
            heading,
            subject: subject.clone(),
            slot,
            summary,
            carried_entities: running_entities.clone(),
            byte_start,
            byte_end,
        });
    }
    out
}
