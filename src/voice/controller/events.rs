//! Decode helper callbacks here. Only the foreground session can initiate delivery.
use super::Controller;
use crate::voice::transcripts::MAX_CHARS;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Event<'a> {
    Starting,
    Started,
    Finalizing,
    Partial {
        text: Option<&'a str>,
    },
    Final {
        text: Option<&'a str>,
        previous_text: Option<&'a str>,
        #[serde(default)]
        requires_review: bool,
    },
    Output {
        result: Option<&'a str>,
    },
    Cancelled,
    Error {
        code: Option<&'a str>,
        text: Option<&'a str>,
        previous_text: Option<&'a str>,
    },
}

fn bounded(text: &str) -> String {
    text.chars().take(MAX_CHARS).collect()
}

impl Controller {
    pub fn native_event(&mut self, event: Value) {
        match event["type"].as_str() {
            Some("permissions") => return self.permissions(&event),
            Some("copyReceipt") => {
                if let Some(id) = event["requestId"].as_str() {
                    self.copy_receipt(id, event["copied"] == true);
                }
                return;
            }
            _ => {}
        }
        let Some(id) = event["sessionId"].as_str() else {
            return;
        };
        let Ok(update) = Event::deserialize(&event) else {
            return;
        };
        if self.view.session_id.as_deref() == Some(id) {
            self.current_event(id, update);
        } else {
            self.background_event(id, update);
        }
    }

    fn permissions(&mut self, event: &Value) {
        self.view.permission_revision = self.view.permission_revision.wrapping_add(1);
        self.view.available = true;
        self.use_configured_trigger = event["useConfiguredTrigger"] == true;
        self.view.supports_processed_text = event["supportsProcessedText"] == true;
        if self.view.status == "unavailable" {
            self.view.status = "idle".into();
        }
        self.view.microphone = event["microphone"].as_str().unwrap_or("unknown").into();
        self.view.speech = event["speech"].as_str().unwrap_or("unknown").into();
        self.view.accessibility = event["accessibility"] == true;
        if self.active() && !self.view.can_record() {
            let _ = self.cancel();
            self.view.error = Some("VOICE_PERMISSION_REQUIRED".into());
        }
    }

    fn current_event(&mut self, id: &str, update: Event<'_>) {
        match update {
            Event::Starting | Event::Started if self.view.status == "recording" => {
                let phase = if matches!(update, Event::Starting) {
                    "starting"
                } else {
                    "recording"
                };
                self.view.capture_phase = Some(phase.into());
            }
            Event::Finalizing if self.view.status == "recording" => {
                self.view.capture_phase = Some("finalizing".into());
                self.view.status = "finalizing".into();
            }
            Event::Partial { text } if self.view.accepts_transcript() => {
                self.view.text = bounded(text.unwrap_or_default());
            }
            Event::Final {
                text,
                previous_text,
                requires_review,
            } if self.view.accepts_transcript() => {
                self.reset_press();
                self.view.text = bounded(text.unwrap_or_default());
                self.view.status = "completed".into();
                self.view.capture_phase = None;
                self.view.requires_review = requires_review;
                self.deliver(id, previous_text);
            }
            Event::Output { result } => self.output(id, result),
            Event::Cancelled => self.clear_session(),
            Event::Error { code, .. } => {
                self.retain_current(None, true);
                self.view.capture_phase = None;
                self.reset_press();
                self.view.status = "failed".into();
                self.view.error = Some(code.unwrap_or("VOICE_ERROR").into());
            }
            _ => {}
        }
    }

    fn background_event(&mut self, id: &str, update: Event<'_>) {
        let Some(previous) = self.finishing.get_mut(id).filter(|f| !f.cloud) else {
            return;
        };
        let (text, previous_text, review) = match update {
            Event::Partial { text } => {
                previous.text = bounded(text.unwrap_or_default());
                return;
            }
            Event::Final {
                text,
                previous_text,
                requires_review,
            } => (text, previous_text, requires_review),
            Event::Error {
                text,
                previous_text,
                ..
            } => (text, previous_text, true),
            Event::Cancelled => {
                self.finishing.remove(id);
                return;
            }
            _ => return,
        };
        self.transcripts
            .retain(id, text.unwrap_or(&previous.text), previous_text, review);
        self.finishing.remove(id);
        self.refresh_transcripts();
    }
}
