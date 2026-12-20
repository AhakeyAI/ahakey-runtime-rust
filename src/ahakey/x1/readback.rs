//! Typed configuration readback, verified with production captures and physical hw2.
use super::{
    commands::{frame, valid_frame},
    transport::CommandTransport,
};
use crate::{
    configuration::{
        Action, ConfigurationReadback, EFFECTS, Light, MODIFIERS, MacroStep, ROLES, ReadbackKey,
        ReadbackMode, STATES,
    },
    error::{Error, Result},
};

#[cfg(test)]
mod tests;

fn invalid() -> Error {
    Error("DEVICE_INVALID_RESPONSE")
}

fn structured(response: &[u8], opcode: u8) -> Result<()> {
    if response == frame(opcode, &[0]) {
        // The catalog is shared with earlier builds that ACK unknown commands.
        return Err(Error("UNSUPPORTED_CONFIGURATION"));
    }
    if !valid_frame(response) || response[2] != opcode || response.get(3) != Some(&0) {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn key(response: &[u8], mode: u8, index: u8) -> Result<ReadbackKey> {
    // Only locally valid addresses are queried, with one outstanding exchange.
    // Firmware status 2/3 has no address and leaves this key unknown.
    if response == frame(0x87, &[2]) || response == frame(0x87, &[3]) {
        return Ok(ReadbackKey {
            role: ROLES[index as usize].into(),
            action: None,
            description: None,
            raw_binding: vec![],
            voice_route: None,
            legacy_voice_state: None,
            raw_description: None,
            read_status: Some(response[3]),
        });
    }
    structured(response, 0x87)?;
    if !(11..=64).contains(&response.len())
        || response[4..6] != [mode, index]
        || !matches!(response[6], 0 | 0x73 | 0x74)
    {
        return Err(invalid());
    }
    let action_len = response[7] as usize;
    let desc_offset = 8 + action_len;
    if action_len > 98 || desc_offset >= response.len() - 2 {
        return Err(invalid());
    }
    let desc_len = response[desc_offset] as usize;
    if desc_len > 20
        || response.len() != 11 + action_len + desc_len
        || (response[6] == 0 && action_len != 0)
    {
        return Err(invalid());
    }
    let mut raw_binding = vec![0; 100];
    raw_binding[..2].copy_from_slice(&response[6..8]);
    raw_binding[2..2 + action_len].copy_from_slice(&response[8..desc_offset]);
    let raw_description = response[desc_offset + 1..desc_offset + 1 + desc_len].to_vec();
    let description = raw_description
        .is_ascii()
        .then(|| String::from_utf8(raw_description.clone()).unwrap());
    Ok(ReadbackKey {
        role: ROLES[index as usize].into(),
        action: action(&raw_binding).ok(),
        description,
        raw_binding,
        voice_route: None,
        legacy_voice_state: None,
        raw_description: Some(raw_description),
        read_status: Some(0),
    })
}

pub(super) async fn brightness(io: &mut impl CommandTransport) -> Result<u8> {
    let response = io.query(&frame(0x88, &[0])).await?;
    structured(&response, 0x88)?;
    if response.len() != 8 || response[4] != 0 || response[5] > 100 {
        return Err(invalid());
    }
    Ok(response[5])
}
async fn lights(io: &mut impl CommandTransport, mode: u8) -> Result<Vec<Light>> {
    let mut lights = Vec::new();
    for (state, name) in STATES.iter().enumerate() {
        let response = io.query(&frame(0x88, &[1, mode, state as u8])).await?;
        structured(&response, 0x88)?;
        if response.len() != 10 || response[4..7] != [1, mode, state as u8] {
            return Err(invalid());
        }
        lights.push(Light {
            state: (*name).into(),
            effect: EFFECTS
                .get(response[7] as usize)
                .ok_or_else(invalid)?
                .to_string(),
        });
    }
    Ok(lights)
}

pub(super) async fn read_selected(
    io: &mut impl CommandTransport,
    selection: &crate::configuration::ReadSelection,
) -> Result<Option<ConfigurationReadback>> {
    use crate::{ahakey::information::Observation, configuration::ReadTarget};
    if selection.0.is_empty() {
        return Err(Error("INVALID_PARAMS"));
    }
    for target in &selection.0 {
        target.validate()?;
    }
    super::catalog::observe(io).await?;
    let mut read = ConfigurationReadback::default();
    for target in &selection.0 {
        // Invalidate only this component's prior query evidence before attempting it.
        io.observe_readback(target, Observation::Unknown);
        let result: Result<ConfigurationReadback> = async {
            let mut observed = ConfigurationReadback::default();
            match *target {
                ReadTarget::Brightness {} => {
                    observed.device.brightness_percent = Some(brightness(io).await?)
                }
                ReadTarget::Key { mode, index } => {
                    let response = io.query(&frame(0x87, &[mode, index])).await?;
                    let mut actual = key(&response, mode, index)?;
                    if index == 0 {
                        match io.read_voice_route(mode).await {
                            Ok(Some(route)) => {
                                actual.voice_route = Some(route.serialized().to_vec());
                                if actual.read_status == Some(0) {
                                    route.apply(&mut actual)?;
                                }
                            }
                            Ok(None) => {
                                actual.legacy_voice_state = io.read_legacy_voice_state().await?;
                            }
                            Err(Error("CAPABILITY_UNVERIFIED")) => actual.action = None,
                            Err(error) => return Err(error),
                        }
                    }
                    observed.modes.push(ReadbackMode {
                        mode,
                        keys: vec![actual],
                        lights: vec![],
                    });
                }
                ReadTarget::Lights { mode } => observed.modes.push(ReadbackMode {
                    mode,
                    keys: vec![],
                    lights: lights(io, mode).await?,
                }),
            }
            Ok(observed)
        }
        .await;
        match result {
            Ok(observed) => {
                io.observe_readback(target, Observation::Supported);
                crate::configuration::ReadSelection(vec![target.clone()])
                    .merge(&mut read, observed);
            }
            Err(Error("UNSUPPORTED_CONFIGURATION")) => {
                // A valid legacy ACK proves no readback for this target. Other
                // components can still be read; timeout/malformed frames cannot.
                io.observe_readback(target, Observation::Unsupported);
            }
            Err(error) => return Err(error),
        }
    }
    if read.device.brightness_percent.is_none() && read.modes.is_empty() {
        Ok(None)
    } else {
        Ok(Some(read))
    }
}
pub(super) async fn read_selected_bounded(
    io: &mut impl CommandTransport,
    selection: &crate::configuration::ReadSelection,
    deadline: std::time::Duration,
) -> Result<Option<ConfigurationReadback>> {
    tokio::time::timeout(deadline, read_selected(io, selection))
        .await
        .unwrap_or(Err(Error("DEVICE_TIMEOUT")))
}
pub(super) async fn read_bounded(
    io: &mut impl CommandTransport,
    deadline: std::time::Duration,
) -> Result<Option<ConfigurationReadback>> {
    read_selected_bounded(io, &crate::configuration::ReadSelection::all(), deadline).await
}
#[cfg(test)]
pub(super) async fn read(io: &mut impl CommandTransport) -> Result<Option<ConfigurationReadback>> {
    read_selected(io, &crate::configuration::ReadSelection::all()).await
}

fn action(bytes: &[u8]) -> Result<Action> {
    let unsupported = || Error("UNSUPPORTED_CONFIGURATION");
    if bytes.len() != 100 || bytes[1] > 98 {
        return Err(invalid());
    }
    let payload = &bytes[2..2 + bytes[1] as usize];
    match bytes[0] {
        // Factory defaults can contain an all-zero, unassigned binding.
        0 if bytes.iter().all(|byte| *byte == 0) => Ok(Action::Disabled {}),
        0x73 | 0x74 if payload.is_empty() => Ok(Action::Disabled {}),
        0x73 => {
            let mut modifiers = Vec::new();
            let mut key_code = 0;
            for code in payload {
                if (0xe0..=0xe3).contains(code) {
                    let modifier = MODIFIERS[(code - 0xe0) as usize].to_string();
                    if modifiers.contains(&modifier) {
                        return Err(unsupported());
                    }
                    modifiers.push(modifier);
                } else if *code != 0 && !(0xe4..=0xe7).contains(code) && key_code == 0 {
                    key_code = *code;
                } else {
                    // Right modifiers and multiple ordinary keys cannot be
                    // represented by the current Studio Action contract.
                    return Err(unsupported());
                }
            }
            modifiers.sort();
            Ok(Action::Shortcut {
                modifiers,
                key_code,
            })
        }
        0x74 => {
            if !payload.len().is_multiple_of(2) {
                return Err(invalid());
            }
            let steps = payload
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| match pair {
                    [0, 0] => Ok(MacroStep::NoOp {}),
                    [1, code] => Ok(MacroStep::KeyDown { key_code: *code }),
                    [2, code] => Ok(MacroStep::KeyUp { key_code: *code }),
                    [3, delay] => Ok(MacroStep::Delay {
                        delay_ms: *delay as u16 * 3,
                    }),
                    [4, 0] => Ok(MacroStep::ReleaseAll {}),
                    _ => Err(unsupported()),
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(Action::Macro { steps })
        }
        _ => Err(unsupported()),
    }
}

/// Legacy global Voice ownership is separate from all four ordinary bindings.
pub(super) async fn legacy_voice_state(io: &mut impl CommandTransport) -> Result<Option<u8>> {
    let response = io.query(&frame(0x96, &[])).await?;
    if response == frame(0x96, &[0]) || response == frame(0x96, &[1]) {
        return Ok(None);
    }
    if !valid_frame(&response)
        || response.len() != 7
        || response[2..4] != [0x96, 0]
        || response[4] > 4
    {
        return Err(invalid());
    }
    Ok(Some(response[4]))
}
