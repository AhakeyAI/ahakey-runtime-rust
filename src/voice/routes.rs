//! Applied host choices belong to a device and mode. A keyboard byte is not
//! permission to turn a custom F18/F19 shortcut into recording or Fn.
use super::Gesture;
use crate::{
    configuration::Action,
    error::{Error, Result},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(super) const TRANSCRIPTION_KEY: u8 = 109; // F18
pub(super) const FN_KEY: u8 = 110; // F19
pub(super) const DICTATION_USAGE: u16 = 207;
pub(super) const THRESHOLD_MS: std::ops::RangeInclusive<u16> = 200..=2_000;
pub(super) fn default_threshold() -> u16 {
    500
}

pub type Store = BTreeMap<String, BTreeMap<u8, Applied>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Preset {
    SystemDictation,
    AppTranscription,
    FnGlobe,
    Custom,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    pub short_press_aha_type: bool,
    pub long_press_aha_type: bool,
    pub long_press_threshold_ms: u16,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            short_press_aha_type: false,
            long_press_aha_type: false,
            long_press_threshold_ms: default_threshold(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub preset: Preset,
    pub policy: Policy,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Applied {
    pub settings: Settings,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Edit {
    pub baseline: Option<Applied>,
    pub settings: Settings,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    pub mode: u8,
    pub current: Option<Applied>,
}

impl Settings {
    pub(super) fn uses_aha_type(&self, gesture: Gesture) -> bool {
        self.preset == Preset::AppTranscription
            && match gesture {
                Gesture::ShortPress => self.policy.short_press_aha_type,
                Gesture::LongPress => self.policy.long_press_aha_type,
            }
    }

    pub fn validate(&self, action: &Action) -> Result<()> {
        action.validate_key(0)?;
        if !THRESHOLD_MS.contains(&self.policy.long_press_threshold_ms) {
            return Err(Error("INVALID_PARAMS"));
        }
        let matches = match self.preset {
            Preset::SystemDictation => {
                *action
                    == Action::Consumer {
                        usage: DICTATION_USAGE,
                    }
            }
            Preset::AppTranscription => *action == shortcut(TRANSCRIPTION_KEY),
            Preset::FnGlobe => *action == shortcut(FN_KEY),
            Preset::Custom => true,
        };
        if !matches {
            return Err(Error("INVALID_PARAMS"));
        }
        Ok(())
    }
}

pub fn shortcut(key_code: u8) -> Action {
    Action::Shortcut {
        modifiers: vec![],
        key_code,
    }
}

impl Applied {
    pub fn validate(&self) -> Result<()> {
        self.settings.validate(&self.action)
    }
}

impl Edit {
    pub fn validate(&self, action: &Action) -> Result<()> {
        self.settings.validate(action)?;
        if let Some(baseline) = &self.baseline {
            baseline.validate()?;
        }
        Ok(())
    }
}

pub fn validate_store(store: &Store) -> Result<()> {
    for (device, modes) in store {
        if device.is_empty() || device.len() > 256 || modes.keys().any(|m| *m > 3) {
            return Err(Error("INVALID_VOICE_ROUTES"));
        }
        for route in modes.values() {
            route
                .validate()
                .map_err(|_| Error("INVALID_VOICE_ROUTES"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transport_and_persisted_policies_require_valid_routes() {
        for (preset, action) in [
            (Preset::SystemDictation, Action::Consumer { usage: 207 }),
            (Preset::AppTranscription, shortcut(109)),
            (Preset::FnGlobe, shortcut(110)),
            (Preset::Custom, shortcut(109)),
            (Preset::Custom, shortcut(110)),
        ] {
            let settings = Settings {
                preset,
                policy: Default::default(),
            };
            assert!(settings.validate(&action).is_ok());
            if preset != Preset::Custom {
                assert!(settings.validate(&shortcut(4)).is_err());
            }
        }
        for threshold in [0, 199, 2001] {
            let settings = Settings {
                preset: Preset::AppTranscription,
                policy: Policy {
                    long_press_threshold_ms: threshold,
                    ..Default::default()
                },
            };
            assert!(settings.validate(&shortcut(109)).is_err());
        }

        let mut edit = Edit {
            baseline: None,
            settings: Settings {
                preset: Preset::AppTranscription,
                policy: Default::default(),
            },
        };
        edit.settings.policy.short_press_aha_type = true;
        edit.validate(&shortcut(109)).unwrap();
        let mut store = Store::new();
        store.entry("x1".into()).or_default().insert(
            4,
            Applied {
                settings: edit.settings,
                action: shortcut(109),
            },
        );
        assert_eq!(
            validate_store(&store).unwrap_err().0,
            "INVALID_VOICE_ROUTES"
        );
        assert!(
            serde_json::from_value::<Settings>(
                serde_json::json!({"preset":"guessF19","policy":Policy::default()})
            )
            .is_err()
        );
    }
}
