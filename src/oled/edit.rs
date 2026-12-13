//! Native screen proposals: freeze each slot's metadata and verify every target.
use super::{Entry, FRAME_BYTES, Resource, Target};
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Baseline {
    pub profile: String,
    pub entry: Entry,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditItem {
    pub target: Target,
    pub resource_id: String,
    pub baseline: Baseline,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Edit {
    pub operation_id: String,
    pub device_id: String,
    pub base_token: String,
    pub items: Vec<EditItem>,
}
impl Edit {
    pub fn validate(&self) -> Result<()> {
        if self.operation_id.is_empty()
            || self.operation_id.len() > 128
            || self.device_id.is_empty()
            || self.device_id.len() > 256
            || self.base_token.is_empty()
            || self.base_token.len() > 128
            || self.items.is_empty()
            || self.items.len() > 4
        {
            return Err(Error("INVALID_PARAMS"));
        }
        let mut targets = std::collections::BTreeSet::new();
        let mut scope = None;
        for item in &self.items {
            let id = item.target.entry()?;
            let group = if id < 16 { id / 4 } else { 4 };
            if !targets.insert(id)
                || scope.is_some_and(|s| s != group)
                || !super::integrity::valid_id(&item.resource_id)
                || item.target != item.baseline.entry.target
                || !item.baseline.valid()
            {
                return Err(Error("INVALID_PARAMS"));
            }
            scope = Some(group);
        }
        Ok(())
    }
    pub fn canonicalize(&mut self) {
        self.items
            .sort_by_key(|item| item.target.entry().unwrap_or(255));
    }
}
impl Baseline {
    pub fn valid(&self) -> bool {
        !self.profile.is_empty() && self.profile.len() <= 64 && self.entry.writable_baseline()
    }
}
impl Entry {
    pub fn writable_baseline(&self) -> bool {
        self.target.entry().is_ok()
            && self.max_frames == self.target.max_frames()
            && if self.valid {
                self.write_state == "valid"
                    && self.frame_count > 0
                    && self.frame_count <= self.max_frames
                    && self.byte_length == u32::from(self.frame_count) * FRAME_BYTES as u32
            } else {
                matches!(self.write_state.as_str(), "empty" | "invalid")
                    && self.frame_count == 0
                    && self.byte_length == 0
                    && self.crc32 == 0
            }
    }
    pub fn matches_resource(&self, resource: &Resource) -> bool {
        self.writable_baseline()
            && self.valid
            && self.frame_count == resource.frame_count
            && self.byte_length as usize == resource.byte_length
            && self.crc32 == resource.crc32
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Conflict {
    pub current: Vec<Baseline>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Receipt {
    pub resource_id: String,
    pub baseline: Baseline,
}
