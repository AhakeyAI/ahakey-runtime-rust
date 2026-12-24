//! One physical owner per gesture. A release and a delayed threshold belong
//! to the press that selected them, never to a later press or route.
use super::{Gesture, Trigger};
use crate::input::KeyEvent;
use tokio::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Deadline {
    id: Uuid,
    pub at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    None,
    Start(Gesture),
    Stop,
}

enum Phase {
    Waiting(Deadline),
    StopOnRelease,
    Consumed,
}
struct Press {
    device: String,
    usage: u32,
    phase: Phase,
}
#[derive(Default)]
pub(super) struct PressGate {
    owner: Option<Press>,
}
impl PressGate {
    pub fn down(
        &mut self,
        event: &KeyEvent,
        trigger: Trigger,
        threshold: u16,
        recording: bool,
    ) -> Action {
        if self.owner.is_some() {
            return Action::None;
        }
        let (phase, action) = match trigger {
            Trigger::Combined if recording => (Phase::StopOnRelease, Action::None),
            Trigger::Combined => (
                Phase::Waiting(Deadline {
                    id: Uuid::new_v4(),
                    at: Instant::now() + Duration::from_millis(threshold.into()),
                }),
                Action::None,
            ),
            Trigger::Hold if recording => (Phase::Consumed, Action::None),
            Trigger::Hold => (Phase::StopOnRelease, Action::Start(Gesture::LongPress)),
            Trigger::Toggle => (
                Phase::Consumed,
                if recording {
                    Action::Stop
                } else {
                    Action::Start(Gesture::ShortPress)
                },
            ),
        };
        self.owner = Some(Press {
            device: event.input_device_id.clone(),
            usage: event.usage,
            phase,
        });
        action
    }
    pub fn up(&mut self, event: &KeyEvent) -> Action {
        if !self
            .owner
            .as_ref()
            .is_some_and(|p| p.device == event.input_device_id && p.usage == event.usage)
        {
            return Action::None;
        }
        match self.owner.take().unwrap().phase {
            Phase::Waiting(_) => Action::Start(Gesture::ShortPress),
            Phase::StopOnRelease => Action::Stop,
            Phase::Consumed => Action::None,
        }
    }
    pub fn deadline(&self) -> Option<Deadline> {
        match self.owner.as_ref()?.phase {
            Phase::Waiting(deadline) => Some(deadline),
            _ => None,
        }
    }
    pub fn threshold(&mut self, deadline: Deadline) -> Action {
        if self.deadline() != Some(deadline) || Instant::now() < deadline.at {
            return Action::None;
        }
        self.owner.as_mut().unwrap().phase = Phase::StopOnRelease;
        Action::Start(Gesture::LongPress)
    }
    pub fn retained_by(&self, input: &crate::input::InputState) -> bool {
        self.owner.as_ref().is_none_or(|owner| {
            input.devices.iter().any(|device| {
                device.input_device_id == owner.device
                    && device.pressed_usages.contains(&owner.usage)
            })
        })
    }
    pub fn reset(&mut self) {
        self.owner = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(device: &str, usage: u32) -> KeyEvent {
        KeyEvent {
            input_device_id: device.into(),
            name: "AhaKey".into(),
            usage,
            pressed: true,
            timestamp_ms: "0".into(),
            held_ms: None,
        }
    }
    #[tokio::test(start_paused = true)]
    async fn gesture_threshold_ownership_cancellation_and_taps() {
        {
            let mut gate = PressGate::default();
            let owner = key("hid-a", 109);
            assert_eq!(
                gate.down(&owner, Trigger::Combined, 500, false),
                Action::None
            );
            let ticket = gate.deadline().unwrap();
            assert_eq!(
                gate.down(&key("hid-a", 110), Trigger::Combined, 500, false),
                Action::None
            );
            assert_eq!(
                gate.down(&owner, Trigger::Combined, 500, false),
                Action::None
            );
            assert_eq!(gate.up(&key("hid-b", 109)), Action::None);
            assert_eq!(gate.up(&key("hid-a", 110)), Action::None);
            assert_eq!(gate.deadline(), Some(ticket));
            assert_eq!(gate.threshold(ticket), Action::None);
            tokio::time::advance(Duration::from_millis(500)).await;
            assert_eq!(gate.threshold(ticket), Action::Start(Gesture::LongPress));
            assert_eq!(gate.threshold(ticket), Action::None);
            assert_eq!(gate.up(&owner), Action::Stop);
            assert_eq!(gate.up(&owner), Action::None);
        }

        {
            let mut gate = PressGate::default();
            let key = key("hid-a", 109);
            gate.down(&key, Trigger::Combined, 500, false);
            let old = gate.deadline().unwrap();
            tokio::time::advance(Duration::from_millis(250)).await;
            gate.reset();
            assert_eq!(gate.up(&key), Action::None);
            gate.down(&key, Trigger::Combined, 500, false);
            let current = gate.deadline().unwrap();
            tokio::time::advance(Duration::from_millis(250)).await;
            assert_eq!(gate.threshold(old), Action::None);
            assert_eq!(gate.threshold(current), Action::None);
            tokio::time::advance(Duration::from_millis(250)).await;
            assert_eq!(gate.threshold(current), Action::Start(Gesture::LongPress));
        }

        {
            let mut gate = PressGate::default();
            let key = key("hid-a", 109);
            gate.down(&key, Trigger::Combined, 500, false);
            let ticket = gate.deadline().unwrap();
            assert_eq!(gate.up(&key), Action::Start(Gesture::ShortPress));
            assert_eq!(gate.down(&key, Trigger::Combined, 500, true), Action::None);
            assert!(gate.deadline().is_none());
            assert_eq!(gate.up(&key), Action::Stop);
            tokio::time::advance(Duration::from_secs(1)).await;
            assert_eq!(gate.threshold(ticket), Action::None);
        }
    }
}
