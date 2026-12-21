use std::collections::BTreeMap;

use crate::doctree_v3::{
    analyze_subquery_coverage_impl, build_doctree_v3_pyramid_impl, render_doctree_all_arcs_impl,
    slice_blob_tiles_4mib_impl,
};
use crate::json::{JsonValue, ToJson};

pub const MAX_INDEXED_BLOB_BYTES: usize = 4 * 1024 * 1024;
pub const BLOB_TILE_TARGET_TOKENS: u16 = 800;
pub const BLOB_TILE_OVERLAP_TOKENS: u16 = 96;
pub const MAX_BLOB_TILES_4MIB: usize = 3_072;
pub const DOCTREE_L3_MAX_TOKENS: u32 = 1_200;
pub const DOCTREE_L3_MAX_BYTES: usize = 4_800;
pub const DOCTREE_L3_PLUS_L2_TARGET_MIN_BYTES: usize = 10_240;
pub const DOCTREE_L3_PLUS_L2_MAX_BYTES: usize = 14_336;
pub const DOCTREE_MAX_DEREF_BYTES: usize = 16_384;
pub const THREE_ACT_ACT1_QUOTA_PCT: u8 = 35;
pub const THREE_ACT_ACT2_QUOTA_PCT: u8 = 40;
pub const THREE_ACT_ACT3_QUOTA_PCT: u8 = 25;
pub const THREE_ACT_ACT1_BYTE_END_PCT: u8 = 20;
pub const THREE_ACT_ACT2_BYTE_END_PCT: u8 = 80;
pub const MAX_NEIGHBOR_TURN_RADIUS: u8 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NarrativeSliceAblationConfig {
    pub enabled: bool,
    pub blob_tile_4mib: bool,
    pub doctree_v3_pyramid: bool,
    pub drilldown_s2: bool,
}

impl Default for NarrativeSliceAblationConfig {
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

impl NarrativeSliceAblationConfig {
    #[must_use]
    pub const fn all_enabled() -> Self {
        Self {
            enabled: true,
            blob_tile_4mib: true,
            doctree_v3_pyramid: true,
            drilldown_s2: true,
        }
    }

    #[must_use]
    pub const fn all_disabled() -> Self {
        Self {
            enabled: false,
            blob_tile_4mib: false,
            doctree_v3_pyramid: false,
            drilldown_s2: false,
        }
    }

    #[must_use]
    pub fn from_env() -> Self {
        let enabled = env_flag("NORMA_V3_04_ENABLED", true);
        if !enabled {
            return Self::all_disabled();
        }
        Self {
            enabled: true,
            blob_tile_4mib: env_flag("NORMA_V3_04_BLOB_TILE_4MIB", true),
            doctree_v3_pyramid: env_flag("NORMA_V3_04_DOCTREE_V3", true),
            drilldown_s2: env_flag("NORMA_V3_04_DRILLDOWN_S2", true),
        }
    }

    #[must_use]
    pub const fn is_blob_tile_4mib_active(self) -> bool {
        self.enabled && self.blob_tile_4mib
    }

    #[must_use]
    pub const fn is_doctree_v3_active(self) -> bool {
        self.enabled && self.doctree_v3_pyramid
    }

