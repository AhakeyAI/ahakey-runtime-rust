//! K1 has its own persistent route store; legacy 0x73 writes are overwritten on save.
use super::{
    commands::{frame, valid_frame},
    transport::CommandTransport,
};
use crate::{
    configuration::transaction::{Field, Plan},
    error::{Error, Result},
};

pub(super) mod initialization;
mod route;
pub(super) use route::{Route, read_mode};
const ROUTE_BYTES: usize = 102;
const CHUNK_BYTES: usize = 47;

pub(super) struct Pending {
    token: u32,
    mode: u8,
    crc: u32,
}

fn invalid() -> Error {
    Error("DEVICE_INVALID_RESPONSE")
}

pub(super) fn nonce() -> u32 {
    u32::from_le_bytes(uuid::Uuid::new_v4().as_bytes()[..4].try_into().unwrap()).max(1)
}

pub(super) async fn supported(io: &mut impl CommandTransport, nonce: u32) -> Result<bool> {
    let request = frame(0x9e, &[&[1, 0][..], &nonce.to_le_bytes()].concat());
    let reply = io.query(&request).await?;
    if reply == frame(0x9e, &[0]) || reply == frame(0x9e, &[1]) {
        return Ok(false);
    }
    if reply == frame(0x9e, &[&[1, 1, 0][..], &nonce.to_le_bytes()].concat()) {
        return Ok(false);
    }
    if !valid_frame(&reply)
        || reply.len() != 14
        || reply[2..6] != [0x9e, 0, 1, 0]
        || reply[6..10] != nonce.to_le_bytes()
    {
        return Err(invalid());
    }
    Ok(reply[10] == 3 && reply[11] == 4)
}

pub(super) fn route_plan(mut plan: Plan) -> Result<Plan> {
    for group in &mut plan.groups {
        if let Field::Action(mode, 0) = group.field {
            group.commands = if group.desired["type"] == "consumer" {
                let action: crate::configuration::Action =
                    serde_json::from_value(group.desired.clone())
                        .map_err(|_| Error("INVALID_PARAMS"))?;
                action.validate_key(0)?;
                let crate::configuration::Action::Consumer { usage } = action else {
                    unreachable!()
                };
                route_commands(mode, &Route::consumer(usage)?.serialized(), nonce())?
            } else {
                let binding = group.commands.last().ok_or(Error("INVALID_PARAMS"))?;
                commands(mode, binding, nonce())?
            };
        }
    }
    let touched: std::collections::BTreeSet<_> = plan
        .groups
        .iter()
        .filter_map(|group| {
            if let Field::Action(mode, 0) = group.field {
                Some(mode)
            } else {
                None
            }
        })
        .collect();
    if !touched.is_empty() {
        plan.voice_guard_modes = (0..4).filter(|mode| !touched.contains(mode)).collect();
    }
    Ok(plan)
}

pub(super) fn connection_plan(plan: Plan, supported: Option<bool>) -> Result<Plan> {
    match supported {
        Some(true) => route_plan(plan),
        Some(false) if plan.groups.iter().any(|g| g.desired["type"] == "consumer") => {
            Err(Error("UNSUPPORTED_CAPABILITY"))
        }
        Some(false) => Ok(plan),
        None if plan
            .groups
            .iter()
            .any(|group| matches!(group.field, Field::Action(_, 0))) =>
        {
            Err(Error("CAPABILITY_UNVERIFIED"))
        }
        None => Ok(plan),
    }
}

pub(super) fn consumer_commands(mode: u8, usage: u16) -> Result<Vec<Vec<u8>>> {
    route_commands(mode, &Route::consumer(usage)?.serialized(), nonce())
}

fn commands(mode: u8, binding: &[u8], token: u32) -> Result<Vec<Vec<u8>>> {
    if !valid_frame(binding)
        || binding.len() < 8
        || binding.len() > 106
        || binding[2] != 0x73
        || !matches!(binding[3], 0x73 | 0x74)
        || binding[4..6] != [mode, 0]
        || mode >= 4
        || token == 0
    {
        return Err(Error("INVALID_PARAMS"));
    }
    let payload = &binding[6..binding.len() - 2];
    let mut route = [0; ROUTE_BYTES];
    if !payload.is_empty() {
        route[1] = (payload.len() + 2) as u8;
        route[2] = binding[3];
        route[3] = payload.len() as u8;
        route[4..4 + payload.len()].copy_from_slice(payload);
    }
    route_commands(mode, &route, token)
}
fn route_commands(mode: u8, route: &[u8; ROUTE_BYTES], token: u32) -> Result<Vec<Vec<u8>>> {
    if mode >= 4 || token == 0 {
        return Err(Error("INVALID_PARAMS"));
    }
    Route::parse(route)?;
    publication_commands(mode, route, token, 62)
}

