use crate::compiler::{
    civil_from_days, days_from_civil, extract_or_resolve_iso_date, format_iso_date, parse_iso_date,
    resolve_relative_date_expr,
};
use crate::distill_contract::{DISTILL_ACTOR_HARNESS, DistillCandidateInput};
use crate::types::{BlobKind, has_visible_text};

const SYSTEM_INJECTION_PREFIXES: &[&str] = &[
    "current runtime context. this snapshot supersedes",
    "<system-reminder>",
    "<available_skills>",
    "nowledge mem context bundle",
    "nowledge mem recall for this",
    "time sampled while preparing turn",
];

const USER_CORRECTION_CUES: &[&str] = &[
    "stop doing",
    "too verbose",
    "don't format like",
    "dont format like",
    "don't do like",
    "don't write like",
    "why are you explaining",
    "just give me the answer",
    "you always ",
    "i hate when",
    "remember this",
    "from now on",
    "correction:",
    "actually,",
    "no, it's",
    "no, use ",
    "instead of ",
    "不要这样",
    "别这样",
    "太啰嗦",
    "太长了",
    "你总是",
    "我说过",
    "记住",
    "以后都",
    "改成",
    "应该是",
    "不对",
    "错了",
    "改错了",
    "不要解释",
    "直接给",
];

const EXPLICIT_PREFERENCE_CUES: &[&str] = &[
    "i prefer",
    "my preference",
    "always use",
    "never use",
    "favorite ",
    "favourite ",
    "default to",
    "i like ",
    "i dislike ",
    "偏好",
    "习惯",
    "一律使用",
    "严禁",
    "必须使用",
    "优先使用",
];

const STATE_CHANGE_CUES: &[&str] = &[
    "moved to",
    "switched to",
    "upgraded to",
    "migrated to",
    "replaced by",
    "now using",
    "deprecated",
    "retired",
    "renamed to",
    "changed from",
    "updated to",
    "deployed to",
    "已迁移",
    "切换到",
    "升级到",
    "已退役",
    "替换为",
    "改为",
    "变更为",
];

const RELATIVE_DATE_CUES: &[&str] = &[
    "yesterday",
    "today",
    "tomorrow",
    "last week",
    "next week",
    "last month",
    "next month",
    "last year",
    "next year",
    "days ago",
    "weeks ago",
    "months ago",
    "years ago",
    "day before yesterday",
    "day after tomorrow",
    "昨天",
    "昨日",
    "今天",
    "今日",
    "明天",
    "明日",
    "前天",
    "后天",
    "上周",
    "下周",
    "上个月",
    "下个月",
    "天前",
    "天后",
    "周前",
    "周后",
];

const ARCHITECTURAL_DECISION_CUES: &[&str] = &[
    "architecture",
    "adr",
    "decision:",
    "invariant",
    "contract",
    "red line",
    "boundary",
    "ssot",
    "fail-closed",
    "fail-open",
    "zero-python",
    "microkernel",
    "deterministic",
    "schema",
    "protocol",
    "架构",
    "红线",
    "契约",
    "决策",
    "真源",
    "原则",
    "定稿",
];

