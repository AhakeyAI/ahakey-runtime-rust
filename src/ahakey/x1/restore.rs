//! X1 restore initialization from desktop #205. No replay after a lost reply.
//! Verification is a separate read-only operation, also available after reconnect.
use super::{
    commands::frame,
    controls::standby,
    k1::{
        initialization::{decode_restore, restore_status},
        nonce,
    },
    lever, oled, readback,
    transport::CommandTransport,
};
use crate::{
    ahakey::lever::{BindingSource, Bindings},
    configuration::{ConfigurationReadback, EFFECTS, ROLES, STATES},
    error::{Error, Result},
    voice::initialization::{RestoreState, RestoreStatus},
};
use serde_json::{Value, json};

pub(super) async fn status(io: &mut impl CommandTransport) -> Result<Value> {
    let snapshot = restore_status(io).await?;
    Ok(json!({"restore":snapshot}))
}

async fn unchanged(io: &mut impl CommandTransport, baseline: &RestoreStatus) -> Result<()> {
    if &restore_status(io).await? != baseline {
        return Err(Error("SETTING_CONFLICT"));
    }
    Ok(())
}

pub(super) async fn start(
    io: &mut impl CommandTransport,
    baseline: &RestoreStatus,
) -> Result<Value> {
    let next = baseline
        .attempt
        .checked_add(1)
        .ok_or(Error("INVALID_PARAMS"))?;
    if !baseline.handled
        || !matches!(
            baseline.state,
            RestoreState::Never | RestoreState::Incomplete | RestoreState::Complete
        )
    {
        return Err(Error("INVALID_PARAMS"));
    }
    unchanged(io, baseline).await?;
    let id = nonce();
    let version = if baseline.state == RestoreState::Complete {
        2
    } else {
        1
    };
    let mut fields = vec![version, 0x31];
    fields.extend(id.to_le_bytes());
    if version == 2 {
        fields.extend(next.to_le_bytes());
    }
    // Exactly one write. Never retry a v2 command as v1.
    let response = io
        .query(&frame(0x9e, &fields))
        .await
        .map_err(|_| Error("RESTORE_UNCONFIRMED"))?;
    let started =
        decode_restore(&response, version, 0x31, id).map_err(|_| Error("RESTORE_UNCONFIRMED"))?;
    if !started.handled && started.attempt == baseline.attempt {
        return Err(Error("RESTORE_REFUSED"));
    }
    if started.attempt != next {
        return Err(Error("RESTORE_UNCONFIRMED"));
    }
    Ok(json!({"restore":started}))
}
fn default_key(mode: u8, index: u8) -> (Vec<u8>, &'static str) {
    if mode == 3 {
        return (vec![], "");
    }
    let binding = match (mode, index) {
        (_, 0) => vec![0x73, 1, 109],
        (_, 1) => vec![0x73, 1, 40],
        (0, 2) => vec![0x74, 12, 1, 81, 2, 81, 1, 81, 2, 81, 1, 40, 2, 40],
        (2, 2) => vec![0x73, 1, 41],
        _ => vec![0x73, 1, 42],
    };
    let label = if mode == 0 {
        ["Record", "Yes", "No", "Backspace"]
    } else {
        ["Record", "Accept", "Reject", "Backspace"]
    };
    (binding, label[index as usize])
}
fn defaults(read: &ConfigurationReadback) -> bool {
    if read.device.brightness_percent != Some(35) || read.modes.len() != 4 {
        return false;
    }
    for mode in 0..4 {
        let Some(data) = read.modes.iter().find(|m| m.mode == mode) else {
            return false;
        };
        if data.lights.len() != 9 || data.keys.len() != 4 {
            return false;
        }
        for (state, effect) in STATES.iter().zip([11, 5, 1, 1, 1, 6, 6, 7, 0]) {
            if !data
                .lights
                .iter()
                .any(|l| l.state == *state && l.effect == EFFECTS[effect])
            {
                return false;
            }
        }
        for (index, role) in ROLES.iter().enumerate() {
            let Some(key) = data.keys.iter().find(|k| k.role == *role) else {
                return false;
            };
            let (mut bytes, label) = default_key(mode, index as u8);
            if index == 0 {
                let mut route = vec![0, bytes.len() as u8];
                route.extend_from_slice(&bytes);
                route.resize(102, 0);
                if key.voice_route.as_ref() != Some(&route) {
                    return false;
                }
            }
            bytes.resize(100, 0);
            if key.read_status != Some(0)
                || key.raw_binding != bytes
                || key.raw_description.as_deref() != Some(label.as_bytes())
            {
                return false;
            }
        }
    }
    true
}
pub(super) async fn verify(
    io: &mut impl CommandTransport,
    baseline: &RestoreStatus,
) -> Result<Value> {
    if !baseline.handled || baseline.state != RestoreState::Complete {
        return Err(Error("INVALID_PARAMS"));
    }
    unchanged(io, baseline).await?;
    let read = readback::read_selected(io, &crate::configuration::ReadSelection::all())
        .await?
        .ok_or(Error("UNSUPPORTED_CAPABILITY"))?;
    let (status, _, bindings) = lever::read(io).await?;
    let standby_minutes = standby(io).await?;
    let voice = readback::legacy_voice_state(io).await?;
    let display = oled::state(io).await?;
    let switches = bindings.is_some_and(|b| {
        b.source == BindingSource::Readback && b.positions == Bindings::legacy(None).positions
    });
    let empty = display.entries.len() == 19
        && display.entries.iter().all(|e| {
            !e.valid
                && e.write_state == "empty"
                && e.frame_count == 0
                && e.byte_length == 0
                && e.crc32 == 0
        });
    let verified = defaults(&read)
        && switches
        && empty
        && standby_minutes == 60
        && voice == Some(0)
        && status.work_mode == 0;
    unchanged(io, baseline).await?;
    Ok(json!({"restore":baseline,"defaultsMatch":verified}))
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Probe {
        attempt: u32,
        written: usize,
        lost: bool,
    }
    #[async_trait::async_trait]
    impl CommandTransport for Probe {
        async fn query(&mut self, cmd: &[u8]) -> Result<Vec<u8>> {
            if cmd[4] == 0x31 {
                self.written += 1;
                assert_eq!(cmd[3], 2);
                assert_eq!(&cmd[9..13], &(self.attempt + 1).to_le_bytes());
                self.attempt += 1;
                if self.lost {
                    return Err(Error("DEVICE_TIMEOUT"));
                }
            }
            let mut data = vec![0];
            data.extend_from_slice(&cmd[3..9]);
            data.push(3);
            data.extend(self.attempt.to_le_bytes());
            Ok(frame(0x9e, &data))
        }
    }
    #[tokio::test]
    async fn repeat_requires_exact_attempt_and_never_downgrades() {
        let baseline = RestoreStatus {
            handled: true,
            state: RestoreState::Complete,
            attempt: 4,
        };
        let mut io = Probe {
            attempt: 3,
            written: 0,
            lost: false,
        };
        assert_eq!(
            start(&mut io, &baseline).await.unwrap_err().0,
            "SETTING_CONFLICT"
        );
        assert_eq!(io.written, 0);
        io.attempt = 4;
        io.lost = true;
        assert_eq!(
            start(&mut io, &baseline).await.unwrap_err().0,
            "RESTORE_UNCONFIRMED"
        );
        assert_eq!(io.written, 1);
        assert_eq!(status(&mut io).await.unwrap()["restore"]["attempt"], 5);
        assert!(start(&mut io, &baseline).await.is_err());
        assert_eq!(io.written, 1);
        io.lost = false;
        let next = RestoreStatus {
            attempt: 5,
            ..baseline
        };
        assert_eq!(
            start(&mut io, &next).await.unwrap()["restore"]["attempt"],
            6
        );
    }
}
