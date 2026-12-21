use crate::compiler::temporal_fsm::{TemporalInterval, extract_temporal_intervals};
use crate::coref_stack::SalienceStack;
use crate::eav_extract::{
    ExtractedEavFact, SupersededSourceSpan, extract_eav_facts, extract_exemplar_pairs,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitemporalAblationConfig {
    pub enabled: bool,
    pub coref_stack: bool,
    pub temporal_fsm: bool,
    pub eav_supersession: bool,
    pub bitemporal_tree: bool,
    pub counterfactual_suppress: bool,
    pub entity_state_delta: bool,
    pub exemplar_mount: bool,
}

impl Default for BitemporalAblationConfig {
    fn default() -> Self {
        Self::all_enabled()
    }
}

fn env_flag(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(v) => {
            let t = v.trim();
            !(t == "0"
                || t.eq_ignore_ascii_case("false")
                || t.eq_ignore_ascii_case("off")
                || t.eq_ignore_ascii_case("no"))
        }
        Err(_) => default,
    }
}

impl BitemporalAblationConfig {
    #[must_use]
    pub const fn all_enabled() -> Self {
        Self {
            enabled: true,
            coref_stack: true,
            temporal_fsm: true,
            eav_supersession: true,
            bitemporal_tree: true,
            counterfactual_suppress: true,
            entity_state_delta: true,
            exemplar_mount: true,
        }
    }

    #[must_use]
    pub const fn all_disabled() -> Self {
        Self {
            enabled: false,
            coref_stack: false,
            temporal_fsm: false,
            eav_supersession: false,
            bitemporal_tree: false,
            counterfactual_suppress: false,
            entity_state_delta: false,
            exemplar_mount: false,
        }
    }

    #[must_use]
    pub fn from_env() -> Self {
        Self::from_env_uncached()
    }

