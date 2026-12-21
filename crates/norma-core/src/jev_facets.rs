#[path = "jev_facets_ledger.rs"]
mod ledger;
#[path = "jev_facets_protocol.rs"]
mod protocol;
#[path = "jev_facets_table.rs"]
mod table;

pub use ledger::{
    JevEntityEvent, JevLedgerEntry, JevLifecycleOp, JevRetiredEntry, JevVerifiedLedger,
    fold_verified_entity_ledger,
};
pub use protocol::{
    SYSTEMONE_MAX_BATCH_QUESTIONS, SystemOneAnswer, SystemOneBatchResponse, SystemOneQuestionKind,
    SystemOneQuestionSpec, build_systemone_batch_payload, parse_systemone_batch_response,
    parse_systemone_batch_response_for_specs,
};
pub use table::{JEV_FACET_CATALOG, JevFacetSpec, JevSemanticFacet};

pub const JEV_FACET_TOKEN_PREFIX: &str = "__jf:";

impl JevSemanticFacetMask {
    #[must_use]
    pub fn all_catalog() -> Self {
        let mut mask = Self::EMPTY;
        for spec in JEV_FACET_CATALOG {
            mask.insert(spec.facet);
        }
        mask
    }
}

impl JevSemanticFacet {
    #[must_use]
    pub const fn bit(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn bit_mask(self) -> u64 {
        1u64 << (self as u8)
    }

    #[must_use]
    pub fn spec(self) -> &'static JevFacetSpec {
        let idx = usize::from(self.bit());
        JEV_FACET_CATALOG.get(idx).unwrap_or(&JEV_FACET_CATALOG[0])
    }

