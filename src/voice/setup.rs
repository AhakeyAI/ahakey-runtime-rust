//! First-use host routing is derived from observed keyboard facts, not factory guesses.
use super::routes::{
    Applied, DICTATION_USAGE, FN_KEY, Policy, Preset, Settings, TRANSCRIPTION_KEY, shortcut,
};
use crate::configuration::{Action, ReadbackKey};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Mode {
    pub mode: u8,
    pub route: Option<Applied>,
    pub saved: Option<Applied>,
    pub legacy_voice_state: Option<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preview {
    pub device_id: String,
    pub connection_id: String,
    pub base_token: String,
    pub modes: Vec<Mode>,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    Prepare {
        #[serde(rename = "deviceId")]
        device_id: String,
    },
    Apply {
        baseline: Preview,
    },
    Activate {
        baseline: Preview,
        #[serde(rename = "inputDeviceId")]
        input_device_id: String,
        #[serde(rename = "autoInsert")]
        auto_insert: bool,
    },
}

pub fn effective_action(key: &ReadbackKey) -> Option<Action> {
    if key.voice_route.is_none() && key.legacy_voice_state == Some(2) {
        Some(Action::Consumer {
            usage: DICTATION_USAGE,
        })
    } else {
        key.action.clone()
    }
}

pub fn observe(mode: u8, key: Option<&ReadbackKey>, saved: Option<&Applied>) -> Mode {
    let legacy_voice_state = key.and_then(|key| key.legacy_voice_state);
    let route = key.and_then(|key| {
        // An ordinary F18 projection cannot rule out the old global Consumer owner.
        if key.role != "voice"
            || (key.voice_route.is_none() && !matches!(key.legacy_voice_state, Some(0..=4)))
        {
            return None;
        }
        let action = effective_action(key)?;
        action.validate_key(0).ok()?;
        if let Some(saved) = saved.filter(|saved| saved.action == action) {
            return Some(saved.clone());
        }
        let preset = if action
            == (Action::Consumer {
                usage: DICTATION_USAGE,
            }) {
            Preset::SystemDictation
        } else if action == shortcut(TRANSCRIPTION_KEY)
            && saved.is_none_or(|s| s.settings.preset != Preset::Custom)
        {
            Preset::AppTranscription
        } else if mode == 1 && action == shortcut(FN_KEY) {
            Preset::FnGlobe
        } else {
            Preset::Custom
        };
        Some(Applied {
            action,
            settings: Settings {
                preset,
                policy: Policy::default(),
            },
        })
    });
    Mode {
        mode,
        route,
        saved: saved.cloned(),
        legacy_voice_state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(action: Action, state: Option<u8>) -> ReadbackKey {
        ReadbackKey {
            role: "voice".into(),
            action: Some(action),
            description: Some("Voice".into()),
            raw_binding: vec![],
            voice_route: None,
            legacy_voice_state: state,
            raw_description: None,
            read_status: Some(0),
        }
    }
    #[test]
    fn setup_resolves_defaults_custom_actions_and_consumer_priority() {
        {
            let f18 = key(shortcut(109), Some(3));
            for mode in 0..4 {
                let observed = observe(mode, Some(&f18), None).route.unwrap();
                assert_eq!(observed.settings.preset, Preset::AppTranscription);
                assert!(!observed.settings.policy.short_press_aha_type);
            }
            let f19 = key(shortcut(110), Some(3));
            assert_eq!(
                observe(1, Some(&f19), None).route.unwrap().settings.preset,
                Preset::FnGlobe
            );
            assert_eq!(
                observe(0, Some(&f19), None).route.unwrap().settings.preset,
                Preset::Custom
            );
            for key in [&f18, &f19] {
                let saved = Applied {
                    action: key.action.clone().unwrap(),
                    settings: Settings {
                        preset: Preset::Custom,
                        policy: Policy::default(),
                    },
                };
                assert_eq!(observe(1, Some(key), Some(&saved)).route, Some(saved));
            }
            let saved = Applied {
                action: shortcut(109),
                settings: Settings {
                    preset: Preset::AppTranscription,
                    policy: Policy {
                        short_press_aha_type: true,
                        ..Default::default()
                    },
                },
            };
            assert_eq!(observe(0, Some(&f18), Some(&saved)).route, Some(saved));
            assert!(
                observe(0, Some(&key(shortcut(109), None)), None)
                    .route
                    .is_none()
            );
            assert!(observe(0, None, None).route.is_none());
        }

        {
            let key = key(shortcut(109), Some(2));
            for mode in 0..4 {
                let route = observe(mode, Some(&key), None).route.unwrap();
                assert_eq!(route.settings.preset, Preset::SystemDictation);
                assert_eq!(route.action, Action::Consumer { usage: 207 });
            }
        }
    }
}
