#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ConceptFacet {
    DietFood = 0,
    ResidenceLocation = 1,
    CareerWork = 2,
    HobbyInterest = 3,
    FamilyRelations = 4,
    ScheduleEvent = 5,
    PurchaseItem = 6,
    RulePolicy = 7,
}

impl ConceptFacet {
    pub const ALL: [Self; 8] = [
        Self::DietFood,
        Self::ResidenceLocation,
        Self::CareerWork,
        Self::HobbyInterest,
        Self::FamilyRelations,
        Self::ScheduleEvent,
        Self::PurchaseItem,
        Self::RulePolicy,
    ];

    #[inline]
    #[must_use]
    pub const fn bit(self) -> u8 {
        1u8 << (self as u8)
    }
}

const TITLE_PREFIXES: &[&str] = &[
    "dr.", "dr", "mr.", "mr", "mrs.", "mrs", "ms.", "ms", "prof.", "prof", "sir", "madam", "rev.",
    "rev", "hon.", "hon", "capt.", "capt",
];

const SUFFIX_TOKENS: &[&str] = &["jr.", "jr", "sr.", "sr", "ii", "iii", "iv", "phd", "md"];

#[must_use]
pub fn normalize_entity_alias(raw: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        if ch.is_alphanumeric() || ch == '\'' || ch == '\u{2019}' {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    for tok in &mut tokens {
        if let Some(stripped) = tok
            .strip_suffix("'s")
            .or_else(|| tok.strip_suffix("\u{2019}s"))
        {
            *tok = stripped.to_owned();
        } else if let Some(stripped) = tok
            .strip_suffix('\'')
            .or_else(|| tok.strip_suffix('\u{2019}'))
        {
            *tok = stripped.to_owned();
        }
    }
    tokens.retain(|t| !t.is_empty());
    while tokens.len() > 1
        && tokens
            .first()
            .is_some_and(|t| TITLE_PREFIXES.iter().any(|&p| p.trim_end_matches('.') == t))
    {
        tokens.remove(0);
    }
    while tokens.len() > 1
        && tokens
            .last()
            .is_some_and(|t| SUFFIX_TOKENS.iter().any(|&s| s.trim_end_matches('.') == t))
    {
        tokens.pop();
    }
    tokens.join(" ")
}

const DIET_FOOD_TERMS: &[&str] = &[
    "diet",
    "dietary",
    "food",
    "meal",
    "dinner",
    "lunch",
    "breakfast",
    "restaurant",
    "dining",
    "cuisine",
    "vegan",
    "vegetarian",
    "allergy",
    "allergic",
    "gluten",
    "dairy",
    "peanut",
    "nut",
    "halal",
    "kosher",
    "spicy",
    "coffee",
    "tea",
    "eat",
    "cook",
    "ambiance",
    "quiet",
];

const RESIDENCE_LOCATION_TERMS: &[&str] = &[
    "residence",
    "location",
    "home",
    "house",
    "apartment",
    "city",
    "town",
    "country",
    "state",
    "address",
    "neighborhood",
    "commute",
    "moved",
    "moving",
    "relocated",
    "live",
    "lives",
    "living",
    "hometown",
    "nationality",
    "origin",
    "citizenship",
    "heritage",
    "born",
];

const CAREER_WORK_TERMS: &[&str] = &[
    "career",
    "work",
    "job",
    "occupation",
    "role",
    "title",
    "company",
    "employer",
    "team",
    "manager",
    "engineer",
    "developer",
    "doctor",
    "teacher",
    "office",
    "salary",
    "promotion",
    "project",
    "colleague",
    "university",
    "college",
    "degree",
    "major",
    "graduated",
    "education",
    "profession",
];

const HOBBY_INTEREST_TERMS: &[&str] = &[
    "hobby",
    "hobbies",
    "interest",
    "interests",
    "sport",
    "sports",
    "music",
    "book",
    "books",
    "reading",
    "movie",
    "movies",
    "film",
    "game",
    "gaming",
    "hiking",
    "running",
    "painting",
    "photography",
    "travel",
    "guitar",
    "piano",
    "weekend",
    "camping",
    "cycling",
    "gardening",
    "pottery",
    "yoga",
    "meditation",
    "favorite",
    "prefer",
    "preference",
];

const FAMILY_RELATIONS_TERMS: &[&str] = &[
    "family",
    "spouse",
    "wife",
    "husband",
    "partner",
    "mother",
    "father",
    "mom",
    "dad",
    "sister",
    "brother",
    "sibling",
    "daughter",
    "son",
    "child",
    "children",
    "parent",
    "parents",
    "pet",
    "dog",
    "cat",
    "friend",
    "married",
    "marriage",
    "single",
    "divorced",
    "engaged",
    "fiance",
    "relationship",
    "boyfriend",
    "girlfriend",
    "wedding",
    "adopted",
];

const SCHEDULE_EVENT_TERMS: &[&str] = &[
    "schedule",
    "scheduled",
    "event",
    "meeting",
    "appointment",
    "deadline",
    "calendar",
    "flight",
    "trip",
    "vacation",
    "conference",
    "birthday",
    "anniversary",
    "timeline",
    "milestone",
    "date",
    "when",
];

const PURCHASE_ITEM_TERMS: &[&str] = &[
    "purchase",
    "purchased",
    "bought",
    "buy",
    "order",
    "ordered",
    "item",
    "product",
    "gift",
    "present",
    "brand",
    "model",
    "price",
    "budget",
    "warranty",
    "store",
    "shop",
    "device",
    "laptop",
    "phone",
    "coupon",
    "discount",
    "promo",
    "receipt",
    "shopping",
    "checkout",
    "kit",
];

const RULE_POLICY_TERMS: &[&str] = &[
    "rule",
    "rules",
    "policy",
    "policies",
    "schema",
    "format",
    "template",
    "protocol",
    "guideline",
    "guidelines",
    "instruction",
    "instructions",
    "rubric",
    "constraint",
    "forbid",
    "require",
    "classify",
    "label",
    "category",
    "example",
];

#[must_use]
pub const fn facet_expansion_terms(facet: ConceptFacet) -> &'static [&'static str] {
    match facet {
        ConceptFacet::DietFood => DIET_FOOD_TERMS,
        ConceptFacet::ResidenceLocation => RESIDENCE_LOCATION_TERMS,
        ConceptFacet::CareerWork => CAREER_WORK_TERMS,
        ConceptFacet::HobbyInterest => HOBBY_INTEREST_TERMS,
        ConceptFacet::FamilyRelations => FAMILY_RELATIONS_TERMS,
        ConceptFacet::ScheduleEvent => SCHEDULE_EVENT_TERMS,
        ConceptFacet::PurchaseItem => PURCHASE_ITEM_TERMS,
        ConceptFacet::RulePolicy => RULE_POLICY_TERMS,
    }
}

#[must_use]
pub fn concept_facet_mask(text: &str) -> u8 {
    let mut mask = 0u8;
    for raw in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-') {
        if raw.len() < 3 || raw.len() > 20 {
            continue;
        }
        for facet in ConceptFacet::ALL {
            if (mask & facet.bit()) != 0 {
                continue;
            }
            if facet_expansion_terms(facet)
                .iter()
                .any(|&w| raw.eq_ignore_ascii_case(w))
            {
                mask |= facet.bit();
            }
        }
        if mask == u8::MAX {
            break;
        }
    }
    mask
}

#[must_use]
pub fn detect_concept_facets(text: &str) -> Vec<ConceptFacet> {
    let mask = concept_facet_mask(text);
    ConceptFacet::ALL
        .into_iter()
        .filter(|f| (mask & f.bit()) != 0)
        .collect()
}
