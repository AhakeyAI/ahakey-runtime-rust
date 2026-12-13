//! WS2 side-switch reads, with a second independent status observation.
use super::{
    commands::{frame, valid_frame},
    state::X1State,
    transport::CommandTransport,
};
use crate::{
    ahakey::{
        information::{FirmwareIdentity, IdentityStatus},
        lever::{BindingSource, Bindings, Position},
        state::HardwareState,
    },
    error::{Error, Result},
};

fn decode(reply: &[u8]) -> Result<Bindings> {
    if !valid_frame(reply)
        || !(12..=64).contains(&reply.len())
        || reply[2..4] != [0x97, 0]
        || reply[5] != 2
    {
        return Err(Error("DEVICE_INVALID_RESPONSE"));
    }
    let mut offset = 6;
    let mut positions = Vec::new();
    for _ in 0..2 {
        if offset + 2 > reply.len() - 2 {
            return Err(Error("DEVICE_INVALID_RESPONSE"));
        }
        let bind_type = reply[offset];
        let count = usize::from(reply[offset + 1]);
        offset += 2;
        if bind_type > 3 || (bind_type != 3 && count != 0) || offset + count > reply.len() - 2 {
            return Err(Error("DEVICE_INVALID_RESPONSE"));
        }
        positions.push(Position {
            bind_type,
            action: reply[offset..offset + count].to_vec(),
        });
        offset += count;
    }
    if offset + 2 != reply.len() {
        return Err(Error("DEVICE_INVALID_RESPONSE"));
    }
    Ok(Bindings {
        source: BindingSource::Readback,
        physical_position: (reply[4] < 2).then_some(reply[4]),
        positions: positions.try_into().unwrap(),
    })
}
async fn status(io: &mut impl CommandTransport) -> Result<HardwareState> {
    X1State::from_bytes(&io.query(&frame(0, &[])).await?)
        .map(|s| s.0)
        .ok_or(Error("DEVICE_INVALID_RESPONSE"))
}
pub(super) async fn read(
    io: &mut impl CommandTransport,
) -> Result<(HardwareState, FirmwareIdentity, Option<Bindings>)> {
    // A generic catalog ACK proves the legacy path only with a valid independent
    // status on this same connection. Unknown modern identities use typed reads.
    let first = status(io).await?;
    let identity = super::catalog::observe(io).await?;
    let bindings = match identity.status {
        IdentityStatus::Legacy => Some(Bindings::legacy(first.lever_position)),
        IdentityStatus::Reported => Some(decode(&io.query(&frame(0x97, &[])).await?)?),
        _ => None,
    };
    let current = status(io).await?;
    Ok((current, identity, bindings))
}

#[cfg(test)]
mod tests;

pub(super) fn command(positions: &[Position; 2]) -> Result<Vec<u8>> {
    if !crate::ahakey::lever::valid_positions(positions) {
        return Err(Error("INVALID_PARAMS"));
    }
    let mut payload = vec![1];
    for p in positions {
        payload.push(p.bind_type);
        payload.push(p.action.len() as u8);
        payload.extend_from_slice(&p.action);
    }
    Ok(frame(0x97, &payload))
}
