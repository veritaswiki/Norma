use std::cmp::Ordering;

#[path = "budget_celfpp.rs"]
mod celfpp;

pub use celfpp::{
    CelfLegHint, SubmodularItem, select_submodular_celfpp, select_submodular_celfpp_with_legs,
};

pub const MAX_ATOM_TOKENS: u16 = 256;
pub const MICRO_ATOM_MIN_TOKENS: u16 = 220;
pub const MICRO_ATOM_MAX_TOKENS: u16 = 256;

pub const MAX_COMPILE_BYTES: usize = 32_768;

pub const MIN_BUDGET_TOKENS: u32 = 64;

pub const MAX_BUDGET_TOKENS: u32 = 8_192;

#[must_use]
pub fn estimate_tokens(text: &str) -> u32 {
    TokenCounter::of(text).tokens()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenCounter {
    raw_bytes: usize,
    effective_bytes: u64,
    punct_runs: u64,
    starts_with_punct: bool,
    ends_with_punct: bool,
}

impl TokenCounter {
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            raw_bytes: 0,
            effective_bytes: 0,
            punct_runs: 0,
            starts_with_punct: false,
            ends_with_punct: false,
        }
    }

    #[inline]
    #[must_use]
    pub fn of(text: &str) -> Self {
        let mut c = Self::new();
        c.push_str(text);
        c
    }

    #[inline]
    pub fn push_str(&mut self, text: &str) {
        self.push_bytes(text.as_bytes());
    }

    #[inline]
    pub fn push_byte(&mut self, b: u8) {
        self.push_bytes(&[b]);
    }

    #[inline]
    fn push_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.raw_bytes == 0 {
            self.starts_with_punct = bytes[0].is_ascii_punctuation();
        }
        self.raw_bytes = self.raw_bytes.saturating_add(bytes.len());
        self.effective_bytes = self.effective_bytes.saturating_add(bytes.len() as u64);

        let mut in_punct = self.ends_with_punct;
        let mut eff_extra = 0_u64;
        let mut pr = 0_u64;
        for &b in bytes {
            if b >= 0xE0 {
                eff_extra += 2;
                in_punct = false;
            } else if b.is_ascii_punctuation() {
                if !in_punct {
                    pr += 1;
                    in_punct = true;
                } else {
                    eff_extra += 1;
                }
            } else {
                in_punct = false;
            }
        }
        self.effective_bytes = self.effective_bytes.saturating_add(eff_extra);
        self.punct_runs = self.punct_runs.saturating_add(pr);
        self.ends_with_punct = in_punct;
    }

    #[inline]
    pub const fn extend(&mut self, other: &Self) {
        if other.raw_bytes == 0 {
            return;
        }
        if self.raw_bytes == 0 {
            *self = *other;
            return;
        }
        self.raw_bytes = self.raw_bytes.saturating_add(other.raw_bytes);
        self.effective_bytes = self.effective_bytes.saturating_add(other.effective_bytes);
        self.punct_runs = self.punct_runs.saturating_add(other.punct_runs);
        if self.ends_with_punct && other.starts_with_punct {
            self.effective_bytes = self.effective_bytes.saturating_add(1);
            self.punct_runs = self.punct_runs.saturating_sub(1);
        }
        self.ends_with_punct = other.ends_with_punct;
    }

    #[inline]
    #[must_use]
    pub const fn merged(mut self, other: Self) -> Self {
        self.extend(&other);
        self
    }

    #[inline]
    #[must_use]
    pub const fn tokens(&self) -> u32 {
        if self.raw_bytes == 0 {
            return 0;
        }
        let est = self
            .effective_bytes
            .div_ceil(3)
            .saturating_add(self.punct_runs / 2)
            .saturating_add(2);
        if est > u32::MAX as u64 {
            u32::MAX
        } else {
            est as u32
        }
    }

    #[inline]
    #[must_use]
    pub const fn byte_len(&self) -> usize {
        self.raw_bytes
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.raw_bytes == 0
    }

    #[must_use]
    pub const fn into_parts(self) -> (usize, u64, u64, bool, bool) {
        (
            self.raw_bytes,
            self.effective_bytes,
            self.punct_runs,
            self.starts_with_punct,
            self.ends_with_punct,
        )
    }

    #[must_use]
    pub const fn from_parts(r: usize, e: u64, p: u64, sp: bool, ep: bool) -> Self {
        Self {
            raw_bytes: r,
            effective_bytes: e,
            punct_runs: p,
            starts_with_punct: sp,
            ends_with_punct: ep,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnapsackItem {
    pub index: usize,
    pub gain_micro: u64,
    pub tokens: u32,
    pub mandatory: bool,
}

fn cmp_density_desc(a: &KnapsackItem, b: &KnapsackItem) -> Ordering {
    let a_tok = u128::from(a.tokens.max(1));
    let b_tok = u128::from(b.tokens.max(1));
    let lhs = u128::from(a.gain_micro) * b_tok;
    let rhs = u128::from(b.gain_micro) * a_tok;

    rhs.cmp(&lhs)
        .then_with(|| b.gain_micro.cmp(&a.gain_micro))
        .then_with(|| a.tokens.cmp(&b.tokens))
        .then_with(|| a.index.cmp(&b.index))
}

#[must_use]
pub fn select_knapsack(items: &[KnapsackItem], budget: u32) -> Vec<usize> {
    if items.is_empty() || budget == 0 {
        if budget == 0 {
            let mut zero_mandatory: Vec<usize> = items
                .iter()
                .filter(|it| it.mandatory && it.tokens == 0)
                .map(|it| it.index)
                .collect();
            zero_mandatory.sort_unstable();
            zero_mandatory.dedup();
            return zero_mandatory;
        }
        return Vec::new();
    }

    let mut mandatory_pool: Vec<KnapsackItem> = items
        .iter()
        .copied()
        .filter(|it| it.mandatory && it.tokens <= budget)
        .collect();
    mandatory_pool.sort_by(cmp_density_desc);

    let mut selected_indices: Vec<usize> = Vec::new();
    let mut used_tokens: u32 = 0;

    for it in mandatory_pool {
        if let Some(next_used) = used_tokens.checked_add(it.tokens)
            && next_used <= budget
        {
            used_tokens = next_used;
            selected_indices.push(it.index);
        }
    }

    let rem_budget = budget.saturating_sub(used_tokens);
    let mut optional_pool: Vec<KnapsackItem> = items
        .iter()
        .copied()
        .filter(|it| !it.mandatory && it.gain_micro > 0 && it.tokens <= rem_budget)
        .collect();

    if !optional_pool.is_empty() {
        optional_pool.sort_by(cmp_density_desc);

        let mut greedy_set: Vec<usize> = Vec::new();
        let mut greedy_tokens: u32 = 0;
        let mut greedy_gain: u128 = 0;
        for it in &optional_pool {
            if let Some(next_tok) = greedy_tokens.checked_add(it.tokens)
                && next_tok <= rem_budget
            {
                greedy_tokens = next_tok;
                greedy_gain += u128::from(it.gain_micro);
                greedy_set.push(it.index);
            }
        }
        greedy_set.sort_unstable();

        let best_single = optional_pool.iter().copied().max_by(|a, b| {
            a.gain_micro
                .cmp(&b.gain_micro)
                .then_with(|| b.tokens.cmp(&a.tokens))
                .then_with(|| b.index.cmp(&a.index))
        });

        if let Some(single) = best_single {
            let single_gain = u128::from(single.gain_micro);
            let choose_single = match single_gain.cmp(&greedy_gain) {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => match single.tokens.cmp(&greedy_tokens) {
                    Ordering::Less => true,
                    Ordering::Greater => false,
                    Ordering::Equal => [single.index].as_slice() < greedy_set.as_slice(),
                },
            };

            if choose_single {
                selected_indices.push(single.index);
            } else {
                selected_indices.extend(greedy_set);
            }
        } else {
            selected_indices.extend(greedy_set);
        }
    }

    selected_indices.sort_unstable();
    selected_indices.dedup();
    selected_indices
}

#[must_use]
pub fn recommend_dynamic_budget(
    requested_budget: u32,
    query: &str,
    active_symbols_count: usize,
    candidate_count: usize,
) -> u32 {
    let base = requested_budget.clamp(MIN_BUDGET_TOKENS, MAX_BUDGET_TOKENS);

    let word_count = query.split_whitespace().count();
    let word_bonus: u32 = if word_count > 12 {
        600
    } else if word_count > 6 {
        300
    } else {
        0
    };

    let has_synthesis_keyword = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .any(|w| {
            matches!(
                w.to_ascii_lowercase().as_str(),
                "compare"
                    | "summary"
                    | "all"
                    | "timeline"
                    | "history"
                    | "across"
                    | "between"
                    | "relationship"
                    | "chapter"
                    | "session"
                    | "evolution"
                    | "sequence"
            )
        });
    let keyword_bonus: u32 = if has_synthesis_keyword { 512 } else { 0 };

    let symbol_bonus: u32 = u32::try_from(active_symbols_count.saturating_mul(128))
        .unwrap_or(512)
        .min(512);

    let candidate_bonus: u32 = if candidate_count >= 24 {
        1_024
    } else if candidate_count >= 12 {
        512
    } else {
        0
    };

    let bonus = word_bonus
        .saturating_add(keyword_bonus)
        .saturating_add(symbol_bonus)
        .saturating_add(candidate_bonus);

    base.saturating_add(bonus).clamp(base, MAX_BUDGET_TOKENS)
}

#[cfg(test)]
#[path = "budget_celfpp_test.rs"]
mod celfpp_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_tokens_empty_cjk_and_subadditivity() {
        assert_eq!(estimate_tokens(""), 0);
        assert!(estimate_tokens("x") >= 3);

        let cjk = "海镜台节点内存内核確定性編譯";
        assert!(estimate_tokens(cjk) >= 20);

        let samples = [
            "",
            "a",
            "hello world",
            "[g01a8c3f E3 !FORBID] plugin:demo-addon-* :: mutate|reinstall => USE \"read_only\"",
            ":::===:::{{{}}}",
            "1,2,3,4,5,6,7,8,9,0",
            "中文测试ABC---123",
            "=== NORM/1 prefix_hash=b3:8f41c920a1e48800 epoch=3 cut_seq=1048 tok=612/1024 ===\n",
        ];

        for a in samples {
            for b in samples {
                let joined = format!("{a}{b}");
                let lhs = estimate_tokens(a) + estimate_tokens(b);
                let rhs = estimate_tokens(&joined);
                assert!(
                    lhs >= rhs,
                    "subadditivity violated for a={a:?}, b={b:?}: {lhs} < {rhs}"
                );
            }
        }
    }

    #[test]
    fn knapsack_modified_greedy_beats_pure_greedy_trap_and_respects_budget() {
        let items = vec![
            KnapsackItem {
                index: 0,
                gain_micro: 200,
                tokens: 10,
                mandatory: false,
            },
            KnapsackItem {
                index: 1,
                gain_micro: 950,
                tokens: 95,
                mandatory: false,
            },
        ];
        let picked = select_knapsack(&items, 100);
        assert_eq!(picked, vec![1]);

        let with_mandatory = vec![
            KnapsackItem {
                index: 5,
                gain_micro: 10,
                tokens: 40,
                mandatory: true,
            },
            KnapsackItem {
                index: 2,
                gain_micro: 500,
                tokens: 50,
                mandatory: false,
            },
            KnapsackItem {
                index: 1,
                gain_micro: 900,
                tokens: 80,
                mandatory: false,
            },
        ];
        let picked_m = select_knapsack(&with_mandatory, 100);
        assert_eq!(picked_m, vec![2, 5]);
        let total_tok: u32 = with_mandatory
            .iter()
            .filter(|it| picked_m.contains(&it.index))
            .map(|it| it.tokens)
            .sum();
        assert!(total_tok <= 100);

        let tied = vec![
            KnapsackItem {
                index: 9,
                gain_micro: 100,
                tokens: 20,
                mandatory: false,
            },
            KnapsackItem {
                index: 3,
                gain_micro: 100,
                tokens: 20,
                mandatory: false,
            },
        ];
        assert_eq!(select_knapsack(&tied, 25), vec![3]);
    }

    #[test]
    fn token_counter_is_exact_concatenation_homomorphism() {
        let samples = [
            "",
            "!",
            "!!",
            "a!",
            "!b",
            "a!!!b",
            "[FROZEN_PREFIX]",
            "\n",
            "[/FROZEN_PREFIX]",
            "[a31b77e0 E2] svc:norma.bind_addr = \"127.0.0.1:19420\"",
            "海镜台节点内存内核确定性编译",
            ":::===:::{{{}}}",
        ];

        for a in samples {
            let ca = TokenCounter::of(a);
            assert_eq!(ca.tokens(), estimate_tokens(a));
            assert_eq!(ca.byte_len(), a.len());
            for b in samples {
                let joined = format!("{a}{b}");
                let cb = TokenCounter::of(b);
                let merged = ca.merged(cb);
                assert_eq!(
                    merged.tokens(),
                    estimate_tokens(&joined),
                    "TokenCounter mismatch on a={a:?}, b={b:?}"
                );
                assert_eq!(merged.byte_len(), joined.len());
            }
        }
    }
}
