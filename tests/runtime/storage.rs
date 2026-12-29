use super::*;

#[tokio::test]
async fn smoke_restart_marks_unfinished_operations_unknown_and_corrupt_storage_is_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("journal.json");
    let record = |id: &str, status: &str| {
        json!({
            "request": apply("base", id),
            "operation": {"operationId":id, "deviceId":"test-x1", "status":status,
                "progress":if status == "completed" {1.0} else {0.4},
            "effect":if status == "completed" {"complete"} else {"partial"}, "errorCode":null}
        })
    };
    // Older journals omit oled_transaction; recover them through the real storage path.
    let journal = json!({"version":1,"operations":{
        "pending":record("pending", "running"), "completed":record("completed", "completed")
    },"configurations":{}});
    std::fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();
    let runtime = Runtime::open(path.clone()).await.unwrap();
    let recovered = runtime.operation("pending").await.unwrap();
    assert_eq!(recovered.status, "failed");
    assert_eq!(recovered.effect, "unknown");
    assert_eq!(recovered.error_code.as_deref(), Some("RUNTIME_RESTARTED"));
    assert_eq!(
        runtime.operation("completed").await.unwrap().status,
        "completed"
    );
    runtime.shutdown().await;
    // Never recover a request under another operation or device's identity.
    for field in [
        "/request/operationId",
        "/operation/operationId",
        "/operation/deviceId",
    ] {
        let mut damaged = journal.clone();
        *damaged["operations"]["pending"].pointer_mut(field).unwrap() = json!("other");
        let bytes = serde_json::to_vec(&damaged).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        assert!(matches!(
            Runtime::open(path.clone()).await,
            Err(Error("STORAGE_CORRUPT"))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    std::fs::write(path, b"broken").unwrap();
    assert!(
        Runtime::open(directory.path().join("journal.json"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn dropping_an_admission_reply_cannot_strand_the_device() {
    let (_directory, runtime) = setup(Box::<MockX1>::default(), true, None).await;
    let base = runtime.configuration("test-x1").await.unwrap().base_token;
    let request = apply(&base, "lost-reply");
    // Poll through synchronous admission and drop the reply while the journal is saved.
    let _ = futures_util::poll!(Box::pin(runtime.apply(request.clone())));
    let saved = terminal(&runtime, "lost-reply").await;
    assert_eq!(saved.status, "completed");
    assert_eq!(runtime.apply(request).await.unwrap().status, "completed");
    assert!(runtime.configuration("test-x1").await.is_ok());
    runtime.shutdown().await;
}

#[tokio::test]
async fn resume_that_cannot_be_persisted_preserves_the_pause_receipt() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    let operation = json!({
        "operationId":"paused", "deviceId":"test-x1", "status":"paused",
        "effect":"unknown", "progress":0.5, "errorCode":"RUNTIME_RESTARTED"
    });
    let request = ahakey_runtime_rust::oled::Upload {
        operation_id: "paused".into(),
        device_id: "test-x1".into(),
        base_token: "old".into(),
        resource_id: "0".repeat(64),
        target: ahakey_runtime_rust::oled::Target::ModeDefault { mode: 0 },
    };
    let journal = json!({"version":1,"operations":{
        "paused":{"request":request, "operation":operation}
    },"configurations":{}});
    std::fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();
    let runtime = Runtime::open(path.clone()).await.unwrap();
    runtime
        .register(
            AhaKey {
                device_id: "test-x1".into(),
                name: "Test X1".into(),
                hardware: Box::<MockX1>::default(),
            },
            None,
            true,
        )
        .await
        .unwrap();
    ready(&runtime).await;
    // Simulate a failed atomic replacement without depending on OS-specific permissions.
    std::fs::rename(&path, directory.path().join("original")).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(
        runtime.resume_operation("paused").await.unwrap_err().0,
        "STORAGE_ERROR"
    );
    assert_eq!(json!(runtime.operation("paused").await.unwrap()), operation);
    assert!(runtime.configuration("test-x1").await.is_ok());
    runtime.shutdown().await;
}
