use super::*;
use crate::voice::handoff::{Choice, Edit, Preview, Request};
use serde_json::{Value, json};

fn legacy(memory: &Arc<Mutex<Memory>>, typed: bool) {
    let mut m = memory.lock().unwrap();
    m.handoff = Some(HandoffMemory {
        legacy: !typed,
        ..Default::default()
    });
    m.legacy_state = Some(2);
    m.routes[0][4] = 110;
    m.routes[2][4] = 111;
}
async fn preview(runtime: &Runtime) -> Preview {
    serde_json::from_value(
        runtime
            .voice_handoff(Request::Prepare {
                device_id: "k1".into(),
            })
            .await
            .unwrap(),
    )
    .unwrap()
}
fn request(plan: &Preview, id: &str) -> Edit {
    Edit {
        operation_id: id.into(),
        device_id: plan.device_id.clone(),
        connection_id: plan.connection_id.clone(),
        baseline: plan.baseline.clone(),
        input_device_id: "hid-42".into(),
        choice: Choice::Local,
        confirmed: true,
    }
}

#[tokio::test]
async fn handoff_preconditions_and_idempotent_owner_transition() {
    {
        let (_dir, runtime, memory) = open().await;
        legacy(&memory, false);
        let plan = preview(&runtime).await;
        let mut request = request(&plan, "guard");
        request.confirmed = false;
        assert_eq!(
            runtime
                .voice_handoff(Request::Apply {
                    request: request.clone()
                })
                .await
                .unwrap_err()
                .0,
            "CONFIRMATION_REQUIRED"
        );
        request.confirmed = true;
        assert_eq!(
            runtime
                .voice_handoff(Request::Apply {
                    request: request.clone()
                })
                .await
                .unwrap_err()
                .0,
            "VOICE_UNAVAILABLE"
        );
        let _speech = enable_voice(&runtime).await;
        let mut cloud = request.clone();
        cloud.choice = Choice::Cloud;
        assert_eq!(
            runtime
                .voice_handoff(Request::Apply { request: cloud })
                .await
                .unwrap_err()
                .0,
            "AHATYPE_LOGIN_REQUIRED"
        );
        memory.lock().unwrap().descriptions[1] = "External".into();
        runtime
            .voice_handoff(Request::Apply { request })
            .await
            .unwrap();
        let op = done(&runtime, "guard").await;
        assert_eq!(op.error_code.as_deref(), Some("VOICE_HANDOFF_CHANGED"));
        assert!(!op.voice_handoff.unwrap().host_prepared);
        assert_eq!(op.effect, "none");
        assert!(runtime.voice().await.routes.is_empty());
        assert!(memory.lock().unwrap().writes.is_empty());
        runtime.shutdown().await;
    }

    for typed in [false, true] {
        let (dir, runtime, memory) = open().await;
        legacy(&memory, typed);
        let plan = preview(&runtime).await;
        assert!(memory.lock().unwrap().writes.is_empty());
        let mut speech = enable_voice(&runtime).await;
        let request = request(&plan, "handoff");
        runtime
            .voice_handoff(Request::Apply {
                request: request.clone(),
            })
            .await
            .unwrap();
        let op = done(&runtime, "handoff").await;
        assert_eq!(op.status, "completed", "{op:?}");
        let status = op.voice_handoff.unwrap();
        assert!(status.host_prepared);
        assert_eq!(status.before, plan.baseline);
        assert_eq!(
            status.verified_connection_id.as_deref(),
            Some(plan.connection_id.as_str())
        );
        {
            let m = memory.lock().unwrap();
            assert_eq!(m.legacy_state, Some(3));
            assert_eq!(m.routes, [f18_route(); 4]);
            assert_eq!(
                m.descriptions,
                std::array::from_fn::<_, 4, _>(|_| "Voice".to_string())
            );
            assert_eq!(m.writes.last().unwrap(), &frame(0x96, &[3]));
            let save = m.writes.iter().position(|w| w[2] == 4).unwrap();
            assert_eq!(save, m.writes.len() - 2);
            if !typed {
                assert_eq!(
                    m.writes.iter().map(|q| q[2]).collect::<Vec<_>>(),
                    vec![0x73, 0x73, 4, 0x96]
                );
            }
        }
        let journal: Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("state.json")).unwrap()).unwrap();
        assert_eq!(
            journal["operations"]["handoff"]["request"]["baseline"],
            json!(plan.baseline)
        );
        assert!(runtime.voice().await.route_ready);
        assert!(runtime.voice().await.preferences.auto_insert);
        tap(&runtime, 109).await;
        assert_eq!(speech.recv().await.unwrap()["command"], "start");
        let count = memory.lock().unwrap().writes.len();
        assert_eq!(
            runtime
                .voice_handoff(Request::Apply { request })
                .await
                .unwrap()["status"],
            "completed"
        );
        assert_eq!(memory.lock().unwrap().writes.len(), count);
        runtime.shutdown().await;
    }

    {
        let (_dir, runtime, memory) = open().await;
        legacy(&memory, false);
        {
            let mut m = memory.lock().unwrap();
            m.legacy_state = Some(3);
            m.routes = [f18_route(); 4];
        }
        let plan = preview(&runtime).await;
        let _speech = enable_voice(&runtime).await;
        runtime
            .voice_handoff(Request::Apply {
                request: request(&plan, "host-only"),
            })
            .await
            .unwrap();
        assert_eq!(done(&runtime, "host-only").await.status, "completed");
        assert!(memory.lock().unwrap().writes.is_empty());
        runtime.shutdown().await;
    }
}

