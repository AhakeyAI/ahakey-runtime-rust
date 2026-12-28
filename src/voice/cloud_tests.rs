use super::*;
use crate::cloud::{Failure, Processed};
use serde_json::{Value, json};

fn ready() -> (Controller, tokio::sync::mpsc::Receiver<Value>) {
    let mut c = Controller::new(Preferences {
        auto_insert: true,
        ..Default::default()
    });
    let (tx, rx) = tokio::sync::mpsc::channel(32);
    c.sender = Some(tx);
    c.native_event(json!({"type":"permissions","microphone":"granted","speech":"granted","accessibility":true,"supportsProcessedText":true}));
    c.cloud_enabled = true;
    c.view.applied_route = Some(routes::Applied {
        action: routes::shortcut(109),
        settings: routes::Settings {
            preset: routes::Preset::AppTranscription,
            policy: routes::Policy {
                short_press_aha_type: true,
                ..Default::default()
            },
        },
    });
    (c, rx)
}
fn finish(c: &mut Controller) -> String {
    let id = c.view.session_id.clone().unwrap();
    c.stop().unwrap();
    c.native_event(json!({"type":"final","sessionId":id,"text":"原文"}));
    id
}
fn drain(rx: &mut tokio::sync::mpsc::Receiver<Value>) -> Vec<String> {
    let mut values = vec![];
    while let Ok(value) = rx.try_recv() {
        values.push(value["command"].as_str().unwrap().into());
    }
    values
}

#[test]
fn cloud_eligibility_timeout_and_session_ownership() {
    {
        let (mut c, mut rx) = ready();
        c.view.preferences.enabled = true;
        c.view.preferences.input_device_id = Some("hid-1".into());
        c.start_gesture(Some(Gesture::ShortPress)).unwrap();
        let id = finish(&mut c);
        c.pending_processing.take().unwrap();
        drain(&mut rx);
        let mut key = crate::input::KeyEvent {
            input_device_id: "hid-1".into(),
            name: "AhaKey".into(),
            usage: routes::TRANSCRIPTION_KEY.into(),
            pressed: true,
            timestamp_ms: "1".into(),
            held_ms: None,
        };
        assert!(c.key(&key));
        c.processed(
            &id,
            Processed {
                text: "上一句".into(),
                failure: None,
            },
        );
        assert!(c.view.press_pending);
        assert_eq!(c.view.deferred_transcripts[0].preview, "上一句");
        assert!(rx.try_recv().is_err());
        key.pressed = false;
        assert!(c.key(&key));
        assert_eq!(drain(&mut rx), ["start"]);
    }

    {
        let (mut c, mut rx) = ready();
        c.start_gesture(Some(Gesture::ShortPress)).unwrap();
        c.cloud_enabled = false; // Changes after recording starts affect the next recording.
        let id = finish(&mut c);
        assert_eq!(c.view.status, "processing");
        assert_eq!(c.pending_processing.take().unwrap().text, "原文");
        assert_eq!(drain(&mut rx), ["start", "stop", "processing"]);
        c.processed(
            &id,
            Processed {
                text: "整理后".into(),
                failure: None,
            },
        );
        let command = rx.try_recv().unwrap();
        assert_eq!(command["command"], "resolve");
        assert_eq!(command["text"], "整理后");
        c.processed(
            &id,
            Processed {
                text: "第二次".into(),
                failure: None,
            },
        );
        c.native_event(json!({"type":"final","sessionId":id,"text":"重复 final"}));
        assert!(rx.try_recv().is_err());
        assert_eq!(c.view.text, "整理后");
    }

    for (gesture, master) in [
        (Some(Gesture::LongPress), true),
        (None, true),
        (Some(Gesture::ShortPress), false),
    ] {
        let (mut c, mut rx) = ready();
        c.cloud_enabled = master;
        c.start_gesture(gesture).unwrap();
        finish(&mut c);
        assert!(c.pending_processing.is_none());
        if gesture.is_some() {
            assert_eq!(drain(&mut rx), ["start", "stop", "insert"]);
        } else {
            assert_eq!(drain(&mut rx), ["start", "stop"]);
            assert_eq!(c.view.deferred_transcripts[0].preview, "原文");
        }
    }

    {
        let (mut c, mut rx) = ready();
        c.start_gesture(Some(Gesture::ShortPress)).unwrap();
        let old = finish(&mut c);
        c.pending_processing.take();
        c.start().unwrap();
        let current = c.view.session_id.clone();
        drain(&mut rx);
        c.processed(
            &old,
            Processed {
                text: "旧原文".into(),
                failure: Some(Failure::Timeout),
            },
        );
        assert!(rx.try_recv().is_err());
        assert_eq!(c.view.session_id, current);
        assert!(c.view.text.is_empty());
        assert_eq!(c.view.deferred_transcripts[0].preview, "旧原文");
        c.cancel().unwrap();
        drain(&mut rx);
        c.start_gesture(Some(Gesture::ShortPress)).unwrap();
        let id = finish(&mut c);
        drain(&mut rx);
        c.processed(
            &id,
            Processed {
                text: "原文".into(),
                failure: Some(Failure::Timeout),
            },
        );
        let command = rx.try_recv().unwrap();
        assert_eq!(command["text"], "原文");
        assert_eq!(command["failure"], "AHATYPE_TIMEOUT");
        assert_eq!(c.view.status, "inserting");
        c.cancel().unwrap();
        assert!(c.pending_processing.is_none());
        assert!(c.view.processing_error.is_none());
        assert!(!c.session_auto_insert);
    }

    {
        let (mut c, mut rx) = ready();
        c.start_gesture(Some(Gesture::ShortPress)).unwrap();
        let id = c.view.session_id.clone().unwrap();
        c.stop().unwrap();
        c.native_event(
            json!({"type":"final","sessionId":id,"text":"需要核对","requiresReview":true}),
        );
        assert!(c.pending_processing.is_none());
        assert_eq!(drain(&mut rx), ["start", "stop"]);
        c.view.supports_processed_text = false;
        c.start_gesture(Some(Gesture::ShortPress)).unwrap();
        finish(&mut c);
        assert!(c.pending_processing.is_none());
        assert_eq!(drain(&mut rx), ["start", "stop", "insert"]);
        assert_eq!(
            c.view.processing_error.as_deref(),
            Some("AHATYPE_HELPER_UPDATE_REQUIRED")
        );
        c.native_event(json!({"type":"cancelled","sessionId":c.view.session_id}));
        assert_eq!(c.view.status, "idle");
        assert!(c.view.processing_error.is_none());
        assert!(!c.session_auto_insert);
    }
}
