//! Device reservations for observations. Only a live inspector owns a reply-bound read.
use super::{
    Runtime,
    state::{Entry, Job},
};
use crate::{
    ahakey::hardware::Hardware,
    error::{Error, Result},
};
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

pub(super) struct ActiveRead {
    id: Uuid,
    signal: watch::Sender<bool>,
    receiver: watch::Receiver<bool>,
}
impl ActiveRead {
    pub(super) fn new(id: Uuid) -> Self {
        let (signal, receiver) = watch::channel(false);
        Self {
            id,
            signal,
            receiver,
        }
    }
    pub(super) fn cancelled(&self) -> bool {
        *self.signal.borrow()
    }
    pub(super) fn cancel(&self) {
        self.signal.send_replace(true);
    }
}

pub(super) struct ReadGuard {
    signal: Option<watch::Receiver<bool>>,
    cooperative: bool,
}
impl ReadGuard {
    pub(super) fn cancelled(&self) -> bool {
        self.signal.as_ref().is_some_and(|s| *s.borrow())
    }
    pub(super) async fn run<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        let Some(mut signal) = self.signal.clone() else {
            return work.await;
        };
        if *signal.borrow() {
            return Err(Error("READ_CANCELLED"));
        }
        if self.cooperative {
            return work.await;
        }
        tokio::select! {
            biased;
            _=signal.changed()=>Err(Error("READ_CANCELLED")),
            result=work=>result,
        }
    }
}

impl Entry {
    pub(super) fn release_read(&mut self, hardware: &mut dyn Hardware) {
        hardware.set_read_cancellation(None);
        self.busy = false;
        self.active_read = None;
    }
}

impl Runtime {
    pub async fn cancel_read(&self, id: &str, request_id: &str) -> Result<bool> {
        let request_id = Uuid::parse_str(request_id).ok();
        let done = {
            let state = self.state.lock().await;
            let entry = state.devices.get(id).ok_or(Error("DEVICE_NOT_FOUND"))?;
            let Some(read) = entry
                .active_read
                .as_ref()
                .filter(|read| Some(read.id) == request_id)
            else {
                return Ok(false);
            };
            read.cancel();
            read.signal.clone()
        };
        // Last receiver is dropped only after the worker relinquishes the reservation.
        done.closed().await;
        Ok(true)
    }
    pub(super) async fn start_read(&self, id: &str, hw: &mut dyn Hardware) -> ReadGuard {
        let signal = self.state.lock().await.devices[id]
            .active_read
            .as_ref()
            .map(|read| read.receiver.clone());
        let cooperative = signal.is_some() && hw.set_read_cancellation(signal.clone());
        ReadGuard {
            signal,
            cooperative,
        }
    }
    pub(super) async fn finish_read(&self, id: &str, hw: &mut dyn Hardware) {
        let mut state = self.state.lock().await;
        state.devices.get_mut(id).unwrap().release_read(hw);
    }
}

/// An inspector waits for a single reply. Dropping the wait (socket closed or
/// deadline elapsed) signals exactly this reservation, even if a later caller
/// reuses the same read ID. Durable operations and configuration reads outlive
/// their admitting call and never create this guard.
pub(super) struct PendingReply<T> {
    receiver: oneshot::Receiver<Result<T>>,
    cancel: Option<watch::Sender<bool>>,
}

impl<T> PendingReply<T> {
    pub(super) async fn receive(mut self) -> Result<T> {
        let result = (&mut self.receiver).await;
        self.cancel = None;
        result.map_err(|_| Error("DEVICE_DISCONNECTED"))?
    }
}

impl<T> Drop for PendingReply<T> {
    fn drop(&mut self) {
        if let Some(signal) = &self.cancel {
            signal.send_replace(true);
        }
    }
}

impl Entry {
    pub(super) fn submit_request<T>(
        &mut self,
        read_id: Option<Uuid>,
        job: impl FnOnce(oneshot::Sender<Result<T>>) -> Job,
    ) -> Result<PendingReply<T>> {
        if self.busy {
            return Err(Error("BUSY"));
        }
        let (sender, receiver) = oneshot::channel();
        self.sender
            .try_send(job(sender))
            .map_err(|_| Error("BUSY"))?;
        self.busy = true;
        self.active_read = read_id.map(ActiveRead::new);
        Ok(PendingReply {
            receiver,
            cancel: self.active_read.as_ref().map(|read| read.signal.clone()),
        })
    }
}

impl Runtime {
    pub(super) async fn inspect<T>(
        &self,
        id: &str,
        read_id: Option<Uuid>,
        job: impl FnOnce(oneshot::Sender<Result<T>>) -> Job,
    ) -> Result<PendingReply<T>> {
        let mut state = self.state.lock().await;
        if state.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        let entry = state.devices.get_mut(id).ok_or(Error("DEVICE_NOT_FOUND"))?;
        if entry.device.connection_state != "ready" || !entry.desired_connected {
            return Err(Error("DEVICE_NOT_READY"));
        }
        entry.submit_request(read_id, job)
    }
}
