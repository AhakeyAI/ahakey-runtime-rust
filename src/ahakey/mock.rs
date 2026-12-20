use super::{hardware::Hardware, state::HardwareState};
use crate::error::{Error, Result};
use async_trait::async_trait;

/// Explicit simulator for frontend integration; never selected by BLE discovery.
pub struct MockX1 {
    connection: Option<super::information::DeviceInformation>,
    mode: u8,
    minutes: u16,
    effects: [[u8; 9]; 4],
    connected: bool,
    brightness: u8,
    oled: std::collections::BTreeMap<u8, crate::oled::Resource>,
}
impl Default for MockX1 {
    fn default() -> Self {
        Self {
            connection: None,
            mode: 0,
            minutes: 30,
            effects: [[0; 9]; 4],
            connected: false,
            brightness: 35,
            oled: Default::default(),
        }
    }
}
#[async_trait]
impl Hardware for MockX1 {
    fn information(&self) -> Option<super::information::DeviceInformation> {
        self.connection.clone()
    }
    async fn control(&mut self, c: &super::controls::Control) -> Result<serde_json::Value> {
        use super::controls::Control::*;
        use serde_json::json;
        self.refresh().await?;
        c.validate()?;
        Ok(match *c {
            ReadStandby {} => json!({"minutes":self.minutes}),
            Standby { minutes, baseline } if self.minutes == baseline => {
                self.minutes = minutes;
                json!({"minutes":minutes})
            }
            Mode { mode, baseline } if self.mode == baseline => {
                self.mode = mode;
                json!({"mode":mode})
            }
            Presentation { multi } => json!({"acknowledged":true,"multi":multi}),
            ReadLights { mode } => json!({"mode":mode,"effects":self.effects[mode as usize]}),
            Light {
                mode,
                state,
                baseline,
                effect,
            } => {
                let current = &mut self.effects[mode as usize][state as usize];
                if *current != baseline {
                    return Err(Error("SETTING_CONFLICT"));
                }
                *current = effect;
                json!({"mode":mode,"state":state,"effect":effect})
            }
            Preview { .. } => json!({"preview":true}),
            StopPreview {} => json!({"preview":false}),
            Rename { .. } => json!({"acknowledged":true}),
            _ => return Err(Error("SETTING_CONFLICT")),
        })
    }

