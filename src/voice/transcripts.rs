//! Volatile retained text. Snapshots carry summaries, not the entire history.
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::sync::oneshot;
use uuid::Uuid;

pub(super) const MAX_CHARS: usize = 16_384;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    pub revision: u64,
    pub text: String,
    pub previous_text: Option<String>,
    pub requires_review: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub id: String,
    pub revision: u64,
    pub preview: String,
    pub requires_review: bool,
}
#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Request {
    Read {
        id: String,
    },
    Edit {
        id: String,
        revision: u64,
        text: String,
    },
    Copy {
        id: String,
        revision: u64,
        #[serde(default)]
        confirmed_review: bool,
    },
}
struct Pending {
    id: String,
    revision: u64,
    result: oneshot::Sender<bool>,
    deadline: tokio::time::Instant,
}
#[derive(Default)]
pub struct Store {
    entries: Vec<Entry>,
    pending: BTreeMap<String, Pending>,
}
impl Store {
    pub fn retain(&mut self, id: &str, text: &str, previous: Option<&str>, review: bool) {
        if text.trim().is_empty() || self.entries.iter().any(|e| e.id == id) {
            return;
        }
        self.entries.push(Entry {
            id: id.into(),
            revision: 1,
            text: text.into(),
            previous_text: previous.map(str::to_owned),
            requires_review: review,
        });
    }
    pub fn summaries(&self) -> Vec<Summary> {
        self.entries
            .iter()
            .rev()
            .map(|e| Summary {
                id: e.id.clone(),
                revision: e.revision,
                preview: e.text.chars().take(160).collect(),
                requires_review: e.requires_review,
            })
            .collect()
    }
    pub fn read(&self, id: &str) -> Result<Entry> {
        self.entries
            .iter()
            .find(|e| e.id == id)
            .cloned()
            .ok_or(Error("VOICE_TRANSCRIPT_NOT_FOUND"))
    }
    pub fn edit(&mut self, id: &str, revision: u64, text: String) -> Result<Entry> {
        if text.chars().count() > MAX_CHARS {
            return Err(Error("INVALID_PARAMS"));
        }
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.id == id)
            .ok_or(Error("VOICE_TRANSCRIPT_NOT_FOUND"))?;
        if entry.revision != revision {
            return Err(Error("VOICE_TRANSCRIPT_CHANGED"));
        }
        if !entry.requires_review {
            return Err(Error("VOICE_REVIEW_NOT_REQUIRED"));
        }
        entry.text = text;
        entry.revision += 1;
        Ok(entry.clone())
    }
    pub fn begin_copy(
        &mut self,
        id: &str,
        revision: u64,
        confirmed: bool,
    ) -> Result<(String, Value, oneshot::Receiver<bool>)> {
        let entry = self.read(id)?;
        if entry.revision != revision {
            return Err(Error("VOICE_TRANSCRIPT_CHANGED"));
        }
        if entry.requires_review && !confirmed {
            return Err(Error("VOICE_REVIEW_REQUIRED"));
        }
        if entry.text.trim().is_empty() {
            return Err(Error("INVALID_PARAMS"));
        }
        if self.pending.values().any(|p| p.id == id) {
            return Err(Error("VOICE_COPY_PENDING"));
        }
        let request = Uuid::new_v4().to_string();
        let (sender, receiver) = oneshot::channel();
        self.pending.insert(
            request.clone(),
            Pending {
                id: id.into(),
                revision,
                result: sender,
                deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(3),
            },
        );
        Ok((
            request.clone(),
            json!({"command":"copyText", "requestId":request, "sessionId":id, "text":entry.text}),
            receiver,
        ))
    }
    pub fn receipt(&mut self, request: &str, copied: bool) -> Option<Entry> {
        let pending = self.pending.remove(request)?;
        let copied = copied && tokio::time::Instant::now() < pending.deadline;
        let entry = if copied {
            self.entries
                .iter()
                .find(|e| e.id == pending.id && e.revision == pending.revision)
                .cloned()
        } else {
            None
        };
        if entry.is_some() {
            self.entries.retain(|e| e.id != pending.id);
        }
        let _ = pending.result.send(copied);
        entry
    }
    pub fn expire(&mut self, request: &str) {
        self.pending.remove(request);
    }
    pub fn disconnect(&mut self) {
        self.pending.clear();
    }
    pub fn copied_current(&mut self, id: &str) {
        self.entries.retain(|e| e.id != id || e.requires_review);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn review_copy_and_edits_require_current_revision_and_receipt() {
        {
            let mut store = Store::default();
            store.retain("a", &"word ".repeat(1000), Some("prior"), true);
            store.edit("a", 1, "corrected".into()).unwrap();
            store.retain("a", "stale", None, false);
            assert_eq!(store.read("a").unwrap().text, "corrected");
            assert!(store.edit("a", 1, "conflict".into()).is_err());
            assert!(store.summaries()[0].preview.chars().count() <= 160);
        }

        {
            let mut store = Store::default();
            store.retain("a", "new", Some("old"), true);
            assert!(store.begin_copy("a", 1, false).is_err());
            let (request, _, response) = store.begin_copy("a", 1, true).unwrap();
            let _ = store.receipt("wrong", true);
            assert!(store.read("a").is_ok());
            let _ = store.receipt(&request, false);
            assert!(!response.await.unwrap());
            assert!(store.read("a").is_ok());
            let entry = store.edit("a", 1, "reviewed".into()).unwrap();
            let (request, command, response) = store.begin_copy("a", entry.revision, true).unwrap();
            assert_eq!(command["text"], "reviewed");
            let _ = store.receipt(&request, true);
            assert!(response.await.unwrap());
            assert!(store.read("a").is_err());
        }

        {
            let mut store = Store::default();
            store.retain("a", "first", None, true);
            let (request, _, response) = store.begin_copy("a", 1, true).unwrap();
            store.edit("a", 1, "updated".into()).unwrap();
            let _ = store.receipt(&request, true);
            assert!(response.await.unwrap());
            assert_eq!(store.read("a").unwrap().text, "updated");
            let (request, _, response) = store.begin_copy("a", 2, true).unwrap();
            store.expire(&request);
            let _ = store.receipt(&request, true);
            assert!(response.await.is_err());
            assert!(store.read("a").is_ok());
        }
    }
}
