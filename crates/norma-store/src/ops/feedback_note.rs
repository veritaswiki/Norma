use norma_core::{AtomKind, AtomValue, Cardinality, ScopeKey, WitnessKind};

use crate::NormaStore;
use crate::error::StoreError;

use super::types::{AssertRequest, AssertResponse};

#[derive(Clone, Debug)]
pub struct FeedbackNoteRequest {
    pub space_id: String,
    pub target_scope: ScopeKey,
    pub subject: String,
    pub slot: String,
    pub finding: String,
    pub evidence_ref: String,
    pub frame_id: Option<String>,
    pub actor_harness: String,
    pub actor_agent: String,
    pub session_id: String,
    pub now_ms: Option<i64>,
}

impl FeedbackNoteRequest {
    #[must_use]
    pub fn new(
        space_id: impl Into<String>,
        subject: impl Into<String>,
        slot: impl Into<String>,
        finding: impl Into<String>,
    ) -> Self {
        Self {
            space_id: space_id.into(),
            target_scope: ScopeKey::global(),
            subject: subject.into(),
            slot: slot.into(),
            finding: finding.into(),
            evidence_ref: String::new(),
            frame_id: None,
            actor_harness: "cli".to_string(),
            actor_agent: "norma-feedback-note".to_string(),
            session_id: "default".to_string(),
            now_ms: None,
        }
    }
}

impl NormaStore {
    pub fn record_feedback_note(
        &self,
        req: FeedbackNoteRequest,
    ) -> Result<AssertResponse, StoreError> {
        let subject = req.subject.trim();
        let slot = req.slot.trim();
        let finding = req.finding.trim();
        if subject.is_empty() || slot.is_empty() || finding.is_empty() {
            return Err(StoreError::InvalidInput(
                "feedback note requires non-empty subject, slot, and finding".to_string(),
            ));
        }
        let kind = AtomKind::State {
            subject: subject.to_string(),
            slot: slot.to_string(),
            cardinality: Cardinality::Single,
            value: AtomValue::Literal(finding.to_string()),
        };
        let mut assert_req = AssertRequest::new(
            req.space_id,
            req.target_scope,
            kind,
            WitnessKind::ModelAssertion,
        );
        assert_req.evidence_ref = req.evidence_ref;
        assert_req.frame_id = req.frame_id;
        assert_req.actor_harness = if req.actor_harness.trim().is_empty() {
            "cli".to_string()
        } else {
            req.actor_harness
        };
        assert_req.actor_agent = if req.actor_agent.trim().is_empty() {
            "norma-feedback-note".to_string()
        } else {
            req.actor_agent
        };
        assert_req.session_id = if req.session_id.trim().is_empty() {
            "default".to_string()
        } else {
            req.session_id
        };
        assert_req.now_ms = req.now_ms;
        self.assert_atom(assert_req)
    }
}
