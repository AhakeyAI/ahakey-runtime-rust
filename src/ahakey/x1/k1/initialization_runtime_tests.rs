use super::*;
use crate::voice::initialization::{Edit, Preview, Request};
use serde_json::{Value, json};

#[tokio::test]
async fn initialization_ipc_durability_and_idempotence() {
    {
        let (_dir, runtime, memory) = open().await;
        initialize_memory(&memory, 2);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(crate::ipc::serve(
            listener,
            runtime.clone(),
            "test-token".into(),
        ));
        let mut client = setup_rpc::Client::open(&endpoint).await;
        let prepare = json!({"action":"prepare","deviceId":"k1"});
        assert!(schema("VoiceInitializationRequest", &prepare));
        assert_eq!(
            client.call("voice.initialize", prepare.clone()).await["error"]["data"]["code"],
            "PERMISSION_DENIED"
        );
        let hello = client.hello().await;
        assert!(
            hello["result"]["methods"]
                .as_array()
                .unwrap()
                .contains(&json!("voice.initialize"))
        );
        client.subscribe().await;
        assert_eq!(
            client
                .call(
                    "voice.initialize",
                    json!({"action":"prepare","deviceId":"k1","extra":true})
                )
                .await["error"]["data"]["code"],
            "INVALID_PARAMS"
        );
        let proposal = client.call("voice.initialize", prepare).await;
        let plan: Preview = serde_json::from_value(proposal["result"].clone()).unwrap();
        let response = client
            .call(
                "voice.initialize",
                json!({"action":"initialize","request":edit(&plan,"ipc-initialize")}),
            )
            .await;
        assert_eq!(response["result"]["operationId"], "ipc-initialize");
        assert_eq!(done(&runtime, "ipc-initialize").await.status, "completed");
        let op = client
            .call("operation.get", json!({"operationId":"ipc-initialize"}))
            .await;
        assert!(schema("Operation", &op["result"]));
        assert_eq!(
            op["result"]["voiceInitialization"]["verifiedConnectionId"],
            plan.connection_id
        );
        assert!(
            client
                .events
                .iter()
                .any(|event| event["params"]["type"] == "operation.changed"
                    && event["params"]["data"]["voiceInitialization"].is_object())
        );
        let verify = json!({"action":"verify","operationId":"ipc-initialize","connectionId":plan.connection_id});
        assert!(schema("VoiceInitializationRequest", &verify));
        assert_eq!(
            client.call("voice.initialize", verify).await["result"]["voiceInitialization"]["recovered"],
            true
        );
        drop(client);
        runtime.shutdown().await;
        server.abort();
    }

    for source in [0, 2, 3] {
        let (_dir, runtime, memory) = open().await;
        initialize_memory(&memory, source);
        memory.lock().unwrap().routes[1][4] = 110;
        let plan = preview(&runtime).await;
        assert!(schema("VoiceInitializationPreview", &json!(plan)));
        let request = edit(&plan, "initialize");
        assert!(schema(
            "VoiceInitializationRequest",
            &json!(Request::Initialize {
                request: request.clone()
            })
        ));
        let mut unconfirmed = request.clone();
        unconfirmed.confirmed = false;
        assert!(!schema("VoiceInitializationEdit", &json!(unconfirmed)));
        assert_eq!(
            runtime
                .voice_initialization(Request::Initialize {
                    request: unconfirmed
                })
                .await
                .unwrap_err()
                .0,
            "CONFIRMATION_REQUIRED"
        );
        assert!(memory.lock().unwrap().writes.is_empty());
        let accepted = runtime
            .voice_initialization(Request::Initialize {
                request: request.clone(),
            })
            .await
            .unwrap();
        assert!(schema("Operation", &accepted));
        let result = done(&runtime, "initialize").await;
        assert_eq!(result.status, "completed", "{result:?}");
        assert_eq!(result.effect, "complete");
        assert_eq!(
            result
                .voice_initialization
                .as_ref()
                .unwrap()
                .verified_connection_id
                .as_ref(),
            Some(&plan.connection_id)
        );
        assert!(!runtime.voice().await.preferences.enabled);
        assert!(runtime.voice().await.routes.is_empty());
        {
            let m = memory.lock().unwrap();
            for mode in &plan.baseline.modes {
                assert_eq!(m.routes[mode.mode as usize].as_slice(), mode.record);
            }
            assert_eq!(m.writes.iter().filter(|q| q[4] == 0x20).count(), 1);
            assert_eq!(m.writes.iter().filter(|q| q[4] == 0x22).count(), 1);
        }
        let count = memory.lock().unwrap().writes.len();
        assert_eq!(
            runtime
                .voice_initialization(Request::Initialize { request })
                .await
                .unwrap()["status"],
            "completed"
        );
        assert_eq!(
            runtime
                .voice_initialization(Request::Prepare {
                    device_id: "k1".into()
                })
                .await
                .unwrap_err()
                .0,
            "VOICE_INITIALIZATION_NOT_NEEDED"
        );
        assert_eq!(memory.lock().unwrap().writes.len(), count);
        runtime.shutdown().await;
    }
}

