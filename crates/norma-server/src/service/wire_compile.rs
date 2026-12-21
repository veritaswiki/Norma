use std::collections::BTreeMap;

use norma_core::{ArithmeticHeaderSnapshot, JsonValue, ToJson, VerificationReport};
use norma_store::{CompileResponse, ExplainReport};

use crate::blob_bridge::EvidenceSufficiencyReport;
use crate::iterative_planner::IterativePlanTrace;
use crate::mcp_dispatch::truncate_utf8_in_place;

pub(crate) struct WireCompilePayload {
    pub(crate) resp: CompileResponse,
    pub(super) available_spaces: Option<Vec<String>>,
    pub(super) space_hint: Option<String>,
    pub(super) dereferenced_blobs: Option<Vec<JsonValue>>,
    pub(super) deref_truncated: Option<bool>,
    pub(super) evidence_report: Option<EvidenceSufficiencyReport>,
    pub(super) iterative_trace: Option<IterativePlanTrace>,
    pub(super) arithmetic_headers: Option<ArithmeticHeaderSnapshot>,
    pub(super) verification_report: Option<VerificationReport>,
    pub(super) explanation: Option<ExplainReport>,
}

impl ToJson for WireCompilePayload {
    fn to_json(&self) -> JsonValue {
        let mut m = match self.resp.to_json() {
            JsonValue::Object(map) => map,
            _ => BTreeMap::new(),
        };
        if let Some(ref v) = self.available_spaces {
            m.insert("available_spaces".into(), v.to_json());
        }
        if let Some(ref v) = self.space_hint {
            m.insert("space_hint".into(), v.to_json());
        }
        if let Some(ref v) = self.dereferenced_blobs {
            m.insert("dereferenced_blobs".into(), JsonValue::Array(v.clone()));
        }
        if let Some(v) = self.deref_truncated {
            m.insert("deref_truncated".into(), v.to_json());
        }
        if let Some(ref v) = self.evidence_report {
            m.insert("evidence_report".into(), v.to_json());
        }
        if let Some(ref v) = self.iterative_trace {
            m.insert("iterative_trace".into(), v.to_json());
        }
        if let Some(ref v) = self.arithmetic_headers {
            m.insert("arithmetic_headers".into(), v.to_json());
        }
        if let Some(ref v) = self.verification_report {
            m.insert("verification_report".into(), v.to_json());
        }
        if let Some(ref v) = self.explanation {
            m.insert("explanation".into(), v.to_json());
        }
        JsonValue::Object(m)
    }

    fn write_json(&self, out: &mut String) {
        self.resp.write_json(out);
        let mut extras: Vec<(&str, JsonValue)> = Vec::new();
        if let Some(ref v) = self.available_spaces {
            extras.push(("available_spaces", v.to_json()));
        }
        if let Some(ref v) = self.space_hint {
            extras.push(("space_hint", v.to_json()));
        }
        if let Some(ref v) = self.dereferenced_blobs {
            extras.push(("dereferenced_blobs", JsonValue::Array(v.clone())));
        }
        if let Some(v) = self.deref_truncated {
            extras.push(("deref_truncated", v.to_json()));
        }
        if let Some(ref v) = self.evidence_report {
            extras.push(("evidence_report", v.to_json()));
        }
        if let Some(ref v) = self.iterative_trace {
            extras.push(("iterative_trace", v.to_json()));
        }
        if let Some(ref v) = self.arithmetic_headers {
            extras.push(("arithmetic_headers", v.to_json()));
        }
        if let Some(ref v) = self.verification_report {
            extras.push(("verification_report", v.to_json()));
        }
        if let Some(ref v) = self.explanation {
            extras.push(("explanation", v.to_json()));
        }
        if !extras.is_empty() && out.ends_with('}') {
            out.pop();
            for (k, val) in extras {
                out.push(',');
                k.write_json(out);
                out.push(':');
                val.write_json(out);
            }
            out.push('}');
        }
    }
}

impl WireCompilePayload {
    pub(crate) fn into_wire_json(self) -> String {
        let mut s = String::new();
        self.write_json(&mut s);
        s
    }

    pub(super) fn into_capped_json(mut self, max_bytes: usize) -> String {
        let ser = |p: &Self| {
            let mut s = String::new();
            p.write_json(&mut s);
            s
        };
        let mut s = ser(&self);
        if s.len() > max_bytes && self.dereferenced_blobs.is_some() {
            self.dereferenced_blobs = Some(Vec::new());
            self.deref_truncated = Some(true);
            s = ser(&self);
        }
        if s.len() > max_bytes && self.evidence_report.is_some() {
            self.evidence_report = None;
            s = ser(&self);
        }
        if s.len() > max_bytes
            && (self.iterative_trace.is_some()
                || self.arithmetic_headers.is_some()
                || self.verification_report.is_some())
        {
            self.iterative_trace = None;
            self.arithmetic_headers = None;
            self.verification_report = None;
            s = ser(&self);
        }
        if s.len() > max_bytes && self.explanation.is_some() {
            self.explanation = None;
            s = ser(&self);
        }
        if s.len() > max_bytes {
            let next = self
                .resp
                .full_text
                .len()
                .saturating_sub(s.len() - max_bytes + 64);
            truncate_utf8_in_place(&mut self.resp.full_text, next);
            s = ser(&self);
        }
        if s.len() > max_bytes {
            self.resp.handles_block.clear();
            self.resp.delta_block.clear();
            self.resp.prefix_block.clear();
            s = ser(&self);
        }
        if s.len() > max_bytes && self.resp.tier0_direct_answer.is_some() {
            self.resp.tier0_direct_answer = None;
            s = ser(&self);
        }
        if s.len() > max_bytes {
            truncate_utf8_in_place(&mut s, max_bytes);
        }
        s
    }
}
