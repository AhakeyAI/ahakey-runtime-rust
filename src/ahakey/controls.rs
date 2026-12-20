//! One typed operation per request. The device worker owns all BLE exchanges.
use crate::error::{Error, Result};
use serde::Deserialize;
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub device_id: String,
    pub connection_id: String,
    pub control: Control,
}
#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Control {
    Presentation {
        multi: bool,
    },
    Reconnect {},
    ReadRestore {},
    VerifyRestore {
        baseline: crate::voice::initialization::RestoreStatus,
    },
    Restore {
        baseline: crate::voice::initialization::RestoreStatus,
        confirmed: bool,
        #[serde(rename = "usbPowerConfirmed")]
        usb_power_confirmed: bool,
    },
    ReadStandby {},
    Standby {
        baseline: u16,
        minutes: u16,
    },
    Mode {
        baseline: u8,
        mode: u8,
    },
    Rename {
        name: String,
    },
    ReadLights {
        mode: u8,
    },
    Light {
        mode: u8,
        state: u8,
        baseline: u8,
        effect: u8,
    },
    Preview {
        effect: u8,
        brightness: u8,
    },
    StopPreview {},
}
impl Control {
    pub fn validate(&self) -> Result<()> {
        use Control::*;
        let valid = match self {
            Presentation { .. }
            | Reconnect {}
            | ReadRestore {}
            | ReadStandby {}
            | StopPreview {} => true,
            VerifyRestore { baseline } => {
                baseline.handled
                    && baseline.state == crate::voice::initialization::RestoreState::Complete
            }
            Restore {
                baseline,
                confirmed,
                usb_power_confirmed,
            } => {
                baseline.handled
                    && *confirmed
                    && *usb_power_confirmed
                    && baseline.attempt < u32::MAX
            }
            Standby { baseline, minutes } => {
                [0, 30, 60, 120].contains(minutes) && [0, 30, 60, 120].contains(baseline)
            }
            Mode { baseline, mode } => *baseline < 4 && *mode < 4,
            Rename { name } => {
                !name.is_empty()
                    && name.trim() == name
                    && name.len() <= 15
                    && !name.chars().any(char::is_control)
            }
            ReadLights { mode } => *mode < 4,
            Light {
                mode,
                state,
                baseline,
                effect,
            } => *mode < 4 && *state < 9 && *baseline <= 16 && *effect <= 16,
            Preview { effect, brightness } => {
                (1..=16).contains(effect) && (1..=100).contains(brightness)
            }
        };
        valid.then_some(()).ok_or(Error("INVALID_PARAMS"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_out_of_range_and_unknown_commands() {
        for json in [
            r#"{"action":"mode","baseline":1,"mode":4}"#,
            r#"{"action":"standby","baseline":60,"minutes":45}"#,
            r#"{"action":"rename","name":"六个汉字长度"}"#,
            r#"{"action":"preview","effect":0,"brightness":50}"#,
            r#"{"action":"light","mode":3,"state":9,"effect":16,"baseline":0}"#,
        ] {
            assert!(
                serde_json::from_str::<Control>(json)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
        assert!(serde_json::from_str::<Control>(r#"{"action":"stopPreview","data":[1]}"#).is_err());
        assert!(serde_json::from_str::<Control>(r#"{"action":"raw"}"#).is_err());
    }
}