fn initialize_memory(memory: &Arc<Mutex<Memory>>, voice: u8) {
    let mut m = memory.lock().unwrap();
    m.legacy_state = Some(voice);
    m.initialization = Some(InitializationMemory {
        state: 4,
        ..Default::default()
    });
}
async fn preview(runtime: &Runtime) -> Preview {
    serde_json::from_value(
        runtime
            .voice_initialization(Request::Prepare {
                device_id: "k1".into(),
            })
            .await
            .unwrap(),
    )
    .unwrap()
}
fn edit(plan: &Preview, id: &str) -> Edit {
    Edit {
        operation_id: id.into(),
        device_id: plan.device_id.clone(),
        connection_id: plan.connection_id.clone(),
        baseline: plan.baseline.clone(),
        confirmed: true,
    }
}
fn schema(name: &str, value: &Value) -> bool {
    let schema: Value =
        serde_json::from_str(include_str!("../../../../contracts/runtime-v1/schema.json")).unwrap();
    jsonschema::validator_for(&json!({"$ref":format!("#/$defs/{name}"),"$defs":schema["$defs"]}))
        .unwrap()
        .is_valid(value)
}
async fn connection(runtime: &Runtime) -> String {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let snapshot = runtime.subscribe().await.0;
            if snapshot["devices"][0]["connectionState"] == "ready" {
                return snapshot["devices"][0]["information"]["connectionId"]
                    .as_str()
                    .unwrap()
                    .into();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn initialization_guards_sources_storage_and_uncertain_commits() {
    for after_begin in [false, true] {
        let (_dir, runtime, memory) = open().await;
        initialize_memory(&memory, 3);
        let plan = preview(&runtime).await;
        if after_begin {
            memory
                .lock()
                .unwrap()
                .initialization
                .as_mut()
                .unwrap()
                .change_after_begin = true;
        } else {
            memory.lock().unwrap().routes[0][4] = 111;
        }
        runtime
            .voice_initialization(Request::Initialize {
                request: edit(&plan, "changed"),
            })
            .await
            .unwrap();
        let result = done(&runtime, "changed").await;
        assert_eq!(
            result.error_code.as_deref(),
            Some("VOICE_INITIALIZATION_CHANGED")
        );
        assert_eq!(result.effect, if after_begin { "unknown" } else { "none" });
        assert!(!memory.lock().unwrap().writes.iter().any(|q| q[4] == 0x22));
        if !after_begin {
            assert!(memory.lock().unwrap().writes.is_empty());
        }
        runtime.shutdown().await;
    }

    initialization_lost_commit_is_verified_without_republishing_even_after_restart().await;

    {
        let (dir, runtime, memory) = open().await;
        initialize_memory(&memory, 3);
        let plan = preview(&runtime).await;
        let mut speech = enable_voice(&runtime).await;
        tap(&runtime, 109).await;
        assert_eq!(
            runtime
                .voice_initialization(Request::Initialize {
                    request: edit(&plan, "active")
                })
                .await
                .unwrap_err()
                .0,
            "VOICE_BUSY"
        );
        runtime
            .control_voice("cancel", runtime.voice().await.session_id.as_deref())
            .await
            .unwrap();
        while speech.try_recv().is_ok() {}
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        memory.lock().unwrap().initialization.as_mut().unwrap().gate =
            Some((entered.clone(), release.clone()));
        runtime
            .voice_initialization(Request::Initialize {
                request: edit(&plan, "blocked"),
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .unwrap();
        tap(&runtime, 109).await;
        assert!(speech.try_recv().is_err());
        assert_ne!(runtime.voice().await.status, "recording");
        release.notify_one();
        assert_eq!(done(&runtime, "blocked").await.status, "completed");
        initialize_memory(&memory, 3);
        let plan = preview(&runtime).await;
        let path = dir.path().join("state.json");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let count = memory.lock().unwrap().writes.len();
        assert_eq!(
            runtime
                .voice_initialization(Request::Initialize {
                    request: edit(&plan, "storage")
                })
                .await
                .unwrap_err()
                .0,
            "STORAGE_ERROR"
        );
        assert_eq!(memory.lock().unwrap().writes.len(), count);
        runtime.shutdown().await;
    }
}

async fn initialization_lost_commit_is_verified_without_republishing_even_after_restart() {
    for disconnected in [false, true] {
        let (dir, runtime, memory) = open().await;
        initialize_memory(&memory, 2);
        let plan = preview(&runtime).await;
        if disconnected {
            memory
                .lock()
                .unwrap()
                .initialization
                .as_mut()
                .unwrap()
                .disconnect_on_commit = true;
        } else {
            memory.lock().unwrap().lose_commit = true;
        }
        runtime
            .voice_initialization(Request::Initialize {
                request: edit(&plan, "lost"),
            })
            .await
            .unwrap();
        let result = done(&runtime, "lost").await;
        assert_eq!(
            result.status,
            if disconnected { "failed" } else { "completed" }
        );
        let writes = memory.lock().unwrap().writes.len();
        runtime.shutdown().await;
        drop(runtime);
        let runtime = Runtime::open(dir.path().join("state.json")).await.unwrap();
        memory
            .lock()
            .unwrap()
            .initialization
            .as_mut()
            .unwrap()
            .unreadable = false;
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
        let current = connection(&runtime).await;
        let stale = Request::Verify {
            operation_id: "lost".into(),
            connection_id: plan.connection_id,
        };
        assert_eq!(
            runtime.voice_initialization(stale).await.unwrap_err().0,
            "CONNECTION_CHANGED"
        );
        // The worker may still be completing its initial read; retry only this read-only request.
        let recovered = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let value = runtime
                    .voice_initialization(Request::Verify {
                        operation_id: "lost".into(),
                        connection_id: current.clone(),
                    })
                    .await;
                if !matches!(&value, Err(e) if e.0 == "BUSY") {
                    break value.unwrap();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(recovered["status"], "completed");
        assert_eq!(
            recovered["voiceInitialization"]["verifiedConnectionId"],
            current
        );
        assert_eq!(recovered["voiceInitialization"]["recovered"], true);
        assert_eq!(memory.lock().unwrap().writes.len(), writes);
        runtime.shutdown().await;
    }
}
