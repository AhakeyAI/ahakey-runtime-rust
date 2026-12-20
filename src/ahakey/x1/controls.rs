use super::{
    ModelX1,
    commands::{frame, valid_frame},
    transport::CommandTransport,
};
use crate::{
    ahakey::{controls::Control, hardware::Hardware},
    error::{Error, Result},
};
use serde_json::{Value, json};

fn response(data: &[u8], command: u8, len: usize) -> Result<()> {
    if !valid_frame(data) || data.len() != len || data[2..4] != [command, 0] {
        return Err(Error("UNSUPPORTED_CAPABILITY"));
    }
    Ok(())
}
pub(super) async fn standby(io: &mut impl CommandTransport) -> Result<u16> {
    let data = io.query(&frame(0x95, &[])).await?;
    response(&data, 0x95, 8)?;
    let minutes = u16::from_le_bytes([data[4], data[5]]);
    if ![0, 30, 60, 120].contains(&minutes) {
        return Err(Error("DEVICE_INVALID_RESPONSE"));
    }
    Ok(minutes)
}
async fn light(io: &mut impl CommandTransport, mode: u8, state: u8) -> Result<u8> {
    let data = io.query(&frame(0x88, &[1, mode, state])).await?;
    response(&data, 0x88, 10)?;
    if data[4..7] != [1, mode, state] || data[7] > 16 {
        return Err(Error("DEVICE_INVALID_RESPONSE"));
    }
    Ok(data[7])
}
fn expect<T: PartialEq>(observed: T, value: T, error: &'static str) -> Result<()> {
    if observed != value {
        return Err(Error(error));
    }
    Ok(())
}
// These exact three engineering profiles declare both display and presentation
// capabilities in desktop #205. An unrelated HW2 or marketing version is insufficient.
fn supports_presentation(key: Option<&str>) -> bool {
    matches!(
        key,
        Some(
            "x1-c582-hw1-p1-1.0.0-r001" | "x1-c582-hw1-p1-1.0.1-r001" | "x1-c582-hw2-p1-1.0.1-r001"
        )
    )
}
pub(super) fn multi_frame(slots: [u8; 4], focus: Option<usize>) -> Result<Vec<u8>> {
    let mut payload = vec![1];
    for (i, slot) in slots.into_iter().enumerate() {
        if slot > 3 {
            return Err(Error("INVALID_PARAMS"));
        }
        // Only foreground evidence can highlight a slot. Activity is not focus.
        payload.extend([
            u8::from(slot > 0),
            slot,
            u8::from(slot > 0 && focus == Some(i)),
        ]);
    }
    Ok(frame(0x99, &payload))
}
async fn presentation(io: &mut ModelX1, multi: bool) -> Result<Value> {
    let identity = super::catalog::observe(io).await?;
    if !supports_presentation(identity.catalog_key.as_deref())
        || super::readback::brightness(io).await? == 0
    {
        return Err(Error("UNSUPPORTED_CAPABILITY"));
    }
    let display = super::oled::state(io).await?;
    if display.entries.len() != 19 || display.entries.iter().any(|e| e.write_state == "writing") {
        return Err(Error("RESOURCE_RECOVERY_PENDING"));
    }
    io.write_confirmed(&frame(0x98, &[u8::from(multi)])).await?;
    io.multi_presentation = multi;
    if multi {
        io.write_confirmed(&multi_frame([0; 4], None)?).await?;
    }
    Ok(json!({"acknowledged":true,"multi":multi}))
}
#[test]
fn ws3_presentation_requires_known_profiles_and_four_typed_slots() {
    assert!(supports_presentation(Some("x1-c582-hw2-p1-1.0.1-r001")));
    assert!(!supports_presentation(Some("x1-c582-hw2-p1-1.0.1-r002")));
    assert!(!supports_presentation(None));
    assert_eq!(
        multi_frame([1, 2, 3, 0], None).unwrap(),
        vec![
            0xaa, 0xbb, 0x99, 1, 1, 1, 0, 1, 2, 0, 1, 3, 0, 0, 0, 0, 0xcc, 0xdd
        ]
    );
    assert!(multi_frame([0, 0, 4, 0], None).is_err());
    assert_eq!(multi_frame([1, 2, 3, 0], Some(1)).unwrap()[9], 1);
    assert_eq!(multi_frame([0; 4], Some(1)).unwrap()[9], 0);
}
pub(super) async fn run(io: &mut ModelX1, control: &Control) -> Result<Value> {
    use Control::*;
    control.validate()?;
    match *control {
        Reconnect {} => Err(Error("INVALID_PARAMS")), // worker owns the connection
        Presentation { multi } => presentation(io, multi).await,
        ReadRestore {} => super::restore::status(io).await,
        VerifyRestore { ref baseline } => super::restore::verify(io, baseline).await,
        Restore { ref baseline, .. } => super::restore::start(io, baseline).await,
        ReadStandby {} => Ok(json!({"minutes":standby(io).await?})),
        Standby { baseline, minutes } => {
            expect(standby(io).await?, baseline, "SETTING_CONFLICT")?;
            if baseline != minutes {
                io.write_confirmed(&frame(0x95, &minutes.to_le_bytes()))
                    .await?;
                expect(standby(io).await?, minutes, "SETTING_UNCONFIRMED")?;
            }
            Ok(json!({"minutes":minutes}))
        }
        Mode { baseline, mode } => {
            expect(io.refresh().await?.work_mode, baseline, "SETTING_CONFLICT")?;
            if baseline != mode {
                io.write_confirmed(&frame(0x92, &[mode])).await?;
                expect(io.refresh().await?.work_mode, mode, "SETTING_UNCONFIRMED")?;
            }
            Ok(json!({"mode":mode}))
        }
        Rename { ref name } => {
            let identity = super::catalog::observe(io).await?;
            use crate::ahakey::information::IdentityStatus;
            if !matches!(
                identity.status,
                IdentityStatus::Legacy | IdentityStatus::Reported
            ) {
                return Err(Error("UNSUPPORTED_CAPABILITY"));
            }
            io.write_confirmed(&frame(1, name.as_bytes())).await?;
            Ok(json!({"acknowledged":true}))
        }
        ReadLights { mode } => {
            let mut effects = Vec::new();
            for state in 0..9 {
                effects.push(light(io, mode, state).await?);
            }
            Ok(json!({"mode":mode,"effects":effects}))
        }
        Light {
            mode,
            state,
            baseline,
            effect,
        } => {
            expect(light(io, mode, state).await?, baseline, "SETTING_CONFLICT")?;
            if baseline != effect {
                io.write_confirmed(&frame(0x8e, &[1, mode, state, effect]))
                    .await?;
                expect(light(io, mode, state).await?, effect, "SETTING_UNCONFIRMED")?;
            }
            Ok(json!({"mode":mode,"state":state,"effect":effect}))
        }
        Preview { effect, brightness } => {
            io.write_confirmed(&frame(0x89, &[1, effect, brightness]))
                .await?;
            Ok(json!({"preview":true}))
        }
        StopPreview {} => {
            io.write_confirmed(&frame(0x89, &[2])).await?;
            Ok(json!({"preview":false}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Probe(Vec<u8>);
    #[async_trait::async_trait]
    impl CommandTransport for Probe {
        async fn query(&mut self, _: &[u8]) -> Result<Vec<u8>> {
            Ok(self.0.clone())
        }
    }
    #[tokio::test]
    async fn reject_generic_ack_and_other_mode() {
        assert!(standby(&mut Probe(frame(0x95, &[0]))).await.is_err());
        assert_eq!(
            standby(&mut Probe(frame(0x95, &[0, 120, 0])))
                .await
                .unwrap(),
            120
        );
        assert!(
            light(&mut Probe(frame(0x88, &[0, 1, 1, 8, 7])), 0, 8)
                .await
                .is_err()
        );
        assert_eq!(
            light(&mut Probe(frame(0x88, &[0, 1, 1, 8, 7])), 1, 8)
                .await
                .unwrap(),
            7
        );
    }
}
