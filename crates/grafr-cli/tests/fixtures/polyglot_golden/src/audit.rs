pub struct AuditSink;

impl AuditSink {
    pub fn record_audit_trace(&self, context: &str) {
        let _ = context;
    }
}

pub struct InHouseAuditJournal;

impl InHouseAuditJournal {
    pub fn append_compliance_frame(&self, entity_id: &str, event_kind: &str) -> bool {
        !entity_id.trim().is_empty() && !event_kind.trim().is_empty()
    }
}