    async fn oled_state(&mut self) -> Result<crate::oled::State> {
        self.refresh().await?;
        use crate::oled::{ScreenState, Target};
        let mut targets = Vec::new();
        for mode in 0..4 {
            targets.push(Target::ModeDefault { mode });
            for state in [
                ScreenState::Working,
                ScreenState::Waiting,
                ScreenState::Done,
            ] {
                targets.push(Target::ModeState { mode, state });
            }
        }
        for state in [
            ScreenState::Working,
            ScreenState::Waiting,
            ScreenState::Done,
        ] {
            targets.push(Target::MultiState { state });
        }
        Ok(crate::oled::State {
            profile: super::x1::oled::PROFILE.into(),
            width: crate::oled::WIDTH,
            height: crate::oled::HEIGHT,
            interval_ms: 100,
            entries: targets
                .into_iter()
                .map(|target| {
                    let asset = self.oled.get(&target.entry().unwrap());
                    crate::oled::Entry {
                        max_frames: target.max_frames(),
                        target,
                        valid: asset.is_some(),
                        write_state: if asset.is_some() { "valid" } else { "empty" }.into(),
                        frame_count: asset.map_or(0, |a| a.frame_count),
                        byte_length: asset.map_or(0, |a| a.byte_length as u32),
                        crc32: asset.map_or(0, |a| a.crc32),
                    }
                })
                .collect(),
        })
    }
    async fn upload_oled(
        &mut self,
        target: &crate::oled::Target,
        asset: &crate::oled::Prepared,
        pause: tokio::sync::watch::Receiver<bool>,
        progress: tokio::sync::mpsc::Sender<f64>,
    ) -> Result<()> {
        self.refresh().await?;
        let entry = target.entry()?;
        if self.oled.get(&entry) == Some(&asset.info) {
            return Ok(());
        }
        self.oled.remove(&entry);
        for completed in (0..asset.bytes.len()).step_by(4096) {
            if *pause.borrow() {
                return Err(Error("UPLOAD_PAUSED"));
            }
            tokio::time::sleep(std::time::Duration::from_millis(8)).await;
            let _ = progress
                .send(
                    (completed + 4096).min(asset.bytes.len()) as f64 / asset.bytes.len() as f64
                        * 0.99,
                )
                .await;
        }
        if *pause.borrow() {
            return Err(Error("UPLOAD_PAUSED"));
        }
        self.oled.insert(entry, asset.info.clone());
        Ok(())
    }
    async fn upload_oled_checked(
        &mut self,
        baseline: &crate::oled::Baseline,
        asset: &crate::oled::Prepared,
        pause: tokio::sync::watch::Receiver<bool>,
        progress: tokio::sync::mpsc::Sender<f64>,
    ) -> Result<crate::oled::Entry> {
        let before = self.oled_state().await?;
        if before.profile != baseline.profile
            || !before.entries.iter().any(|e| e == &baseline.entry)
        {
            return Err(Error("OLED_CONFLICT"));
        }
        if baseline.entry.matches_resource(&asset.info) {
            return Ok(baseline.entry.clone());
        }
        self.upload_oled(&baseline.entry.target, asset, pause, progress)
            .await?;
        self.oled_state()
            .await?
            .entries
            .into_iter()
            .find(|e| e.target == baseline.entry.target)
            .ok_or(Error("DEVICE_INVALID_RESPONSE"))
    }
    fn configuration_commands(
        &self,
        configuration: &crate::configuration::Configuration,
    ) -> Result<Vec<Vec<u8>>> {
        crate::ahakey::x1::commands::configuration_commands(configuration)
    }
    fn patch_commands(
        &self,
        request: &crate::configuration::patch::ConfigurationPatch,
    ) -> Result<Vec<Vec<u8>>> {
        crate::ahakey::x1::commands::patch_commands(request)
    }
    fn keymap_commands(
        &self,
        request: &crate::configuration::keymap::KeymapApply,
    ) -> Result<Vec<Vec<u8>>> {
        crate::ahakey::x1::commands::keymap_commands(request)
    }
    fn configuration_plan(
        &self,
        request: &crate::operation::Mutation,
    ) -> Result<Option<crate::configuration::transaction::Plan>> {
        let plan = crate::ahakey::x1::commands::transaction_plan(request)?;
        if plan
            .groups
            .iter()
            .any(|group| group.desired["type"] == "consumer")
        {
            return Err(Error("UNSUPPORTED_CAPABILITY"));
        }
        Ok(Some(plan))
    }
    async fn connect(&mut self) -> Result<HardwareState> {
        self.connection = Some(super::information::DeviceInformation::new(
            uuid::Uuid::new_v4().to_string(),
        ));
        self.connected = true;
        self.refresh().await
    }
    async fn disconnect(&mut self) -> Result<()> {
        self.connection = None;
        self.connected = false;
        Ok(())
    }
    async fn refresh(&mut self) -> Result<HardwareState> {
        if !self.connected {
            return Err(Error("DEVICE_NOT_READY"));
        }
        Ok(HardwareState {
            battery: Some(82),
            work_mode: self.mode,
            light_mode: 0,
            lever_position: Some(1),
            brightness: Some(self.brightness),
        })
    }
    async fn write_confirmed(&mut self, command: &[u8]) -> Result<()> {
        self.refresh().await?;
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        if command[2] == 0x85 {
            self.brightness = command[3];
        }
        Ok(())
    }
}