#[tokio::test]
async fn handoff_write_failures_recovery_and_host_loss() {
    for scenario in ["key", "save", "bindings", "owner"] {
        let (_dir, runtime, memory) = open().await;
        legacy(&memory, false);
        let plan = preview(&runtime).await;
        let _speech = enable_voice(&runtime).await;
        {
            let mut m = memory.lock().unwrap();
            let h = m.handoff.as_mut().unwrap();
            match scenario {
                "key" => h.fail_opcode = Some(0x73),
                "save" => h.fail_opcode = Some(4),
                "bindings" => h.revert_after_save = true,
                _ => h.change_owner_save = true,
            }
        }
        runtime
            .voice_handoff(Request::Apply {
                request: request(&plan, "partial"),
            })
            .await
            .unwrap();
        let op = done(&runtime, "partial").await;
        assert_eq!(op.status, "failed", "{op:?}");
        assert!(op.voice_handoff.unwrap().host_prepared);
        assert!(memory.lock().unwrap().writes.iter().all(|q| q[2] != 0x96));
        assert!(!runtime.voice().await.route_ready);
        assert_eq!(runtime.voice().await.routes["k1"].len(), 4);
        runtime.shutdown().await;
    }

    {
        let (dir, runtime, memory) = open().await;
        legacy(&memory, false);
        let plan = preview(&runtime).await;
        let _speech = enable_voice(&runtime).await;
        memory
            .lock()
            .unwrap()
            .handoff
            .as_mut()
            .unwrap()
            .lose_owner_reply = true;
        runtime
            .voice_handoff(Request::Apply {
                request: request(&plan, "lost-owner"),
            })
            .await
            .unwrap();
        let op = done(&runtime, "lost-owner").await;
        assert_eq!(op.status, "failed");
        assert_eq!(op.effect, "unknown");
        let count = memory.lock().unwrap().writes.len();
        runtime.shutdown().await;
        drop(runtime);
        memory.lock().unwrap().handoff.as_mut().unwrap().unreadable = false;
        let runtime = Runtime::open(dir.path().join("state.json")).await.unwrap();
        runtime
            .register(
                AhaKey {
                    device_id: "k1".into(),
                    name: "K1 fixture".into(),
                    hardware: Box::new(Keyboard {
                        memory: memory.clone(),
                        pending: None,
                        generation: 10,
                    }),
                },
                None,
                false,
            )
            .await
            .unwrap();
        let actual = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let snapshot = runtime.subscribe().await.0;
                if let Some(connection) =
                    snapshot["devices"][0]["information"]["connectionId"].as_str()
                {
                    match runtime
                        .voice_handoff(Request::Verify {
                            operation_id: "lost-owner".into(),
                            connection_id: connection.into(),
                        })
                        .await
                    {
                        Ok(value) => break value,
                        Err(e) if ["BUSY", "DEVICE_NOT_READY"].contains(&e.0) => {}
                        Err(e) => panic!("{e:?}"),
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(actual["status"], "completed");
        assert_eq!(actual["voiceHandoff"]["recovered"], true);
        assert_eq!(
            actual["voiceHandoff"]["verifiedConnectionId"],
            "k1-connection-11"
        );
        assert_eq!(memory.lock().unwrap().writes.len(), count);
        runtime.shutdown().await;
    }

    for lose_host in [false, true] {
        let (_dir, runtime, memory) = open().await;
        legacy(&memory, false);
        let plan = preview(&runtime).await;
        let mut speech = enable_voice(&runtime).await;
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        memory.lock().unwrap().handoff.as_mut().unwrap().gate =
            Some((entered.clone(), release.clone()));
        runtime
            .voice_handoff(Request::Apply {
                request: request(&plan, "gated"),
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .unwrap();
        tap(&runtime, 109).await;
        assert!(speech.try_recv().is_err());
        assert_eq!(
            runtime.control_voice("start", None).await.unwrap_err().0,
            "VOICE_BUSY"
        );
        if lose_host {
            runtime.detach_voice().await;
        }
        release.notify_one();
        let op = done(&runtime, "gated").await;
        assert_eq!(op.status, if lose_host { "failed" } else { "completed" });
        if lose_host {
            assert!(memory.lock().unwrap().writes.iter().all(|w| w[2] != 0x96));
        }
        runtime.shutdown().await;
    }
}
