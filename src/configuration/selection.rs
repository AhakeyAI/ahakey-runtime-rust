//! The exact observable components needed by a reader or write transaction.
use super::{
    ConfigurationReadback, ROLES, ReadbackDevice, ReadbackMode,
    transaction::{Field, Group},
};
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum ReadTarget {
    Brightness {},
    Key { mode: u8, index: u8 },
    Lights { mode: u8 },
}
impl ReadTarget {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Brightness {} => Ok(()),
            Self::Key { mode, index } if *mode < 4 && *index < 4 => Ok(()),
            Self::Lights { mode } if *mode < 4 => Ok(()),
            _ => Err(Error("INVALID_PARAMS")),
        }
    }
    pub fn capability_key(&self) -> String {
        match self {
            Self::Brightness {} => "brightness".into(),
            Self::Key { mode, index } => format!("key:{mode}:{index}"),
            Self::Lights { mode } => format!("lights:{mode}"),
        }
    }
}
#[derive(Clone, Debug)]
pub struct ReadSelection(pub Vec<ReadTarget>);
impl ReadSelection {
    pub fn all() -> Self {
        let mut targets = vec![ReadTarget::Brightness {}];
        for mode in 0..4 {
            targets.extend((0..4).map(|index| ReadTarget::Key { mode, index }));
            targets.push(ReadTarget::Lights { mode });
        }
        Self(targets)
    }
    pub fn for_groups(groups: &[Group]) -> Self {
        let mut targets = Vec::new();
        for group in groups {
            let target = match group.field {
                Field::Brightness => ReadTarget::Brightness {},
                Field::Action(mode, index) | Field::Description(mode, index) => {
                    ReadTarget::Key { mode, index }
                }
                Field::Lights(mode) => ReadTarget::Lights { mode },
            };
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
        Self(targets)
    }
    pub fn includes(&self, target: &ReadTarget) -> bool {
        self.0.contains(target)
    }
    pub fn project(&self, mut read: ConfigurationReadback) -> ConfigurationReadback {
        if !self.includes(&ReadTarget::Brightness {}) {
            read.device = ReadbackDevice::default();
        }
        for mode in &mut read.modes {
            mode.keys.retain(|key| {
                ROLES
                    .iter()
                    .position(|role| *role == key.role)
                    .is_some_and(|index| {
                        self.includes(&ReadTarget::Key {
                            mode: mode.mode,
                            index: index as u8,
                        })
                    })
            });
            if !self.includes(&ReadTarget::Lights { mode: mode.mode }) {
                mode.lights.clear();
            }
        }
        read.modes
            .retain(|mode| !mode.keys.is_empty() || !mode.lights.is_empty());
        read
    }
    /// A failed/unsupported refresh clears just its targets, never other components.
    pub fn clear(&self, read: &mut ConfigurationReadback) {
        if self.includes(&ReadTarget::Brightness {}) {
            read.device.brightness_percent = None;
        }
        for mode in &mut read.modes {
            mode.keys.retain(|key| {
                !ROLES
                    .iter()
                    .position(|role| *role == key.role)
                    .is_some_and(|index| {
                        self.includes(&ReadTarget::Key {
                            mode: mode.mode,
                            index: index as u8,
                        })
                    })
            });
            if self.includes(&ReadTarget::Lights { mode: mode.mode }) {
                mode.lights.clear();
            }
        }
        read.modes
            .retain(|mode| !mode.keys.is_empty() || !mode.lights.is_empty());
    }
    pub fn merge(&self, previous: &mut ConfigurationReadback, observed: ConfigurationReadback) {
        self.clear(previous);
        let observed = self.project(observed);
        if self.includes(&ReadTarget::Brightness {}) {
            previous.device.brightness_percent = observed.device.brightness_percent;
        }
        for fresh in observed.modes {
            if let Some(mode) = previous
                .modes
                .iter_mut()
                .find(|mode| mode.mode == fresh.mode)
            {
                mode.keys.extend(fresh.keys);
                if self.includes(&ReadTarget::Lights { mode: fresh.mode }) {
                    mode.lights = fresh.lights;
                }
                mode.keys
                    .sort_by_key(|key| ROLES.iter().position(|role| *role == key.role));
            } else {
                previous.modes.push(ReadbackMode {
                    mode: fresh.mode,
                    keys: fresh.keys,
                    lights: fresh.lights,
                });
            }
        }
        previous.modes.sort_by_key(|mode| mode.mode);
    }
}
