use std::collections::BTreeMap;
use std::time::Instant;

use norma_core::{JsonValue, ToJson, json_obj};
use norma_store::{
    CompileRequest, DEFAULT_RECALL_LIMIT, ExplainReport, MAX_RECALL_LIMIT, RecallRequest,
};

use crate::mcp_dispatch::opt_non_empty;

use super::{NormaService, ServiceError, attach_guidance, elapsed_us};

impl NormaService<'_> {
    pub(super) fn compile_explain_req(req: &CompileRequest) -> RecallRequest {
        RecallRequest {
            space_id: req.space_id.clone(),
            target_scope: req.target_scope.clone(),
            query: req.query.clone(),
            active_symbols: req.active_symbols.clone(),
            limit: DEFAULT_RECALL_LIMIT,
            include_quarantine: req.include_quarantine,
            session_id: Some(req.session_id.clone()),
            check_file_anchors: req.check_file_anchors,
            workspace_dir: req.workspace_dir.clone(),
            now_ms: req.now_ms,
            question_date: req.question_date.clone(),
            reference_timestamp_ms: req.reference_timestamp_ms,
            external_semantic_seeds: req.external_semantic_seeds.clone(),
            explain: false,
        }
    }

    pub(super) fn run_compile_explain(&self, req: Option<&RecallRequest>) -> Option<ExplainReport> {
        req.and_then(|er| self.store.explain_recall(er).ok())
    }

    pub(crate) fn recall_uds(
        &self,
        body: &[u8],
        hsid: Option<String>,
        external_semantic_seeds: Vec<(String, u64)>,
    ) -> Result<JsonValue, ServiceError> {
        let t0 = Instant::now();
        let (p, sp, om, scope, sid) = self.unpack_uds_q(body, hsid)?;
        let limit = match p.limit {
            Some(0) => {
                return Err(ServiceError::BadJson(
                    json_obj!({ "error": "invalid_limit", "detail": "limit must be >= 1" }),
                ));
            }
            Some(v) => v.min(MAX_RECALL_LIMIT),
            None => DEFAULT_RECALL_LIMIT,
        };
        let mut req = RecallRequest {
            space_id: sp,
            target_scope: scope,
            query: p.query.unwrap_or_default(),
            active_symbols: p.active_symbols,
            limit,
            include_quarantine: p.include_quarantine,
            session_id: sid,
            check_file_anchors: p.check_file_anchors,
            workspace_dir: opt_non_empty(p.workspace_dir).map(std::path::PathBuf::from),
            now_ms: p.now_ms,
            question_date: opt_non_empty(p.question_date),
            reference_timestamp_ms: p.reference_timestamp_ms,
            external_semantic_seeds,
            explain: p.explain,
        };
        self.check_read(&req.space_id, om, &mut req.query)?;
        self.scrub_opt_ingress(&req.space_id, "question_date", &mut req.question_date)?;
        let (sp, seq, cands, hits, explanation, g) =
            if om && !self.caller.allows_space(&req.space_id) {
                (
                    req.space_id.clone(),
                    0,
                    0,
                    vec![],
                    None,
                    self.empty_space_guidance(&req.space_id, true),
                )
            } else {
                let r = self
                    .store
                    .recall(&req)
                    .map_err(|e| ServiceError::BadRequest(e.to_string()))?;
                let g = r
                    .hits
                    .is_empty()
                    .then(|| self.empty_space_guidance(&r.space_id, om))
                    .flatten();
                (
                    r.space_id,
                    r.snapshot_seq,
                    r.total_candidates,
                    r.hits,
                    r.explanation,
                    g,
                )
            };
        let mut m = BTreeMap::new();
        m.insert("space_id".into(), sp.to_json());
        m.insert("snapshot_seq".into(), seq.to_json());
        m.insert("total_candidates".into(), cands.to_json());
        m.insert("elapsed_us".into(), elapsed_us(t0).to_json());
        m.insert("hits".into(), hits.to_json());
        if let Some(exp) = explanation {
            m.insert("explanation".into(), exp.to_json());
        }
        let mut out = JsonValue::Object(m);
        attach_guidance(&mut out, g);
        Ok(out)
    }
}