pub(super) fn publication_commands(
    selector: u8,
    bytes: &[u8],
    token: u32,
    maximum_bytes: usize,
) -> Result<Vec<Vec<u8>>> {
    if maximum_bytes < 18 {
        return Err(Error("TRANSPORT_LIMIT"));
    }
    if token == 0
        || (selector >= 4 && selector != 0xff)
        || bytes.len() != if selector == 0xff { 408 } else { ROUTE_BYTES }
    {
        return Err(Error("INVALID_PARAMS"));
    }
    for record in bytes.as_chunks::<ROUTE_BYTES>().0 {
        Route::parse(record)?;
    }
    let mode = selector;
    let crc = crate::oled::crc32(bytes);
    let mut begin = vec![1, 0x20, mode];
    begin.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
    begin.extend_from_slice(&crc.to_le_bytes());
    begin.extend_from_slice(&token.to_le_bytes());
    let mut frames = vec![frame(0x9e, &begin)];
    let chunk_size = CHUNK_BYTES.min(maximum_bytes - 15);
    for (chunk, bytes) in bytes.chunks(chunk_size).enumerate() {
        let mut payload = vec![1, 0x21];
        payload.extend_from_slice(&token.to_le_bytes());
        payload.push(mode);
        payload.extend_from_slice(&((chunk * chunk_size) as u16).to_le_bytes());
        payload.push(bytes.len() as u8);
        payload.extend_from_slice(bytes);
        frames.push(frame(0x9e, &payload));
    }
    let mut commit = vec![1, 0x22];
    commit.extend_from_slice(&token.to_le_bytes());
    commit.push(mode);
    frames.push(frame(0x9e, &commit));
    Ok(frames)
}

/// Validate typed receipts, including correlation, progress, selector and commit CRC.
pub(super) fn confirm(request: &[u8], reply: &[u8], pending: &mut Option<Pending>) -> Result<()> {
    if !valid_frame(request)
        || request.len() < 12
        || !valid_frame(reply)
        || reply.len() < 8
        || request[2..4] != [0x9e, 1]
        || reply[2..6] != [0x9e, 0, 1, request[4]]
    {
        return Err(invalid());
    }
    match request[4] {
        0x20 if request.len() == 18 && reply.len() == 18 => {
            let token = u32::from_le_bytes(request[12..16].try_into().unwrap());
            if reply[6..10] != token.to_le_bytes()
                || reply[10..14] != token.to_le_bytes()
                || reply[14..16] != [0, 0]
            {
                return Err(invalid());
            }
            *pending = Some(Pending {
                token,
                mode: request[5],
                crc: u32::from_le_bytes(request[8..12].try_into().unwrap()),
            });
        }
        0x21 | 0x22 => {
            let transfer = pending.as_ref().ok_or_else(invalid)?;
            if request[5..9] != transfer.token.to_le_bytes()
                || request[9] != transfer.mode
                || reply.len() < 11
                || reply[6..10] != transfer.token.to_le_bytes()
                || reply[10] != transfer.mode
            {
                return Err(invalid());
            }
            if request[4] == 0x21 {
                if request.len() < 16
                    || reply.len() != 16
                    || request[12] == 0
                    || request.len() != 15 + request[12] as usize
                {
                    return Err(invalid());
                }
                let next =
                    u16::from_le_bytes(request[10..12].try_into().unwrap()) + request[12] as u16;
                if reply[11..13] != next.to_le_bytes() || reply[13] != request[12] {
                    return Err(invalid());
                }
            } else {
                if request.len() != 12
                    || reply.len() != 17
                    || reply[11..15] != transfer.crc.to_le_bytes()
                {
                    return Err(invalid());
                }
                *pending = None;
            }
        }
        _ => return Err(invalid()),
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod runtime_tests;
