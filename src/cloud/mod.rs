//! AhaType account and text-only processing. Credentials never enter IPC views.
pub mod http;
mod model;
mod order;
mod payments;
use crate::error::{Error, Result};
use async_trait::async_trait;
pub use model::{Failure, Profile, Request, View};
pub use order::{Order, Plan};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{Mutex, watch};

#[async_trait]
pub trait Gateway: Send + Sync {
    async fn request(
        &self,
        path: &str,
        body: Option<Value>,
        token: Option<&str>,
    ) -> std::result::Result<Value, Failure>;
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Saved {
    enabled: bool,
    token: String,
    profile: Option<Profile>,
    #[serde(default)]
    last_phone: String,
}
struct Account {
    saved: Saved,
    epoch: u64,
    revision: u64,
    busy: bool,
    error: Option<String>,
    order: Option<Order>,
    order_generation: u64,
    notice: Option<String>,
}
impl Account {
    fn view(&self) -> View {
        View {
            revision: self.revision,
            enabled: self.saved.enabled,
            logged_in: !self.saved.token.is_empty(),
            busy: self.busy,
            profile: self.saved.profile.clone(),
            membership: self
                .saved
                .profile
                .as_ref()
                .map(Profile::membership)
                .unwrap_or("unknown")
                .into(),
            error: self.error.clone(),
            login_phone: self.saved.last_phone.clone(),
            order: self.order.clone(),
            notice: self.notice.clone(),
            features: vec!["payments".into(), "coupons".into(), "switchAccount".into()],
        }
    }
}
pub struct Service {
    state: Mutex<Account>,
    path: PathBuf,
    gateway: Arc<dyn Gateway>,
    updates: watch::Sender<View>,
    load_error: Option<&'static str>,
    poll: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    stopped: std::sync::atomic::AtomicBool,
}
pub struct Processed {
    pub text: String,
    pub failure: Option<Failure>,
}
impl Service {
    pub fn open(path: PathBuf) -> Result<Arc<Self>> {
        let base = [
            "AHATYPE_API_BASE",
            "VIBE_TYPELESS_API_BASE",
            "VIBE_API_BASE",
        ]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "https://956798.xyz/prod-api".into());
        let base = if base.contains("://") {
            base
        } else {
            format!("https://{base}")
        };
        Self::with_gateway(path, Arc::new(http::HttpGateway::new(&base)?))
    }
    pub fn with_gateway(path: PathBuf, gateway: Arc<dyn Gateway>) -> Result<Arc<Self>> {
        let (mut saved, load_error) = match std::fs::read(&path) {
            Ok(data) => match serde_json::from_slice::<Saved>(&data) {
                Ok(saved) => (saved, None),
                Err(_) => (Saved::default(), Some("INVALID_AHATYPE_ACCOUNT")),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (Saved::default(), None),
            Err(_) => (Saved::default(), Some("STORAGE_ERROR")),
        };
        if saved.last_phone.is_empty() {
            saved.last_phone = saved
                .profile
                .as_ref()
                .map(|p| p.phone.clone())
                .unwrap_or_default();
        }
        let account = Account {
            saved,
            epoch: 0,
            revision: 0,
            busy: false,
            error: load_error.map(str::to_owned),
            order: None,
            order_generation: 0,
            notice: None,
        };
        let updates = watch::channel(account.view()).0;
        Ok(Arc::new(Self {
            state: Mutex::new(account),
            path,
            gateway,
            updates,
            load_error,
            poll: std::sync::Mutex::new(None),
            stopped: std::sync::atomic::AtomicBool::new(false),
        }))
    }
    fn save(&self, saved: &Saved) -> Result<()> {
        // Preserve an unreadable account file; optional cloud state must not
        // prevent device control and local speech from starting.
        if let Some(error) = self.load_error {
            return Err(Error(error));
        }
        crate::storage::atomic_write(
            &self.path,
            &serde_json::to_vec(saved).map_err(|_| Error("STORAGE_ERROR"))?,
        )
    }
    fn publish(&self, account: &mut Account) {
        account.revision += 1;
        self.updates.send_replace(account.view());
    }
    pub fn subscribe(&self) -> watch::Receiver<View> {
        self.updates.subscribe()
    }
    pub async fn view(&self) -> View {
        self.state.lock().await.view()
    }
    async fn fetch(
        &self,
        path: &str,
        body: Option<Value>,
        token: Option<&str>,
    ) -> std::result::Result<Value, Failure> {
        tokio::time::timeout(
            Duration::from_secs(8),
            self.gateway.request(path, body, token),
        )
        .await
        .unwrap_or(Err(Failure::Timeout))
    }
    pub async fn control(self: &Arc<Self>, request: Request) -> Result<View> {
        if self.stopped.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error("RUNTIME_STOPPING"));
        }
        if let Some(error) = self.load_error {
            return Err(Error(error));
        }
        if matches!(
            &request,
            Request::CreateOrder { .. } | Request::RefreshOrder {} | Request::CloseOrder {}
        ) {
            return self.payment_control(request).await;
        }
        let register = matches!(&request, Request::Register { .. });
        let coupon = matches!(&request, Request::RedeemCoupon { .. });
        let switching = matches!(&request, Request::SwitchAccount {});
        let mut account = self.state.lock().await;
        match &request {
            Request::SetEnabled { enabled } => {
                let mut saved = account.saved.clone();
                saved.enabled = *enabled;
                self.save(&saved)?;
                account.saved = saved;
                account.error = None;
                self.publish(&mut account);
                return Ok(account.view());
            }
            Request::Logout {} | Request::SwitchAccount {} => {
                let saved = Saved {
                    enabled: account.saved.enabled,
                    last_phone: account.saved.last_phone.clone(),
                    ..Default::default()
                };
                self.save(&saved)?;
                account.saved = saved;
                account.epoch += 1;
                account.busy = false;
                account.error = None;
                account.order = None;
                account.order_generation += 1;
                account.notice = Some(
                    if switching {
                        "switchAccount"
                    } else {
                        "loggedOut"
                    }
                    .into(),
                );
                self.cancel_poll();
                self.publish(&mut account);
                return Ok(account.view());
            }
            _ => {}
        }
        if account.busy {
            return Err(Error("AHATYPE_BUSY"));
        }
        let (path, body, login_phone) = match request {
            Request::Login { phone, password } | Request::Register { phone, password } => {
                // Route chosen below before consuming the enum; no credential is returned to the WebView.
                if phone.trim().is_empty()
                    || phone.len() > 128
                    || password.is_empty()
                    || password.len() > 1024
                {
                    return Err(Error("INVALID_PARAMS"));
                }
                (
                    if register {
                        "api/v1/auth/register"
                    } else {
                        "api/v1/auth/login"
                    },
                    Some(json!({"phone":phone.trim(),"password":password})),
                    Some(phone.trim().to_string()),
                )
            }
            Request::Refresh {} => {
                if account.saved.token.is_empty() {
                    return Err(Error("AHATYPE_LOGIN_REQUIRED"));
                }
                ("api/v1/auth/users/me", None, None)
            }
            Request::RedeemCoupon { code } => {
                if account.saved.token.is_empty() {
                    return Err(Error("AHATYPE_LOGIN_REQUIRED"));
                }
                if code.trim().is_empty() || code.len() > 256 {
                    return Err(Error("INVALID_PARAMS"));
                }
                (
                    "api/v1/coupon/redeem",
                    Some(json!({"code":code.trim()})),
                    None,
                )
            }
            _ => unreachable!(),
        };
        let token = account.saved.token.clone();
        let epoch = account.epoch;
        account.busy = true;
        account.error = None;
        account.notice = None;
        self.publish(&mut account);
        drop(account);
        let mut result = self
            .fetch(
                path,
                body,
                if login_phone.is_some() {
                    None
                } else {
                    Some(&token)
                },
            )
            .await;
        let mut new_token = None;
        if let (Ok(data), Some(phone)) = (&result, &login_phone) {
            let credential = data["access_token"]
                .as_str()
                .or_else(|| data["token"].as_str())
                .filter(|v| !v.is_empty() && v.len() <= 16_384);
            if let Some(credential) = credential {
                new_token = Some(credential.to_string());
                // A profile refresh failure does not invalidate a successful login.
                result = match tokio::time::timeout(
                    Duration::from_secs(3),
                    self.fetch("api/v1/auth/users/me", None, Some(credential)),
                )
                .await
                {
                    Ok(Ok(profile)) => Ok(profile),
                    Ok(Err(Failure::LoginRequired)) => Err(Failure::LoginRequired),
                    _ => Ok(data.clone()),
                };
                if let Ok(data) = &mut result
                    && data["phone"].is_null()
                {
                    data["phone"] = json!(phone);
                }
            } else {
                result = Err(Failure::InvalidResponse);
            }
        }
        let mut account = self.state.lock().await;
        if account.epoch != epoch
            || account.saved.token != token
            || self.stopped.load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(Error("AHATYPE_ACCOUNT_CHANGED"));
        }
        account.busy = false;
        let mut saved = account.saved.clone();
        let outcome = match result {
            Ok(data) => {
                if let Some(token) = new_token {
                    saved.token = token;
                }
                if let Some(phone) = &login_phone {
                    saved.last_phone = phone.clone();
                }
                let phone = login_phone
                    .as_deref()
                    .or_else(|| saved.profile.as_ref().map(|p| p.phone.as_str()))
                    .unwrap_or("");
                saved.profile = Some(Profile::from_value(&data, phone));
                match self.save(&saved) {
                    Ok(()) => {
                        account.saved = saved;
                        if login_phone.is_some() {
                            account.epoch += 1;
                            account.order = None;
                            account.order_generation += 1;
                            self.cancel_poll();
                        }
                        account.error = None;
                        account.notice = coupon.then(|| "couponRedeemed".into());
                        Ok(())
                    }
                    Err(error) => {
                        account.error = Some(error.0.into());
                        Err(error)
                    }
                }
            }
            Err(failure) => {
                if failure == Failure::LoginRequired && login_phone.is_none() {
                    saved.token.clear();
                    saved.profile = None;
                    account.epoch += 1;
                    account.order = None;
                    account.order_generation += 1;
                    self.cancel_poll();
                    // Revoke in-memory credentials even when disk removal fails.
                    account.saved = saved;
                    let _ = self.save(&account.saved);
                }
                account.error = Some(failure.code().into());
                Err(Error(failure.code()))
            }
        };
        self.publish(&mut account);
        outcome.map(|_| account.view())
    }
    pub async fn process(&self, text: String) -> Processed {
        let (token, epoch, membership) = {
            let account = self.state.lock().await;
            (
                account.saved.token.clone(),
                account.epoch,
                account
                    .saved
                    .profile
                    .as_ref()
                    .map(Profile::membership)
                    .unwrap_or("unknown"),
            )
        };
        let immediate = if token.is_empty() {
            Some(Failure::LoginRequired)
        } else if membership == "expired" {
            Some(Failure::MembershipExpired)
        } else if membership != "valid" {
            Some(Failure::MembershipUnknown)
        } else {
            None
        };
        if let Some(failure) = immediate {
            return Processed {
                text,
                failure: Some(failure),
            };
        }
        let result = self
            .fetch(
                "api/v1/typeless/process",
                Some(json!({"text":text})),
                Some(&token),
            )
            .await;
        let mut account = self.state.lock().await;
        if account.epoch != epoch || account.saved.token != token {
            return Processed {
                text,
                failure: Some(Failure::AccountChanged),
            };
        }
        let result = result.and_then(|data| {
            if let Some(profile) = &mut account.saved.profile {
                profile.merge_quota(&data["quota"]);
            }
            let output = data["text"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| data["result"].as_str())
                .map(str::trim)
                .filter(|v| !v.is_empty() && v.chars().count() <= 16_384);
            output.map(str::to_owned).ok_or(Failure::InvalidResponse)
        });
        if matches!(result, Err(Failure::LoginRequired)) {
            account.busy = false;
            account.saved.token.clear();
            account.saved.profile = None;
            account.epoch += 1;
            account.order = None;
            account.order_generation += 1;
            self.cancel_poll();
        }
        account.error = result.as_ref().err().map(|failure| failure.code().into());
        if self.save(&account.saved).is_err() {
            account.error = Some("STORAGE_ERROR".into());
        }
        self.publish(&mut account);
        match result {
            Ok(text) => Processed {
                text,
                failure: None,
            },
            Err(failure) => Processed {
                text,
                failure: Some(failure),
            },
        }
    }
}

#[cfg(test)]
mod tests;