    #[must_use]
    pub const fn is_drilldown_s2_active(self) -> bool {
        self.enabled && self.drilldown_s2
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlobTileSpan {
    pub tile_idx: u16,
    pub byte_start: u32,
    pub byte_end: u32,
    pub token_est: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocTreeV3ChapterArc {
    pub chapter_id: String,
    pub heading: String,
    pub act: u8,
    pub key_entities: Vec<String>,
    pub arc_sentences: Vec<String>,
    pub blob_id: String,
    pub byte_start: u32,
    pub byte_end: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocTreeV3Pyramid {
    pub doc_id: String,
    pub blob_id: String,
    pub total_bytes: usize,
    pub l3_synopsis: String,
    pub l3_bytes: usize,
    pub l2_arcs: Vec<DocTreeV3ChapterArc>,
    pub l3_plus_l2_bytes: usize,
    pub act1_bytes: usize,
    pub act2_bytes: usize,
    pub act3_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubqueryLegCoverage {
    pub leg_id: u8,
    pub leg_query: String,
    pub covered: bool,
    pub matched_terms: Vec<String>,
    pub missing_terms: Vec<String>,
    pub top_confidence_milli: u32,
}

impl ToJson for SubqueryLegCoverage {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("leg_id".into(), self.leg_id.to_json());
        m.insert("leg_query".into(), self.leg_query.to_json());
        m.insert("covered".into(), self.covered.to_json());
        m.insert("matched_terms".into(), self.matched_terms.to_json());
        m.insert("missing_terms".into(), self.missing_terms.to_json());
        m.insert(
            "top_confidence_milli".into(),
            self.top_confidence_milli.to_json(),
        );
        JsonValue::Object(m)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocTreeOutlineEntry {
    pub chapter_id: String,
    pub heading: String,
    pub act: u8,
    pub key_entities: Vec<String>,
    pub blob_id: String,
    pub byte_start: u32,
    pub byte_end: u32,
}

impl ToJson for DocTreeOutlineEntry {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("chapter_id".into(), self.chapter_id.to_json());
        m.insert("heading".into(), self.heading.to_json());
        m.insert("act".into(), self.act.to_json());
        m.insert("key_entities".into(), self.key_entities.to_json());
        m.insert("blob_id".into(), self.blob_id.to_json());
        m.insert("byte_start".into(), self.byte_start.to_json());
        m.insert("byte_end".into(), self.byte_end.to_json());
        JsonValue::Object(m)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecommendedDeref {
    pub kind: String,
    pub target_id: String,
    pub byte_offset: u32,
    pub byte_limit: u32,
    pub neighbor_turn_radius: u8,
    pub section_id: Option<String>,
    pub score_milli: u32,
    pub reason: String,
}

impl ToJson for RecommendedDeref {
    fn to_json(&self) -> JsonValue {
        let mut m = BTreeMap::new();
        m.insert("kind".into(), self.kind.to_json());
        m.insert("target_id".into(), self.target_id.to_json());
        m.insert("byte_offset".into(), self.byte_offset.to_json());
        m.insert("byte_limit".into(), self.byte_limit.to_json());
        m.insert(
            "neighbor_turn_radius".into(),
            self.neighbor_turn_radius.to_json(),
        );
        if let Some(ref sid) = self.section_id {
            m.insert("section_id".into(), sid.to_json());
        }
        m.insert("score_milli".into(), self.score_milli.to_json());
        m.insert("reason".into(), self.reason.to_json());
        JsonValue::Object(m)
    }
}

pub trait NarrativeSlicingSubEngine: Send + Sync {
    fn config(&self) -> NarrativeSliceAblationConfig;
    fn slice_blob_tiles_4mib(&self, text: &str) -> Vec<BlobTileSpan>;
    fn build_doctree_v3_pyramid(
        &self,
        doc_id: &str,
        blob_id: &str,
        text: &str,
        l3_budget_tokens: u32,
    ) -> DocTreeV3Pyramid;
    fn render_doctree_all_arcs(&self, pyramid: &DocTreeV3Pyramid, max_bytes: usize) -> String;
    fn analyze_subquery_coverage(
        &self,
        query: &str,
        compiled_text_lower: &str,
    ) -> Vec<SubqueryLegCoverage>;
}

#[derive(Clone, Copy, Debug)]
pub struct DefaultNarrativeSlicingEngine {
    cfg: NarrativeSliceAblationConfig,
}

impl Default for DefaultNarrativeSlicingEngine {
    fn default() -> Self {
        Self {
            cfg: NarrativeSliceAblationConfig::from_env(),
        }
    }
}

impl DefaultNarrativeSlicingEngine {
    #[must_use]
    pub const fn new(cfg: NarrativeSliceAblationConfig) -> Self {
        Self { cfg }
    }

    #[must_use]
    pub fn from_env() -> Self {
        Self {
            cfg: NarrativeSliceAblationConfig::from_env(),
        }
    }
}

impl NarrativeSlicingSubEngine for DefaultNarrativeSlicingEngine {
    fn config(&self) -> NarrativeSliceAblationConfig {
        self.cfg
    }

    fn slice_blob_tiles_4mib(&self, text: &str) -> Vec<BlobTileSpan> {
        if !self.cfg.is_blob_tile_4mib_active() {
            return Vec::new();
        }
        slice_blob_tiles_4mib_impl(text)
    }

    fn build_doctree_v3_pyramid(
        &self,
        doc_id: &str,
        blob_id: &str,
        text: &str,
        l3_budget_tokens: u32,
    ) -> DocTreeV3Pyramid {
        if !self.cfg.is_doctree_v3_active() {
            return DocTreeV3Pyramid {
                doc_id: doc_id.to_owned(),
                blob_id: blob_id.to_owned(),
                total_bytes: 0,
                l3_synopsis: String::new(),
                l3_bytes: 0,
                l2_arcs: Vec::new(),
                l3_plus_l2_bytes: 0,
                act1_bytes: 0,
                act2_bytes: 0,
                act3_bytes: 0,
            };
        }
        build_doctree_v3_pyramid_impl(doc_id, blob_id, text, l3_budget_tokens)
    }

    fn render_doctree_all_arcs(&self, pyramid: &DocTreeV3Pyramid, max_bytes: usize) -> String {
        if !self.cfg.is_doctree_v3_active() {
            return String::new();
        }
        render_doctree_all_arcs_impl(pyramid, max_bytes)
    }

    fn analyze_subquery_coverage(
        &self,
        query: &str,
        compiled_text_lower: &str,
    ) -> Vec<SubqueryLegCoverage> {
        if !self.cfg.is_drilldown_s2_active() {
            return Vec::new();
        }
        analyze_subquery_coverage_impl(query, compiled_text_lower)
    }
}
