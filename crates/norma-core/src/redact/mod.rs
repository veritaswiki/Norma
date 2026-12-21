mod prefilter;
mod rules;
mod specs;
mod validators;

#[cfg(test)]
mod redact_core_test;
#[cfg(test)]
mod redact_headers_test;

#[cfg(test)]
pub(super) mod types {
    pub(super) use super::specs::SpanMatch;
}

#[cfg(test)]
pub(super) mod scanner {
    pub(super) use super::rules::resolve_non_overlapping;
}

#[cfg(test)]
pub(super) mod validators_pii {
    pub(super) use super::validators::luhn_check;
}

pub use rules::Redactor;
pub use specs::{RedactError, RedactHit, RedactMode, RedactOutcome};
