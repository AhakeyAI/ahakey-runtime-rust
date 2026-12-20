//! Port of native K1RouteInitialization (e25e23f), including the pre-COMMIT guard.
use super::{Route, frame, invalid, nonce, valid_frame};
use crate::{
    ahakey::x1::{readback, transport::CommandTransport},
    configuration::Action,
    error::{Error, Result},
    voice::initialization::{Mode, Preparation, RestoreState, RestoreStatus},
};

pub(in crate::ahakey::x1) async fn restore_status(
    io: &mut impl CommandTransport,
) -> Result<RestoreStatus> {
    let correlation = nonce();
    let mut payload = vec![1, 0x30];
    payload.extend(correlation.to_le_bytes());
    let reply = io.query(&frame(0x9e, &payload)).await?;
    if reply == frame(0x9e, &[0]) || reply == frame(0x9e, &[1]) {
        return Err(Error("UNSUPPORTED_CAPABILITY"));
    }
    decode_restore(&reply, 1, 0x30, correlation)
}

pub(in crate::ahakey::x1) fn decode_restore(
    reply: &[u8],
    version: u8,
    action: u8,
    correlation: u32,
) -> Result<RestoreStatus> {
    if !valid_frame(reply)
        || reply.len() != 17
        || reply[2] != 0x9e
        || reply[3] > 1
        || reply[4..6] != [version, action]
        || reply[6..10] != correlation.to_le_bytes()
    {
        return Err(invalid());
    }
    let state = match reply[10] {
        0 => RestoreState::Never,
        1 => RestoreState::InProgress,
        2 => RestoreState::Incomplete,
        3 => RestoreState::Complete,
        4 => RestoreState::StorageUnavailable,
        5 => RestoreState::Unsupported,
        _ => return Err(invalid()),
    };
    let attempt = u32::from_le_bytes(reply[11..15].try_into().unwrap());
    if matches!(state, RestoreState::Never) && attempt != 0
        || matches!(
            state,
            RestoreState::InProgress | RestoreState::Incomplete | RestoreState::Complete
        ) && attempt == 0
    {
        return Err(invalid());
    }
    Ok(RestoreStatus {
        handled: reply[3] == 0,
        state,
        attempt,
    })
}

pub(in crate::ahakey::x1) async fn prepare(io: &mut impl CommandTransport) -> Result<Preparation> {
    let restore = restore_status(io).await?;
    restore.require_initialization()?;
    if !super::supported(io, nonce()).await? {
        return Err(Error("UNSUPPORTED_CAPABILITY"));
    }
    let voice_state = readback::legacy_voice_state(io)
        .await?
        .ok_or(Error("VOICE_SOURCE_UNAVAILABLE"))?;
    let mut modes = vec![];
    for mode in 0..4 {
        let (route, action) = if voice_state == 2 {
            (Route::consumer(207)?, Action::Consumer { usage: 207 })
        } else {
            let response = io.query(&frame(0x87, &[mode, 0])).await?;
            let key = readback::key(&response, mode, 0)?;
            let action = key.action.ok_or(Error("VOICE_SOURCE_UNAVAILABLE"))?;
            action.validate_key(0)?;
            if key.read_status != Some(0) || key.raw_binding.len() != 100 {
                return Err(Error("VOICE_SOURCE_UNAVAILABLE"));
            }
            let mut bytes = [0; 102];
            if key.raw_binding[0] != 0 {
                let length = 2 + key.raw_binding[1] as usize;
                if length > 100 {
                    return Err(Error("VOICE_SOURCE_UNAVAILABLE"));
                }
                bytes[1] = length as u8;
                bytes[2..2 + length].copy_from_slice(&key.raw_binding[..length]);
            }
            (Route::parse(&bytes)?, action)
        };
        modes.push(Mode {
            mode,
            action,
            record: route.serialized().to_vec(),
        });
    }
    Ok(Preparation {
        restore,
        voice_state,
        modes,
    })
}

pub(in crate::ahakey::x1) fn commands(
    baseline: &Preparation,
    maximum_bytes: usize,
) -> Result<Vec<Vec<u8>>> {
    baseline.validate()?;
    let bytes = baseline
        .modes
        .iter()
        .flat_map(|m| m.record.iter().copied())
        .collect::<Vec<_>>();
    super::publication_commands(0xff, &bytes, nonce(), maximum_bytes)
}

/// Read-only confirmation, also used after an uncertain commit or reconnect.
pub(in crate::ahakey::x1) async fn verify(
    io: &mut impl CommandTransport,
    baseline: &Preparation,
) -> Result<()> {
    baseline.validate()?;
    if !super::supported(io, nonce()).await? {
        return Err(Error("UNSUPPORTED_CAPABILITY"));
    }
    for expected in &baseline.modes {
        let actual = super::read_mode(io, expected.mode).await?;
        if actual.serialized().as_slice() != expected.record {
            return Err(Error("VOICE_INITIALIZATION_MISMATCH"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