    #[must_use]
    pub fn from_env_uncached() -> Self {
        let enabled = env_flag("NORMA_V3_BITEMPORAL", true);
        if !enabled {
            return Self::all_disabled();
        }
        Self {
            enabled: true,
            coref_stack: env_flag("NORMA_V3_COREF_STACK", true),
            temporal_fsm: env_flag("NORMA_V3_TEMPORAL_FSM", true),
            eav_supersession: env_flag("NORMA_V3_EAV_SUPERSESSION", true),
            bitemporal_tree: env_flag("NORMA_V3_BITEMPORAL_TREE", true),
            counterfactual_suppress: env_flag("NORMA_V3_COUNTERFACTUAL_SUPPRESS", true),
            entity_state_delta: env_flag("NORMA_V3_ENTITY_STATE_DELTA", true),
            exemplar_mount: env_flag("NORMA_V3_EXEMPLAR_MOUNT", true),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CounterfactualDecision {
    Keep,
    MaskSpan { byte_start: u16, byte_end: u16 },
    StripTurn,
}

pub const SUPERSEDED_CLAUSE_PLACEHOLDER: &str = "[SUPERSEDED_CLAUSE_OMITTED]";

pub trait BitemporalFactEngine: Send + Sync {
    fn config(&self) -> &BitemporalAblationConfig;

    fn resolve_coref(&self, stack: &mut SalienceStack, turn_idx: u32, text: &str) -> Vec<String>;

    fn compile_temporal_intervals(
        &self,
        text: &str,
        anchor_iso: Option<&str>,
    ) -> Vec<TemporalInterval>;

    fn extract_eav(
        &self,
        text: &str,
        speaker_role: &str,
        anchor_day: Option<i32>,
    ) -> Vec<ExtractedEavFact>;

    fn extract_exemplars(&self, text: &str) -> Vec<(String, String)>;

    fn evaluate_counterfactual(
        &self,
        query: &str,
        turn_text: &str,
        span: SupersededSourceSpan,
        is_as_of_query: bool,
    ) -> CounterfactualDecision;

    fn render_with_mask(&self, turn_text: &str, decision: CounterfactualDecision)
    -> Option<String>;

    fn format_authoritative_update(
        &self,
        subject: &str,
        slot: &str,
        current_value: &str,
        rev: u32,
        prev_rev: u32,
    ) -> String;
}

#[derive(Clone, Debug, Default)]
pub struct DefaultBitemporalEngine {
    config: BitemporalAblationConfig,
}

impl DefaultBitemporalEngine {
    #[must_use]
    pub const fn new(config: BitemporalAblationConfig) -> Self {
        Self { config }
    }

    #[must_use]
    pub fn from_env() -> Self {
        Self {
            config: BitemporalAblationConfig::from_env(),
        }
    }
}

fn is_query_stopword(w: &str) -> bool {
    matches!(
        w,
        "a" | "an"
            | "the"
            | "is"
            | "was"
            | "are"
            | "were"
            | "be"
            | "been"
            | "do"
            | "does"
            | "did"
            | "have"
            | "has"
            | "had"
            | "what"
            | "which"
            | "who"
            | "whom"
            | "where"
            | "when"
            | "why"
            | "how"
            | "in"
            | "on"
            | "at"
            | "of"
            | "to"
            | "for"
            | "from"
            | "with"
            | "by"
            | "as"
            | "about"
            | "currently"
            | "now"
            | "so"
            | "far"
            | "my"
            | "your"
            | "his"
            | "her"
            | "their"
            | "its"
            | "due"
            | "many"
            | "much"
            | "and"
            | "or"
    )
}

fn query_content_terms(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in query.split(|c: char| !c.is_alphanumeric()) {
        let lower = raw.to_lowercase();
        let long_enough = if lower.is_ascii() {
            lower.len() >= 3
        } else {
            lower.chars().count() >= 2
        };
        if long_enough && !is_query_stopword(&lower) && !out.contains(&lower) {
            out.push(lower);
        }
    }
    out
}

fn strip_leading_bracket_header(s: &str) -> &str {
    let trimmed = s.trim_start();
    if trimmed.starts_with('[')
        && let Some(end) = trimmed.find(']')
        && end < 160
    {
        return trimmed.get(end + 1..).unwrap_or("").trim_start();
    }
    trimmed
}

fn clamp_utf8_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

impl BitemporalFactEngine for DefaultBitemporalEngine {
    fn config(&self) -> &BitemporalAblationConfig {
        &self.config
    }

    fn resolve_coref(&self, stack: &mut SalienceStack, turn_idx: u32, text: &str) -> Vec<String> {
        if !self.config.enabled || !self.config.coref_stack {
            return Vec::new();
        }
        stack.observe_turn(turn_idx, text)
    }

    fn compile_temporal_intervals(
        &self,
        text: &str,
        anchor_iso: Option<&str>,
    ) -> Vec<TemporalInterval> {
        if !self.config.enabled || !self.config.temporal_fsm {
            return Vec::new();
        }
        extract_temporal_intervals(text, anchor_iso)
    }

    fn extract_eav(
        &self,
        text: &str,
        speaker_role: &str,
        anchor_day: Option<i32>,
    ) -> Vec<ExtractedEavFact> {
        if !self.config.enabled || !self.config.eav_supersession {
            return Vec::new();
        }
        extract_eav_facts(text, speaker_role, anchor_day)
    }

    fn extract_exemplars(&self, text: &str) -> Vec<(String, String)> {
        if !self.config.enabled || !self.config.exemplar_mount {
            return Vec::new();
        }
        extract_exemplar_pairs(text)
    }

    fn evaluate_counterfactual(
        &self,
        query: &str,
        turn_text: &str,
        span: SupersededSourceSpan,
        is_as_of_query: bool,
    ) -> CounterfactualDecision {
        if !self.config.enabled || !self.config.counterfactual_suppress || is_as_of_query {
            return CounterfactualDecision::Keep;
        }
        let s = clamp_utf8_boundary(turn_text, usize::from(span.byte_start));
        let e = clamp_utf8_boundary(turn_text, usize::from(span.byte_end));
        if s >= e {
            return CounterfactualDecision::Keep;
        }
        let prefix_raw = turn_text.get(..s).unwrap_or("");
        let prefix = strip_leading_bracket_header(prefix_raw);
        let suffix = turn_text.get(e..).unwrap_or("");
        let remainder = format!("{prefix} {suffix}").to_ascii_lowercase();
        let q_terms = query_content_terms(query);
        let remainder_hits = q_terms
            .iter()
            .filter(|t| remainder.contains(t.as_str()))
            .count();
        if remainder_hits == 0 {
            CounterfactualDecision::StripTurn
        } else {
            CounterfactualDecision::MaskSpan {
                byte_start: u16::try_from(s).unwrap_or(u16::MAX),
                byte_end: u16::try_from(e).unwrap_or(u16::MAX),
            }
        }
    }

    fn render_with_mask(
        &self,
        turn_text: &str,
        decision: CounterfactualDecision,
    ) -> Option<String> {
        match decision {
            CounterfactualDecision::Keep => Some(turn_text.to_owned()),
            CounterfactualDecision::StripTurn => None,
            CounterfactualDecision::MaskSpan {
                byte_start,
                byte_end,
            } => {
                let s = clamp_utf8_boundary(turn_text, usize::from(byte_start));
                let e = clamp_utf8_boundary(turn_text, usize::from(byte_end));
                let left = turn_text.get(..s).unwrap_or("");
                let right = turn_text.get(e..).unwrap_or("");
                Some(format!("{left}{SUPERSEDED_CLAUSE_PLACEHOLDER}{right}"))
            }
        }
    }

    fn format_authoritative_update(
        &self,
        subject: &str,
        slot: &str,
        current_value: &str,
        rev: u32,
        prev_rev: u32,
    ) -> String {
        format!(
            "[!AUTHORITATIVE_UPDATE slot={slot}({subject}) rev={rev} supersedes={prev_rev}] CURRENT_VALUE = \"{current_value}\" (prior pre-update knowledge superseded)"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counterfactual_strips_pure_old_turn_and_masks_multi_fact_turn() {
        let eng = DefaultBitemporalEngine::new(BitemporalAblationConfig::all_enabled());

        let pure = "I live in Austin.";
        let span_pure = SupersededSourceSpan {
            turn_doc_id: 1,
            byte_start: 0,
            byte_end: pure.len() as u16,
        };
        assert_eq!(
            eng.evaluate_counterfactual("Where do I live?", pure, span_pure, false),
            CounterfactualDecision::StripTurn
        );
        assert_eq!(
            eng.evaluate_counterfactual("Where did I live in 2022?", pure, span_pure, true),
            CounterfactualDecision::Keep
        );

        let compound = "I live in Austin. My sister is Maya.";
        let span_compound = SupersededSourceSpan {
            turn_doc_id: 2,
            byte_start: 0,
            byte_end: 17,
        };
        let dec = eng.evaluate_counterfactual(
            "Where do I live and who is my sister Maya?",
            compound,
            span_compound,
            false,
        );
        assert_eq!(
            dec,
            CounterfactualDecision::MaskSpan {
                byte_start: 0,
                byte_end: 17
            }
        );
        let rendered = eng.render_with_mask(compound, dec).expect("rendered");
        assert!(rendered.contains(SUPERSEDED_CLAUSE_PLACEHOLDER));
        assert!(rendered.contains("My sister is Maya."));
    }

    #[test]
    fn ablation_disabled_returns_noop() {
        let eng = DefaultBitemporalEngine::new(BitemporalAblationConfig::all_disabled());
        let mut stack = SalienceStack::new();
        assert!(
            eng.resolve_coref(&mut stack, 0, "Halcyon is a kayak.")
                .is_empty()
        );
        assert!(
            eng.compile_temporal_intervals("a week ago", Some("2023-05-01"))
                .is_empty()
        );
        assert!(
            eng.extract_eav("Marlo Quenby is famous for X.", "user", None)
                .is_empty()
        );
    }
}
