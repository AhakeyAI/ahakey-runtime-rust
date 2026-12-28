//! Reconcile physical ownership before translating press actions into recording commands.
use super::Controller;
use crate::voice::{Deadline, Gesture, RouteContext, Trigger, press, routes};

impl Controller {
    pub fn reset_press(&mut self) {
        self.press.reset();
        self.view.press_pending = false;
    }

    pub fn reconcile_applied_route(&mut self, route: Option<routes::Applied>, matches: bool) {
        if self.view.applied_route != route || !matches {
            self.invalidate_press();
        }
        self.view.applied_route = route;
        if !matches {
            self.view.route_ready = false;
        }
    }

    pub fn reconcile_route(&mut self, context: Option<RouteContext>) {
        let ready = self.view.preferences.device_id.is_none() || context.is_some();
        if self.view.route_context != context || self.view.route_ready != ready {
            self.invalidate_press();
        }
        self.view.route_context = context;
        self.view.route_ready = ready;
    }

    fn invalidate_press(&mut self) {
        self.reset_press();
        // Native route changes finish held audio but preserve a tap-started
        // session and its captured output policy.
        if self.view.gesture == Some(Gesture::LongPress)
            && self.view.status == "recording"
            && let Err(error) = self.stop()
        {
            self.view.error = Some(error.0.into());
        }
    }

    pub fn reconcile_input(&mut self, input: &crate::input::InputState) -> bool {
        if self.press.retained_by(input) {
            return false;
        }
        self.invalidate_press();
        true
    }

    pub(crate) fn deadline(&self) -> Option<Deadline> {
        self.press.deadline()
    }

    fn act(&mut self, action: press::Action) {
        self.view.press_pending = self.press.deadline().is_some();
        if self.view.press_pending {
            self.defer_finishing();
        }
        let result = match action {
            press::Action::Start(gesture) => self.start_gesture(Some(gesture)),
            press::Action::Stop if self.view.status == "recording" => self.stop(),
            _ => Ok(()),
        };
        if let Err(error) = result {
            self.reset_press();
            self.view.error = Some(error.0.into());
        }
    }

    pub(crate) fn threshold(&mut self, ticket: Deadline) -> bool {
        let action = self.press.threshold(ticket);
        if action == press::Action::None {
            return false;
        }
        self.act(action);
        true
    }

    pub fn key(&mut self, event: &crate::input::KeyEvent) -> bool {
        if !self.view.preferences.enabled
            || !self.view.route_ready
            || self
                .view
                .applied_route
                .as_ref()
                .is_some_and(|r| r.settings.preset != routes::Preset::AppTranscription)
            || event.usage != u32::from(routes::TRANSCRIPTION_KEY)
            || self.view.preferences.input_device_id.as_deref() != Some(&event.input_device_id)
        {
            return false;
        }
        if event.pressed
            && (self.view.status == "inserting"
                || (self.view.status == "recording" && self.view.gesture.is_none()))
        {
            return false;
        }
        let action = if event.pressed {
            self.press.down(
                event,
                if self.view.applied_route.is_some() && !self.use_configured_trigger {
                    Trigger::Combined
                } else {
                    self.view.preferences.trigger
                },
                self.view
                    .applied_route
                    .as_ref()
                    .map(|r| r.settings.policy.long_press_threshold_ms)
                    .unwrap_or(self.view.preferences.long_press_threshold_ms),
                self.view.status == "recording",
            )
        } else {
            self.press.up(event)
        };
        self.act(action);
        true
    }
}