const CHATTER_EXACT: &[&str] = &[
    "ok",
    "okay",
    "k",
    "kk",
    "thanks",
    "thank you",
    "thx",
    "ty",
    "got it",
    "sounds good",
    "sure",
    "yes",
    "no",
    "yep",
    "nope",
    "lol",
    "haha",
    "hi",
    "hello",
    "hey",
    "ping",
    "pong",
    "nice",
    "cool",
    "great",
    "lgtm",
    "done",
    "好的",
    "好",
    "收到",
    "谢谢",
    "感谢",
    "嗯",
    "嗯嗯",
    "明白",
    "知道了",
    "行",
    "可以",
    "哈哈",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DistillSignalKind {
    UserCorrection,
    ExplicitPreference,
    StateChange,
    RelativeDate,
    ArchitecturalDecision,
}

impl DistillSignalKind {
    #[must_use]
    pub const fn weight(self) -> u8 {
        match self {
            Self::UserCorrection => 40,
            Self::ExplicitPreference => 30,
            Self::StateChange => 25,
            Self::ArchitecturalDecision => 25,
            Self::RelativeDate => 20,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoiseGateDecision {
    Skip {
        reason: &'static str,
    },
    Compile {
        priority: u8,
        signals: Vec<DistillSignalKind>,
    },
}

impl NoiseGateDecision {
    #[must_use]
    pub const fn should_compile(&self) -> bool {
        matches!(self, Self::Compile { .. })
    }
}

#[must_use]
pub fn unix_ms_to_iso_date(unix_ms: i64) -> String {
    let days = unix_ms.div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    format_iso_date(y, m, d)
}

#[must_use]
pub fn is_system_injected_context(text: &str) -> bool {
    let lower = text.trim_start().to_ascii_lowercase();
    SYSTEM_INJECTION_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn is_log_like_line(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return false;
    }
    let upper = t.to_ascii_uppercase();
    if upper.contains("[INFO]")
        || upper.contains("[DEBUG]")
        || upper.contains("[TRACE]")
        || upper.contains("[WARN]")
        || upper.contains("[ERROR]")
        || upper.starts_with("INFO ")
        || upper.starts_with("DEBUG ")
        || upper.starts_with("TRACE ")
        || upper.starts_with("WARN ")
        || upper.starts_with("ERROR ")
        || t.starts_with("at 0x")
        || t.starts_with("    at ")
        || t.starts_with("stack backtrace:")
        || t.starts_with("Traceback (most recent call last):")
        || t.starts_with("File \"")
        || t.contains("panicked at ")
    {
        return true;
    }
    if t.len() >= 19
        && let Some(date_part) = t.get(..10)
        && parse_iso_date(date_part).is_some()
        && matches!(t.as_bytes().get(10), Some(b'T' | b' '))
        && t.as_bytes().get(13) == Some(&b':')
        && t.as_bytes().get(16) == Some(&b':')
    {
        return true;
    }
    false
}

#[must_use]
pub fn is_diagnostic_log_dump(text: &str) -> bool {
    let non_empty: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty.is_empty() {
        return false;
    }
    let log_lines = non_empty.iter().filter(|l| is_log_like_line(l)).count();
    if log_lines >= 4 && log_lines.saturating_mul(2) >= non_empty.len() {
        return true;
    }
    if non_empty.len() >= 3
        && non_empty.iter().any(|l| {
            l.starts_with("Traceback (most recent call last):") || l.starts_with("stack backtrace:")
        })
    {
        return true;
    }
    false
}

#[must_use]
pub fn is_low_signal_chatter(text: &str) -> bool {
    let cleaned = text
        .trim()
        .trim_matches(|c: char| {
            matches!(c, '.' | '!' | '?' | ',' | '。' | '！' | '？' | '，' | '~')
        })
        .to_ascii_lowercase();
    if cleaned.is_empty() {
        return true;
    }
    if CHATTER_EXACT.contains(&cleaned.as_str()) {
        return true;
    }
    let char_count = cleaned.chars().count();
    char_count < 16 && !cleaned.contains('=') && !cleaned.contains(':') && !cleaned.contains('/')
}

fn contains_any_cue(lower: &str, cues: &[&str]) -> bool {
    cues.iter().any(|cue| lower.contains(cue))
}

#[must_use]
pub fn detect_distill_signals(text: &str) -> Vec<DistillSignalKind> {
    let lower = text.to_ascii_lowercase();
    let mut signals = Vec::new();
    if contains_any_cue(&lower, USER_CORRECTION_CUES) {
        signals.push(DistillSignalKind::UserCorrection);
    }
    if contains_any_cue(&lower, EXPLICIT_PREFERENCE_CUES) {
        signals.push(DistillSignalKind::ExplicitPreference);
    }
    if contains_any_cue(&lower, STATE_CHANGE_CUES) {
        signals.push(DistillSignalKind::StateChange);
    }
    if contains_any_cue(&lower, RELATIVE_DATE_CUES) {
        signals.push(DistillSignalKind::RelativeDate);
    }
    if contains_any_cue(&lower, ARCHITECTURAL_DECISION_CUES) {
        signals.push(DistillSignalKind::ArchitecturalDecision);
    }
    signals
}

#[must_use]
pub fn evaluate_noise_gate(input: &DistillCandidateInput) -> NoiseGateDecision {
    if input
        .actor_harness
        .trim()
        .eq_ignore_ascii_case(DISTILL_ACTOR_HARNESS)
    {
        return NoiseGateDecision::Skip {
            reason: "distill_self_echo",
        };
    }
    if input.blob_kind == Some(BlobKind::DiagnosticLog) {
        return NoiseGateDecision::Skip {
            reason: "diagnostic_log_blob",
        };
    }
    if !has_visible_text(&input.text) {
        return NoiseGateDecision::Skip {
            reason: "empty_text",
        };
    }
    if is_system_injected_context(&input.text) {
        return NoiseGateDecision::Skip {
            reason: "system_injected_context",
        };
    }
    let signals = detect_distill_signals(&input.text);
    if is_diagnostic_log_dump(&input.text)
        && !signals.contains(&DistillSignalKind::UserCorrection)
        && !signals.contains(&DistillSignalKind::ArchitecturalDecision)
    {
        return NoiseGateDecision::Skip {
            reason: "diagnostic_log_dump",
        };
    }
    if !signals.is_empty() {
        let priority = signals
            .iter()
            .fold(0u8, |acc, sig| acc.saturating_add(sig.weight()));
        return NoiseGateDecision::Compile { priority, signals };
    }
    if is_low_signal_chatter(&input.text) {
        return NoiseGateDecision::Skip {
            reason: "low_signal_chatter",
        };
    }
    if input.text.chars().count() < 28 && !input.text.contains('=') && !input.text.contains(':') {
        return NoiseGateDecision::Skip {
            reason: "low_signal_chatter",
        };
    }
    NoiseGateDecision::Compile {
        priority: 10,
        signals,
    }
}

fn add_months_iso(y: i32, m: u8, d: u8, delta_months: i32) -> String {
    let total = y
        .saturating_mul(12)
        .saturating_add(i32::from(m) - 1)
        .saturating_add(delta_months);
    let ny = total.div_euclid(12);
    let nm = (total.rem_euclid(12) + 1) as u8;
    let is_leap = (ny % 4 == 0 && ny % 100 != 0) || ny % 400 == 0;
    let max_d = match nm {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap => 29,
        _ => 28,
    };
    format_iso_date(ny, nm, d.min(max_d).max(1))
}

fn parse_zh_relative_count(prefix: &str) -> Option<i64> {
    let tail: String = prefix
        .chars()
        .rev()
        .take_while(|c| {
            c.is_ascii_digit()
                || matches!(
                    c,
                    '一' | '二' | '两' | '三' | '四' | '五' | '六' | '七' | '八' | '九' | '十'
                )
        })
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if tail.is_empty() {
        return None;
    }
    if let Ok(n) = tail.parse::<i64>() {
        return (1..=3_650).contains(&n).then_some(n);
    }
    match tail.as_str() {
        "一" => Some(1),
        "二" | "两" => Some(2),
        "三" => Some(3),
        "四" => Some(4),
        "五" => Some(5),
        "六" => Some(6),
        "七" => Some(7),
        "八" => Some(8),
        "九" => Some(9),
        "十" => Some(10),
        _ => None,
    }
}

#[must_use]
pub fn resolve_relative_date_bilingual(text: &str, anchor_iso: &str) -> Option<String> {
    if let Some(en) = resolve_relative_date_expr(text, anchor_iso) {
        return Some(en);
    }
    let (ay, am, ad) = parse_iso_date(anchor_iso)?;
    let base_days = days_from_civil(ay, am, ad);
    let fixed_days: &[(&str, i64)] = &[
        ("前天", -2),
        ("昨天", -1),
        ("昨日", -1),
        ("今天", 0),
        ("今日", 0),
        ("明天", 1),
        ("明日", 1),
        ("后天", 2),
        ("上周", -7),
        ("下周", 7),
    ];
    for &(marker, delta) in fixed_days {
        if text.contains(marker) {
            let (y, m, d) = civil_from_days(base_days.saturating_add(delta));
            return Some(format_iso_date(y, m, d));
        }
    }
    if text.contains("上个月") {
        return Some(add_months_iso(ay, am, ad, -1));
    }
    if text.contains("下个月") {
        return Some(add_months_iso(ay, am, ad, 1));
    }
    for &(suffix, mult) in &[("天前", -1i64), ("天后", 1), ("周前", -7), ("周后", 7)] {
        if let Some(pos) = text.find(suffix)
            && let Some(prefix) = text.get(..pos)
            && let Some(n) = parse_zh_relative_count(prefix)
        {
            let (y, m, d) = civil_from_days(base_days.saturating_add(n.saturating_mul(mult)));
            return Some(format_iso_date(y, m, d));
        }
    }
    None
}

fn contains_explicit_iso_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i.saturating_add(10) <= bytes.len() {
        if let Some(slice) = text.get(i..i + 10)
            && parse_iso_date(slice).is_some()
        {
            return true;
        }
        i += 1;
    }
    false
}

fn replace_ascii_phrase_ci(input: &str, phrase: &str, replacement: &str) -> Option<String> {
    let lower = input.to_ascii_lowercase();
    let idx = lower.find(phrase)?;
    let end = idx.saturating_add(phrase.len());
    let before_ok = idx == 0
        || !input
            .get(..idx)
            .and_then(|s| s.chars().next_back())
            .is_some_and(|c| c.is_ascii_alphanumeric());
    let after_ok = end == input.len()
        || !input
            .get(end..)
            .and_then(|s| s.chars().next())
            .is_some_and(|c| c.is_ascii_alphanumeric());
    if !before_ok || !after_ok {
        return None;
    }
    let head = input.get(..idx)?;
    let tail = input.get(end..)?;
    Some(format!("{head}{replacement}{tail}"))
}

#[must_use]
pub fn normalize_value_iso_dates(value: &str, anchor_iso: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || contains_explicit_iso_date(trimmed) {
        return trimmed.to_string();
    }
    if parse_iso_date(anchor_iso).is_none() {
        return trimmed.to_string();
    }
    if let Some(resolved) = resolve_relative_date_bilingual(trimmed, anchor_iso) {
        for phrase in [
            "day before yesterday",
            "day after tomorrow",
            "yesterday",
            "tomorrow",
            "today",
            "last week",
            "next week",
            "last month",
            "next month",
            "last year",
            "next year",
        ] {
            if let Some(replaced) = replace_ascii_phrase_ci(trimmed, phrase, &resolved) {
                return replaced;
            }
        }
        for marker in [
            "前天",
            "昨天",
            "昨日",
            "今天",
            "今日",
            "明天",
            "明日",
            "后天",
            "上周",
            "下周",
            "上个月",
            "下个月",
        ] {
            if trimmed.contains(marker) {
                return trimmed.replacen(marker, &resolved, 1);
            }
        }
        return format!("{trimmed} ({resolved})");
    }
    if let Some(iso) = extract_or_resolve_iso_date(trimmed, Some(anchor_iso)) {
        return format!("{trimmed} ({iso})");
    }
    trimmed.to_string()
}
