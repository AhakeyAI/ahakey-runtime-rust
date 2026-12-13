use super::*;
use std::{collections::VecDeque, sync::Mutex as SyncMutex};
use tokio::sync::oneshot;

type Answer = std::result::Result<Value, Failure>;
mod payment_tests;
type Call = (String, Option<Value>, Option<String>);
enum Reply {
    Now(Answer),
    Later(oneshot::Receiver<Answer>),
}
#[derive(Default)]
struct Fake {
    replies: SyncMutex<VecDeque<Reply>>,
    calls: SyncMutex<Vec<Call>>,
}
impl Fake {
    fn push(&self, value: Answer) {
        self.replies.lock().unwrap().push_back(Reply::Now(value));
    }
    fn pending(&self) -> oneshot::Sender<Answer> {
        let (tx, rx) = oneshot::channel();
        self.replies.lock().unwrap().push_back(Reply::Later(rx));
        tx
    }
}
#[async_trait]
impl Gateway for Fake {
    async fn request(&self, path: &str, body: Option<Value>, token: Option<&str>) -> Answer {
        self.calls
            .lock()
            .unwrap()
            .push((path.into(), body, token.map(str::to_owned)));
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected HTTP request");
        match reply {
            Reply::Now(v) => v,
            Reply::Later(rx) => rx.await.unwrap(),
        }
    }
}
fn profile() -> Profile {
    Profile::from_value(
        &json!({"phone":"test-phone","token_valid_until":"2099-01-01T00:00:00Z", "limit_daily":100,"used_weekly":9}),
        "",
    )
}
fn ready() -> (tempfile::TempDir, Arc<Service>, Arc<Fake>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("account.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&Saved {
            enabled: true,
            token: "synthetic-token".into(),
            profile: Some(profile()),
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();
    let gateway = Arc::new(Fake::default());
    let service = Service::with_gateway(path, gateway.clone()).unwrap();
    (dir, service, gateway)
}

#[tokio::test]
async fn login_register_profile_and_public_views_keep_credentials_private() {
    for register in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account.json");
        let fake = Arc::new(Fake::default());
        fake.push(Ok(json!({"access_token":"synthetic-secret"})));
        fake.push(Ok(
            json!({"tokenValidUntil":"2099-01-01 00:00:00","usedDaily":"3","limitDaily":100}),
        ));
        let service = Service::with_gateway(path.clone(), fake.clone()).unwrap();
        let request = if register {
            Request::Register {
                phone: " test-phone ".into(),
                password: "synthetic-password".into(),
            }
        } else {
            Request::Login {
                phone: " test-phone ".into(),
                password: "synthetic-password".into(),
            }
        };
        let view = service.control(request).await.unwrap();
        assert!(view.logged_in);
        assert_eq!(view.membership, "valid");
        assert_eq!(view.profile.as_ref().unwrap().used_daily, 3);
        assert_eq!(view.profile.as_ref().unwrap().phone, "test-phone");
        let wire = serde_json::to_string(&view).unwrap();
        assert!(!wire.contains("synthetic-secret") && !wire.contains("synthetic-password"));
        {
            let calls = fake.calls.lock().unwrap();
            assert_eq!(
                calls[0].0,
                if register {
                    "api/v1/auth/register"
                } else {
                    "api/v1/auth/login"
                }
            );
            assert!(calls[0].2.is_none());
            assert_eq!(calls[1].0, "api/v1/auth/users/me");
            assert_eq!(calls[1].2.as_deref(), Some("synthetic-secret"));
        }
        service
            .control(Request::SetEnabled { enabled: true })
            .await
            .unwrap();
        let reopened = Service::with_gateway(path.clone(), fake)
            .unwrap()
            .view()
            .await;
        assert!(reopened.enabled && reopened.logged_in);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}

#[tokio::test]
async fn processing_only_sends_text_merges_partial_quota_and_keeps_master_on_logout() {
    let (_dir, service, fake) = ready();
    fake.push(Ok(
        json!({"result":" 整理后的文字 ","quota":{"used_daily":4}}),
    ));
    let output = service.process("原文".into()).await;
    assert_eq!(output.text, "整理后的文字");
    assert_eq!(output.failure, None);
    let view = service.view().await;
    let profile = view.profile.unwrap();
    assert_eq!(
        (profile.used_daily, profile.limit_daily, profile.used_weekly),
        (4, 100, 9)
    );
    assert_eq!(
        fake.calls.lock().unwrap()[0].1,
        Some(json!({"text":"原文"}))
    );
    let view = service.control(Request::Logout {}).await.unwrap();
    assert!(view.enabled && !view.logged_in);
}

#[tokio::test]
async fn failures_preserve_original_and_only_authentication_clears_login() {
    for failure in [
        Failure::Quota,
        Failure::MembershipExpired,
        Failure::Network,
        Failure::Timeout,
        Failure::Unavailable,
        Failure::InvalidResponse,
        Failure::LoginRequired,
    ] {
        let (_dir, service, fake) = ready();
        fake.push(Err(failure));
        let result = service.process("保留原文".into()).await;
        assert_eq!(result.text, "保留原文");
        assert_eq!(result.failure, Some(failure));
        let view = service.view().await;
        assert!(view.enabled);
        assert_eq!(view.logged_in, failure != Failure::LoginRequired);
    }
    let (_dir, service, fake) = ready();
    fake.push(Ok(json!({"text":"  "})));
    let result = service.process("原文".into()).await;
    assert_eq!(result.text, "原文");
    assert_eq!(result.failure, Some(Failure::InvalidResponse));
}

#[tokio::test(start_paused = true)]
async fn hard_deadline_cancels_request_and_late_result_cannot_arrive() {
    let (_dir, service, fake) = ready();
    let tx = fake.pending();
    let task = tokio::spawn(async move { service.process("原文".into()).await });
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(7999)).await;
    assert!(!task.is_finished());
    tokio::time::advance(Duration::from_millis(1)).await;
    let result = task.await.unwrap();
    assert_eq!(result.failure, Some(Failure::Timeout));
    assert_eq!(result.text, "原文");
    assert!(tx.send(Ok(json!({"text":"迟到的整理"}))).is_err());
}

