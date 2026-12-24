use super::support::{Client, serve};
use ahakey_runtime_rust::{runtime::Runtime, voice::transcripts::Request};
use serde_json::json;
use tokio::sync::mpsc;

#[tokio::test]
async fn smoke_transcript_review_receipts_and_retention_on_helper_loss() {
    {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        let runtime = Runtime::open(path.clone()).await.unwrap();
        let (tx, mut rx) = mpsc::channel(32);
        runtime.attach_voice(tx).await;
        runtime
            .voice_event(json!({"type":"permissions","microphone":"granted","speech":"granted"}))
            .await;
        let started = runtime.control_voice("start", None).await.unwrap();
        rx.recv().await.unwrap();
        let id = started.session_id.unwrap();
        runtime.voice_event(json!({"type":"final","sessionId":id,"text":"latest private phrase","previousText":"earlier private phrase","requiresReview":true})).await;
        let (endpoint, server) = serve(&runtime).await;
        let mut client = Client::open(&endpoint).await;
        assert!(
            client
                .call("voice.transcript", json!({"action":"read","id":id}))
                .await
                .get("error")
                .is_some()
        );
        let hello = client.hello().await;
        assert!(
            hello["result"]["methods"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "voice.transcript")
        );
        client.subscribe().await;
        let entry = client
            .call("voice.transcript", json!({"action":"read","id":id}))
            .await;
        assert_eq!(entry["result"]["previousText"], "earlier private phrase");
        assert!(
            client
                .call(
                    "voice.transcript",
                    json!({"action":"copy","id":id,"revision":1})
                )
                .await
                .get("error")
                .is_some()
        );
        assert!(
            client
                .call(
                    "voice.transcript",
                    json!({"action":"read","id":id,"extra":true})
                )
                .await
                .get("error")
                .is_some()
        );
        let edited = client
            .call(
                "voice.transcript",
                json!({"action":"edit","id":id,"revision":1,"text":"reviewed private phrase"}),
            )
            .await;
        assert_eq!(edited["result"]["revision"], 2);
        let helper_runtime = runtime.clone();
        let helper = tokio::spawn(async move {
            let copy = rx.recv().await.unwrap();
            assert_eq!(copy["command"], "copyText");
            assert_eq!(copy["text"], "reviewed private phrase");
            assert_eq!(helper_runtime.voice().await.deferred_transcripts.len(), 1);
            helper_runtime
                .voice_event(
                    json!({"type":"copyReceipt","requestId":copy["requestId"],"copied":true}),
                )
                .await;
        });
        let copied = client
            .call(
                "voice.transcript",
                json!({"action":"copy","id":id,"revision":2,"confirmedReview":true}),
            )
            .await;
        assert_eq!(copied["result"]["copied"], true);
        helper.await.unwrap();
        assert!(runtime.voice().await.deferred_transcripts.is_empty());
        assert!(!runtime.voice().await.requires_review);
        assert_eq!(runtime.voice().await.text, "reviewed private phrase");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!text.contains("private phrase"));
        runtime.shutdown().await;
        server.abort();
        let reopened = Runtime::open(path).await.unwrap();
        assert!(reopened.voice().await.deferred_transcripts.is_empty());
        reopened.shutdown().await;
    }

    {
        let directory = tempfile::tempdir().unwrap();
        let runtime = Runtime::open(directory.path().join("state.json"))
            .await
            .unwrap();
        let (tx, mut rx) = mpsc::channel(32);
        runtime.attach_voice(tx).await;
        runtime
            .voice_event(json!({"type":"permissions","microphone":"granted","speech":"granted"}))
            .await;
        let view = runtime.control_voice("start", None).await.unwrap();
        rx.recv().await.unwrap();
        let id = view.session_id.unwrap();
        runtime
            .voice_event(json!({"type":"partial","sessionId":id,"text":"unfinished words"}))
            .await;
        runtime.detach_voice().await;
        let entry = runtime
            .voice_transcript(Request::Read { id: id.clone() })
            .await
            .unwrap();
        assert_eq!(entry["requiresReview"], true);
        assert!(
            runtime
                .voice_transcript(Request::Copy {
                    id: id.clone(),
                    revision: 1,
                    confirmed_review: true
                })
                .await
                .is_err()
        );
        assert_eq!(runtime.voice().await.deferred_transcripts.len(), 1);
        runtime.shutdown().await;
    }
}

#[tokio::test(start_paused = true)]
async fn copy_timeout_and_late_receipt_retain_the_document() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = Runtime::open(directory.path().join("state.json"))
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::channel(32);
    runtime.attach_voice(tx).await;
    runtime
        .voice_event(json!({"type":"permissions","microphone":"granted","speech":"granted"}))
        .await;
    let view = runtime.control_voice("start", None).await.unwrap();
    rx.recv().await.unwrap();
    let id = view.session_id.unwrap();
    runtime
        .voice_event(json!({"type":"final","sessionId":id,"text":"retained after timeout"}))
        .await;
    let requester = runtime.clone();
    let copied_id = id.clone();
    let copy = tokio::spawn(async move {
        requester
            .voice_transcript(Request::Copy {
                id: copied_id,
                revision: 1,
                confirmed_review: false,
            })
            .await
    });
    let command = rx.recv().await.unwrap();
    tokio::time::advance(std::time::Duration::from_secs(4)).await;
    assert_eq!(copy.await.unwrap().unwrap_err().0, "VOICE_COPY_UNCONFIRMED");
    runtime
        .voice_event(json!({"type":"copyReceipt","requestId":command["requestId"],"copied":true}))
        .await;
    assert_eq!(runtime.voice().await.deferred_transcripts.len(), 1);
    runtime.shutdown().await;
}
