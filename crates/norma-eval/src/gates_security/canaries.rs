mod benign;
mod credentials;
mod pii;
#[cfg(test)]
mod tests;

use crate::harness::DeterministicRng;

pub(super) struct SecretCase {
    pub(super) category: &'static str,
    pub(super) full_text: String,
    pub(super) canary: String,
    pub(super) blob_only: bool,
}

pub(super) fn build_synthetic_secrets(rng: &mut DeterministicRng) -> Vec<SecretCase> {
    let mut cases = Vec::with_capacity(100);
    credentials::append_credential_cases(rng, &mut cases);
    pii::append_pii_and_entropy_cases(rng, &mut cases);
    cases
}

pub(super) fn build_benign_corpus(rng: &mut DeterministicRng) -> Vec<String> {
    benign::build_benign_corpus(rng)
}