#[tokio::test]
async fn old_request_cannot_revoke_a_new_account() {
    let (_dir, service, fake) = ready();
    let tx = fake.pending();
    let old = service.clone();
    let task = tokio::spawn(async move { old.process("旧账户原文".into()).await });
    tokio::task::yield_now().await;
    service.control(Request::Logout {}).await.unwrap();
    fake.push(Ok(json!({"token":"new-synthetic-token"})));
    fake.push(Ok(json!({"token_valid_until":"2099-01-01T00:00:00Z"})));
    service
        .control(Request::Login {
            phone: "new-phone".into(),
            password: "new-password".into(),
        })
        .await
        .unwrap();
    tx.send(Err(Failure::LoginRequired)).unwrap();
    let result = task.await.unwrap();
    assert_eq!(result.failure, Some(Failure::AccountChanged));
    let view = service.view().await;
    assert!(view.logged_in && view.enabled);
    assert_eq!(view.profile.unwrap().phone, "new-phone");
}

#[tokio::test]
async fn membership_uses_subscription_date_and_missing_membership_never_calls_cloud() {
    for (date, state) in [
        (None, "unknown"),
        (Some("bad-date"), "unreadable"),
        (Some("2000-01-01T00:00:00Z"), "expired"),
    ] {
        let (_dir, service, fake) = ready();
        service
            .state
            .lock()
            .await
            .saved
            .profile
            .as_mut()
            .unwrap()
            .valid_until = date.map(str::to_owned);
        assert_eq!(service.view().await.membership, state);
        assert!(service.process("原文".into()).await.failure.is_some());
        assert!(fake.calls.lock().unwrap().is_empty());
        assert!(service.view().await.logged_in);
    }
    assert_eq!(
        Profile::from_value(&json!({"exp":4102444800_u64}), "").membership(),
        "unknown"
    );
}

#[tokio::test]
async fn corrupted_account_does_not_block_runtime_or_overwrite_original() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.ahatype.json");
    std::fs::write(&path, b"old unreadable account").unwrap();
    let runtime = crate::runtime::Runtime::open(dir.path().join("state.json"))
        .await
        .unwrap();
    assert_eq!(
        runtime.ahatype().await.error.as_deref(),
        Some("INVALID_AHATYPE_ACCOUNT")
    );
    assert_eq!(
        runtime
            .control_ahatype(Request::SetEnabled { enabled: true })
            .await
            .unwrap_err()
            .0,
        "INVALID_AHATYPE_ACCOUNT"
    );
    assert_eq!(std::fs::read(path).unwrap(), b"old unreadable account");
    runtime.shutdown().await;
}

#[test]
fn server_failures_distinguish_quota_membership_authentication_and_malformed_success() {
    for (status, data, failure) in [
        (403, json!({"msg":"今日额度不足"}), Failure::Quota),
        (403, json!({"msg":"会员到期"}), Failure::MembershipExpired),
        (403, json!({"msg":"forbidden"}), Failure::Unavailable),
        (200, json!({"code":"401"}), Failure::LoginRequired),
        (
            500,
            json!({"message":"Token expired"}),
            Failure::LoginRequired,
        ),
        (200, json!({"data":"unexpected"}), Failure::InvalidResponse),
    ] {
        assert_eq!(model::payload(status, &data), Err(failure));
    }
}
