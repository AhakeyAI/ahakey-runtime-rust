//! Numeric, local-only identity for matching a hook to a foreground terminal.
//! It has no effect on routing a key press or on an authorization decision.
use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Terminal {
    pub device: u32,
    pub process_group: i32,
    pub leader_started_seconds: u64,
    pub leader_started_microseconds: u64,
}
