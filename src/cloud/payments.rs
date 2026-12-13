use super::*;
use std::sync::atomic::Ordering;
use tokio::time::{Instant, timeout_at};

impl Service {
    pub(super) fn cancel_poll(&self) {
        if let Some(task) = self.poll.lock().unwrap().take() {
            task.abort();
        }
    }
    pub fn shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        self.cancel_poll();
        self.updates.send_modify(|_| {});
    }
    pub(super) async fn payment_control(self: &Arc<Self>, request: Request) -> Result<View> {
        if matches!(request, Request::RefreshOrder {}) {
            self.refresh_order(None, true).await?;
            return Ok(self.view().await);
        }
        let mut account = self.state.lock().await;
        if matches!(request, Request::CloseOrder {}) {
            account.order = None;
            account.order_generation += 1;
            account.notice = Some("orderClosed".into());
            account.error = None;
            self.cancel_poll();
            self.publish(&mut account);
            return Ok(account.view());
        }
        let Request::CreateOrder { plan } = request else {
            unreachable!()
        };
        if account.busy {
            return Err(Error("AHATYPE_BUSY"));
        }
        if account.saved.token.is_empty() {
            return Err(Error("AHATYPE_LOGIN_REQUIRED"));
        }
        self.cancel_poll();
        account.order_generation += 1;
        account.order = None;
        let generation = account.order_generation;
        let epoch = account.epoch;
        let token = account.saved.token.clone();
        account.busy = true;
        account.error = None;
        account.notice = None;
        self.publish(&mut account);
        drop(account);
        let result = self
            .fetch(
                "api/v1/payment/wechat/native",
                Some(json!({"plan":plan,"description":plan.description()})),
                Some(&token),
            )
            .await
            .and_then(|v| Order::parse(plan, &v));
        let mut account = self.state.lock().await;
        if account.epoch != epoch
            || account.saved.token != token
            || self.stopped.load(Ordering::Acquire)
        {
            return Err(Error("AHATYPE_ACCOUNT_CHANGED"));
        }
        account.busy = false;
        if account.order_generation != generation {
            self.publish(&mut account);
            return Err(Error("AHATYPE_ORDER_CHANGED"));
        }
        let outcome = match result {
            Ok(order) => {
                account.order = Some(order);
                account.notice = Some("orderCreated".into());
                Ok(())
            }
            Err(failure) => {
                self.payment_failure(&mut account, failure);
                Err(Error(failure.code()))
            }
        };
        self.publish(&mut account);
        let view = account.view();
        drop(account);
        if outcome.is_ok() {
            self.start_poll(epoch, generation);
        }
        outcome.map(|_| view)
    }
    fn payment_failure(&self, account: &mut Account, failure: Failure) {
        if failure == Failure::LoginRequired {
            account.busy = false;
            account.saved.token.clear();
            account.saved.profile = None;
            account.epoch += 1;
            account.order = None;
            account.order_generation += 1;
            let _ = self.save(&account.saved);
        }
        account.error = Some(failure.code().into());
    }
    async fn refresh_order(&self, expected: Option<(u64, u64)>, manual: bool) -> Result<bool> {
        let mut account = self.state.lock().await;
        if self.stopped.load(Ordering::Acquire) {
            return Ok(true);
        }
        if expected.is_some_and(|e| e != (account.epoch, account.order_generation)) {
            return Ok(true);
        }
        let Some(order) = account.order.clone() else {
            return if manual {
                Err(Error("AHATYPE_ORDER_NOT_FOUND"))
            } else {
                Ok(true)
            };
        };
        if account.busy {
            return if manual {
                Err(Error("AHATYPE_BUSY"))
            } else {
                Ok(false)
            };
        }
        if manual {
            account.busy = true;
            account.error = None;
            self.publish(&mut account);
        }
        let epoch = account.epoch;
        let generation = account.order_generation;
        let token = account.saved.token.clone();
        let revision = account.revision;
        drop(account);
        let result = self
            .fetch(&order.query_path(), None, Some(&token))
            .await
            .map(|v| order::status(&v));
        let profile = if matches!(result, Ok("paid")) {
            Some(
                tokio::time::timeout(
                    Duration::from_secs(3),
                    self.fetch("api/v1/auth/users/me", None, Some(&token)),
                )
                .await
                .unwrap_or(Err(Failure::Timeout)),
            )
        } else {
            None
        };
        let mut account = self.state.lock().await;
        if account.epoch != epoch
            || account.saved.token != token
            || self.stopped.load(Ordering::Acquire)
        {
            return if manual {
                Err(Error("AHATYPE_ACCOUNT_CHANGED"))
            } else {
                Ok(true)
            };
        }
        if manual {
            account.busy = false;
        }
        if account.order_generation != generation
            || account
                .order
                .as_ref()
                .is_none_or(|v| v.out_trade_no != order.out_trade_no)
        {
            if manual {
                self.publish(&mut account);
                return Err(Error("AHATYPE_ORDER_CHANGED"));
            }
            return Ok(true);
        }
        let done = match result {
            Err(failure) => {
                if manual || failure == Failure::LoginRequired {
                    self.payment_failure(&mut account, failure);
                    self.publish(&mut account);
                }
                return if manual {
                    Err(Error(failure.code()))
                } else {
                    Ok(failure == Failure::LoginRequired)
                };
            }
            Ok("paid") => {
                account.order = None;
                account.notice = Some("paymentPaid".into());
                account.error = None;
                match profile.unwrap() {
                    Ok(data) if account.revision == revision => {
                        let phone = account.saved.last_phone.clone();
                        account.saved.profile = Some(Profile::from_value(&data, &phone));
                        if self.save(&account.saved).is_err() {
                            account.error = Some("STORAGE_ERROR".into());
                        }
                    }
                    Ok(_) => account.notice = Some("paymentPaidRefreshNeeded".into()),
                    Err(failure) => {
                        account.notice = Some("paymentPaidRefreshNeeded".into());
                        self.payment_failure(&mut account, failure);
                    }
                }
                true
            }
            Ok("failed") => {
                let order = account.order.as_mut().unwrap();
                order.status = "failed".into();
                order.polling = false;
                account.notice = Some("paymentFailed".into());
                true
            }
            Ok(_) => {
                if manual {
                    account.notice = Some("paymentPending".into());
                }
                account.order.as_ref().is_some_and(|o| o.status == "failed")
            }
        };
        if manual || done {
            self.publish(&mut account);
        }
        Ok(done)
    }
    fn start_poll(self: &Arc<Self>, epoch: u64, generation: u64) {
        let weak = Arc::downgrade(self);
        let deadline = Instant::now() + Duration::from_secs(180);
        let mut slot = self.poll.lock().unwrap();
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        if let Some(old) = slot.take() {
            old.abort();
        }
        *slot = Some(tokio::spawn(async move {
            loop {
                let tick = Instant::now() + Duration::from_secs(2);
                tokio::time::sleep_until(tick.min(deadline)).await;
                let Some(service) = weak.upgrade() else {
                    return;
                };
                if Instant::now() >= deadline {
                    service.poll_expired(epoch, generation).await;
                    return;
                }
                match timeout_at(
                    deadline,
                    service.refresh_order(Some((epoch, generation)), false),
                )
                .await
                {
                    Ok(Ok(true)) => return,
                    Err(_) => {
                        service.poll_expired(epoch, generation).await;
                        return;
                    }
                    _ => {}
                }
            }
        }));
    }
    async fn poll_expired(&self, epoch: u64, generation: u64) {
        let mut account = self.state.lock().await;
        if self.stopped.load(Ordering::Acquire)
            || (account.epoch, account.order_generation) != (epoch, generation)
        {
            return;
        }
        if let Some(order) = &mut account.order {
            order.polling = false;
            account.notice = Some("paymentTimedOut".into());
            self.publish(&mut account);
        }
    }
}