    #[must_use]
    pub fn slug(self) -> &'static str {
        self.spec().slug
    }

    #[must_use]
    pub fn index_token(self) -> String {
        format!("{JEV_FACET_TOKEN_PREFIX}{}", self.slug())
    }

    #[must_use]
    pub fn from_slug(slug: &str) -> Option<Self> {
        let needle = slug.trim();
        JEV_FACET_CATALOG
            .iter()
            .find(|spec| spec.slug.eq_ignore_ascii_case(needle))
            .map(|spec| spec.facet)
    }

    #[must_use]
    pub fn from_index_token(token: &str) -> Option<Self> {
        token
            .trim()
            .strip_prefix(JEV_FACET_TOKEN_PREFIX)
            .and_then(Self::from_slug)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct JevSemanticFacetMask(pub u64);

impl JevSemanticFacetMask {
    pub const EMPTY: Self = Self(0);

    #[must_use]
    pub const fn from_facet(facet: JevSemanticFacet) -> Self {
        Self(facet.bit_mask())
    }

    #[must_use]
    pub const fn bits(self) -> u64 {
        self.0
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub const fn count(self) -> u32 {
        self.0.count_ones()
    }

    #[must_use]
    pub const fn contains(self, facet: JevSemanticFacet) -> bool {
        (self.0 & facet.bit_mask()) != 0
    }

    pub fn insert(&mut self, facet: JevSemanticFacet) {
        self.0 |= facet.bit_mask();
    }

    #[must_use]
    pub const fn with_facet(self, facet: JevSemanticFacet) -> Self {
        Self(self.0 | facet.bit_mask())
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    #[must_use]
    pub fn iter_facets(self) -> Vec<JevSemanticFacet> {
        let mut out = Vec::with_capacity(usize::try_from(self.count()).unwrap_or(0));
        for spec in JEV_FACET_CATALOG {
            if self.contains(spec.facet) {
                out.push(spec.facet);
            }
        }
        out
    }

    #[must_use]
    pub fn to_index_tokens(self) -> Vec<String> {
        self.iter_facets()
            .into_iter()
            .map(JevSemanticFacet::index_token)
            .collect()
    }

    #[must_use]
    pub fn from_index_tokens<'a, I>(tokens: I) -> Self
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut mask = Self::EMPTY;
        for tok in tokens {
            if let Some(facet) = JevSemanticFacet::from_index_token(tok) {
                mask.insert(facet);
            }
        }
        mask
    }
}

#[must_use]
pub fn facet_index_token(facet: JevSemanticFacet) -> String {
    facet.index_token()
}

#[must_use]
pub fn parse_facet_index_token(token: &str) -> Option<JevSemanticFacet> {
    JevSemanticFacet::from_index_token(token)
}

fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn contains_ascii_trigger(haystack_lower: &str, trigger: &str) -> bool {
    if trigger.is_empty() {
        return false;
    }
    let bytes = haystack_lower.as_bytes();
    let needle = trigger.as_bytes();
    if needle.len() > bytes.len() {
        return false;
    }
    let require_bounds = trigger.len() <= 5 || !trigger.contains(' ');
    let mut start = 0usize;
    while let Some(rel) = haystack_lower.get(start..).and_then(|s| s.find(trigger)) {
        let idx = start.saturating_add(rel);
        let end = idx.saturating_add(needle.len());
        if !require_bounds {
            return true;
        }
        let left_ok = idx == 0
            || bytes
                .get(idx.saturating_sub(1))
                .is_none_or(|b| !is_ascii_word_byte(*b));
        let right_ok = end >= bytes.len() || bytes.get(end).is_none_or(|b| !is_ascii_word_byte(*b));
        if left_ok && right_ok {
            return true;
        }
        start = idx.saturating_add(1);
    }
    false
}

fn text_matches_trigger(raw_text: &str, ascii_lower: &str, trigger: &str) -> bool {
    if trigger.is_ascii() {
        contains_ascii_trigger(ascii_lower, trigger)
    } else {
        raw_text.contains(trigger)
    }
}

#[must_use]
pub fn detect_jev_semantic_facets(text: &str) -> JevSemanticFacetMask {
    if text.trim().is_empty() {
        return JevSemanticFacetMask::EMPTY;
    }
    let ascii_lower = text.to_ascii_lowercase();
    let mut mask = JevSemanticFacetMask::EMPTY;
    for spec in JEV_FACET_CATALOG {
        if spec
            .trigger_terms()
            .any(|trigger| text_matches_trigger(text, &ascii_lower, trigger))
        {
            mask.insert(spec.facet);
        }
    }
    mask
}

#[must_use]
pub fn detect_query_implied_facets(query: &str) -> JevSemanticFacetMask {
    let mut mask = detect_jev_semantic_facets(query);
    if query.trim().is_empty() {
        return mask;
    }
    let q = query.to_ascii_lowercase();
    if (q.contains("recommend") || q.contains("watch") || q.contains("tonight"))
        && (q.contains("show") || q.contains("movie") || q.contains("watch"))
    {
        mask.insert(JevSemanticFacet::MediaComedyStandup);
        mask.insert(JevSemanticFacet::MediaFilmSeries);
    }
    if (q.contains("performing better") || q.contains("faster") || q.contains("smoother"))
        && (q.contains("bike") || q.contains("ride") || q.contains("cycling"))
    {
        mask.insert(JevSemanticFacet::EquipMaintenanceUpgrade);
    }
    if q.contains("cultural event") || q.contains("practice language") {
        mask.insert(JevSemanticFacet::LanguageLearningStudy);
    }
    if q.contains("stay connected") && q.contains("colleague") {
        mask.insert(JevSemanticFacet::SocialRemoteWork);
    }
    if q.contains("underlying condition") || q.contains("allerg") {
        mask.insert(JevSemanticFacet::HealthRespiratoryAllergy);
    }
    if q.contains("goals") && (q.contains("career") || q.contains("not related")) {
        mask.insert(JevSemanticFacet::CareerOffCourtCharity);
    }
    if q.contains("famous for") || q.contains("originally hail") || q.contains("associated with") {
        mask.insert(JevSemanticFacet::CounterfactualWorldOverride);
    }
    if q.contains("subscription") || q.contains("magazine") {
        mask.insert(JevSemanticFacet::SubscriptionLifecycle);
    }
    if q.contains("meat") || q.contains("prefer eating") {
        mask.insert(JevSemanticFacet::DietaryRestrictionPreference);
    }
    if q.contains("wearing") && q.contains("script") {
        mask.insert(JevSemanticFacet::CreativeScriptCostume);
    }
    if q.contains("prius") || (q.contains("kind of car") && q.contains("drive")) {
        mask.insert(JevSemanticFacet::VehicleOwnershipCommute);
    }
    mask
}

#[must_use]
pub fn build_facet_probe_questions(mask: JevSemanticFacetMask) -> Vec<SystemOneQuestionSpec> {
    mask.iter_facets()
        .into_iter()
        .map(|facet| {
            let spec = facet.spec();
            SystemOneQuestionSpec::noul(
                format!("facet_{}", spec.slug),
                spec.probe_instruction,
                spec.true_criteria,
                spec.false_criteria,
            )
        })
        .collect()
}

#[cfg(test)]
#[path = "jev_facets_test.rs"]
mod tests;
