//! Read the legacy owner independently; switch it only after all four bindings verify.
use super::{commands::frame, k1, readback, transport::CommandTransport};
use crate::{
    error::{Error, Result},
    voice::handoff::{Key, Snapshot},
};

pub(super) async fn read(io: &mut impl CommandTransport) -> Result<Snapshot> {
    let voice_state = readback::legacy_voice_state(io)
        .await?
        .ok_or(Error("UNSUPPORTED_CAPABILITY"))?;
    let typed = k1::supported(io, k1::nonce()).await?;
    let mut keys = Vec::new();
    for mode in 0..4 {
        let reply = io.query(&frame(0x87, &[mode, 0])).await?;
        let mut key = readback::key(&reply, mode, 0)?;
        let route = if typed {
            let route = k1::read_mode(io, mode).await.map_err(|e| {
                if e.0 == "DEVICE_REJECTED" {
                    Error("VOICE_INITIALIZATION_REQUIRED")
                } else {
                    e
                }
            })?;
            route.apply(&mut key)?;
            Some(route.serialized().to_vec())
        } else {
            None
        };
        if key.read_status != Some(0) {
            return Err(Error("VOICE_HANDOFF_INCOMPLETE"));
        }
        keys.push(Key {
            mode,
            action: key.action.ok_or(Error("VOICE_HANDOFF_INCOMPLETE"))?,
            raw_binding: key.raw_binding,
            raw_description: key
                .raw_description
                .ok_or(Error("VOICE_HANDOFF_INCOMPLETE"))?,
            route,
        });
    }
    let snapshot = Snapshot { voice_state, keys };
    snapshot.validate()?;
    Ok(snapshot)
}
pub(super) fn commands(before: &Snapshot) -> Result<Vec<Vec<u8>>> {
    before.validate()?;
    let target = before.desktop();
    let mut commands = vec![];
    for (old, key) in before.keys.iter().zip(&target.keys) {
        if old == key {
            continue;
        }
        if let Some(route) = &key.route {
            commands.extend(k1::publication_commands(key.mode, route, k1::nonce(), 62)?);
        } else {
            // Native OrdinaryKeyConfiguration.actionRequest: changing the layer
            // selects the shortcut directly; descriptions and other keys are untouched.
            commands.push(frame(0x73, &[0x73, key.mode, 0, 109]));
        }
    }
    if !commands.is_empty() {
        commands.push(frame(0x04, &[]));
    }
    Ok(commands)
}
