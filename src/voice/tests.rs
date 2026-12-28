use super::*;
use serde_json::{Value, json};
use tokio::sync::mpsc;

fn controller() -> (Controller, mpsc::Receiver<Value>) {
    let (tx, rx) = mpsc::channel(32);
    let mut c = Controller::new(Preferences {
        enabled: true,
        input_device_id: Some("hid-1".into()),
        trigger: Trigger::Hold,
        ..Preferences::default()
    });
    c.sender = Some(tx);
    c.native_event(json!({"type":"permissions", "microphone":"granted", "speech":"granted", "accessibility":true}));
    (c, rx)
}
fn recording() -> (Controller, mpsc::Receiver<Value>) {
    let (mut c, rx) = controller();
    c.view.preferences.auto_insert = true;
    c.start().unwrap();
    (c, rx)
}

#[test]
fn native_permissions_and_session_ownership_gate_paste_and_review() {
    {
        let (mut c, _rx) = controller();
        let before = c.view.permission_revision;
        c.send(json!({"command":"refresh"})).unwrap();
        c.native_event(json!({"type":"unknown"}));
        assert_eq!(c.view.permission_revision, before);
        for (i, granted) in [true, false].into_iter().enumerate() {
            c.native_event(json!({"type":"permissions","accessibility":granted}));
            assert_eq!(c.view.permission_revision, before + i as u64 + 1);
            assert_eq!(c.view.accessibility, granted);
        }
    }

    {
        let (mut c, mut rx) = controller();
        c.view.preferences.auto_insert = true;
        assert!(c.key(&key("hid-1", true)));
        assert_eq!(rx.try_recv().unwrap()["autoInsert"], true);
        let final_event = json!({"type":"final", "sessionId":c.view.session_id, "text":"hello"});
        c.native_event(final_event.clone());
        assert_eq!(rx.try_recv().unwrap()["command"], "insert");
        c.native_event(final_event);
        assert!(rx.try_recv().is_err());
        c.cancel().unwrap();
        c.view.microphone = "denied".into();
        assert_eq!(c.start().unwrap_err().0, "VOICE_PERMISSION_REQUIRED");
    }

    {
        let (mut c, mut rx) = recording();
        let start = rx.try_recv().unwrap();
        c.native_event(json!({"type":"finalizing", "sessionId":start["sessionId"]}));
        assert_eq!(c.view.status, "finalizing");
        c.native_event(json!({"type":"permissions", "microphone":"denied", "speech":"granted", "accessibility":true}));
        assert_eq!(rx.try_recv().unwrap()["command"], "cancel");
        assert_eq!(c.view.error.as_deref(), Some("VOICE_PERMISSION_REQUIRED"));
        assert!(c.view.session_id.is_none());
        c.native_event(json!({"type":"final", "sessionId":start["sessionId"], "text":"late"}));
        assert!(c.view.text.is_empty());
        assert!(rx.try_recv().is_err());
    }

    {
        let (mut c, mut rx) = recording();
        assert_eq!(rx.try_recv().unwrap()["autoInsert"], false);
        let id = c.view.session_id.clone().unwrap();
        c.native_event(json!({"type":"final", "sessionId":id, "text":"preview"}));
        assert!(rx.try_recv().is_err(), "preview must never send insert");
        assert_eq!(c.transcripts.read(&id).unwrap().text, "preview");
        c.key(&key("hid-1", true));
        assert_eq!(rx.try_recv().unwrap()["autoInsert"], true);
    }

    {
        let (mut c, mut rx) = recording();
        rx.try_recv().unwrap();
        c.native_event(json!({"type":"final", "sessionId":c.view.session_id, "text":"new words", "previousText":"earlier words", "requiresReview":true}));
        assert!(rx.try_recv().is_err());
        assert!(c.view.requires_review);
        let entry = c
            .transcripts
            .read(c.view.session_id.as_ref().unwrap())
            .unwrap();
        assert_eq!(entry.previous_text.as_deref(), Some("earlier words"));
    }

    {
        let (mut c, mut rx) = recording();
        let old = rx.try_recv().unwrap()["sessionId"].clone();
        c.stop().unwrap();
        rx.try_recv().unwrap();
        c.start().unwrap();
        let current = rx.try_recv().unwrap()["sessionId"].clone();
        c.native_event(json!({"type":"final", "sessionId":old, "text":"first recording"}));
        assert!(rx.try_recv().is_err());
        assert_eq!(json!(c.view.session_id), current);
        assert_eq!(c.view.status, "recording");
        assert!(c.view.text.is_empty());
        assert_eq!(c.view.deferred_transcripts.len(), 1);
        c.native_event(json!({"type":"final", "sessionId":old, "text":"duplicate"}));
        assert_eq!(c.view.deferred_transcripts.len(), 1);
    }

    {
        let (mut c, mut rx) = recording();
        let id = c.view.session_id.clone();
        rx.try_recv().unwrap();
        c.cancel().unwrap();
        rx.try_recv().unwrap();
        c.native_event(json!({"type":"final", "sessionId":id, "text":"late"}));
        assert!(c.view.text.is_empty());
        assert!(rx.try_recv().is_err());
        c.start().unwrap();
        rx.try_recv().unwrap();
        c.native_event(json!({"type":"partial", "sessionId":id, "text":"old"}));
        assert!(c.view.text.is_empty());
    }
}
fn key(id: &str, pressed: bool) -> crate::input::KeyEvent {
    crate::input::KeyEvent {
        input_device_id: id.into(),
        name: "AhaKey".into(),
        usage: 109,
        pressed,
        timestamp_ms: "0".into(),
        held_ms: None,
    }
}

#[test]
fn hold_toggle_and_route_overrides_match_physical_edges() {
    let (mut c, mut rx) = controller();
    assert!(!c.key(&key("other", true)));
    assert!(rx.try_recv().is_err());
    c.key(&key("hid-1", true));
    let start = rx.try_recv().unwrap();
    assert_eq!(start["command"], "start");
    assert_eq!(start["autoInsert"], false);
    c.key(&key("hid-1", false));
    assert_eq!(rx.try_recv().unwrap()["command"], "stop");
    c.native_event(json!({"type":"final", "sessionId":start["sessionId"], "text":"你好"}));
    assert_eq!(c.view.status, "completed");
    assert_eq!(c.view.text, "你好");

    let (mut c, mut rx) = controller();
    c.view.applied_route = Some(routes::Applied {
        settings: routes::Settings {
            preset: routes::Preset::AppTranscription,
            policy: Default::default(),
        },
        action: routes::shortcut(109),
    });
    c.key(&key("hid-1", true));
    assert!(c.view.press_pending);
    assert!(rx.try_recv().is_err());
    c.reset_press();
    c.native_event(json!({"type":"permissions","speech":"granted","microphone":"granted","useConfiguredTrigger":true}));
    c.key(&key("hid-1", true));
    assert_eq!(rx.try_recv().unwrap()["command"], "start");
    c.key(&key("hid-1", false));
    assert_eq!(rx.try_recv().unwrap()["command"], "stop");

    let (mut c, mut rx) = controller();
    c.view.preferences.trigger = Trigger::Toggle;
    c.key(&key("hid-1", true));
    rx.try_recv().unwrap();
    c.key(&key("hid-1", false));
    assert!(rx.try_recv().is_err());
    c.key(&key("hid-1", true));
    assert_eq!(rx.try_recv().unwrap()["command"], "stop");
}
