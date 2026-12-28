//! Route eligible final text to cloud processing, native paste or retained review.
use super::Controller;
use crate::voice::Processing;
use serde_json::json;

impl Controller {
    pub(super) fn deliver(&mut self, id: &str, previous_text: Option<&str>) {
        if self.session_cloud && !self.view.supports_processed_text {
            self.view.processing_error = Some("AHATYPE_HELPER_UPDATE_REQUIRED".into());
        }
        if self.view.requires_review || self.view.text.is_empty() {
            self.retain_current(previous_text, self.view.requires_review);
        } else if self.session_cloud && self.view.supports_processed_text {
            self.view.status = "processing".into();
            let _ = self.send(json!({"command":"processing", "sessionId":id}));
            self.pending_processing = Some(Processing {
                id: id.to_owned(),
                text: self.view.text.clone(),
            });
        } else if self.session_auto_insert {
            self.dispatch_output(json!({"command":"insert", "sessionId":id}));
        } else {
            self.retain_current(previous_text, false);
        }
    }

    pub fn processed(&mut self, id: &str, result: crate::cloud::Processed) {
        if self.view.session_id.as_deref() != Some(id) || self.view.status != "processing" {
            if self.finishing.get(id).is_some_and(|p| p.cloud) {
                self.finishing.remove(id);
                self.transcripts.retain(id, &result.text, None, false);
                self.refresh_transcripts();
            }
            return;
        }
        self.view.text = result.text;
        self.view.processing_error = result.failure.map(|f| f.code().into());
        self.view.status = "completed".into();
        self.dispatch_output(
            json!({"command":"resolve", "sessionId":id, "text":self.view.text,
            "autoInsert":self.session_auto_insert, "failure":self.view.processing_error}),
        );
    }

    fn dispatch_output(&mut self, command: serde_json::Value) {
        if let Err(error) = self.send(command) {
            self.view.error = Some(error.0.into());
            self.retain_current(None, false);
        } else if self.session_auto_insert {
            self.view.status = "inserting".into();
        } else {
            self.retain_current(None, false);
        }
    }

    pub(super) fn output(&mut self, id: &str, result: Option<&str>) {
        match self.view.status.as_str() {
            "inserting" | "completed" => {}
            "processing" if result == Some("copied") => {}
            _ => return,
        }
        self.view.status = "completed".into();
        self.view.output = result.map(str::to_owned);
        match result {
            Some("copied") => {
                self.transcripts.copied_current(id);
                self.refresh_transcripts();
            }
            Some("pasteSent") => {}
            _ => self.retain_current(None, self.view.requires_review),
        }
    }

    pub(super) fn copy_receipt(&mut self, request: &str, copied: bool) {
        if let Some(entry) = self.transcripts.receipt(request, copied)
            && self.view.session_id.as_deref() == Some(&entry.id)
        {
            self.view.text = entry.text;
            self.view.requires_review = false;
            self.view.output = Some("copied".into());
        }
        self.refresh_transcripts();
    }

    pub fn refresh_transcripts(&mut self) {
        self.view.deferred_transcripts = self.transcripts.summaries();
    }

    pub(super) fn retain_current(&mut self, previous: Option<&str>, review: bool) {
        if let Some(id) = &self.view.session_id {
            self.transcripts
                .retain(id, &self.view.text, previous, review);
            self.refresh_transcripts();
        }
    }

    pub fn helper_lost(&mut self) {
        if self.active() {
            self.retain_current(None, true);
        }
        for (id, text) in std::mem::take(&mut self.finishing) {
            self.transcripts.retain(&id, &text.text, None, true);
        }
        self.transcripts.disconnect();
        self.refresh_transcripts();
    }
}
