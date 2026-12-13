use super::Runtime;
use crate::{
    cloud::{Request, View},
    error::{Error, Result},
};
use serde_json::json;

impl Runtime {
    pub(super) async fn watch_cloud(self: &std::sync::Arc<Self>) {
        let mut updates = self.cloud.subscribe();
        let weak = std::sync::Arc::downgrade(self);
        let worker = tokio::spawn(async move {
            while updates.changed().await.is_ok() {
                let Some(runtime) = weak.upgrade() else {
                    break;
                };
                if runtime.state.lock().await.stopping {
                    break;
                }
                let view = updates.borrow_and_update().clone();
                runtime.publish_cloud(view).await;
            }
        });
        self.workers.lock().await.push(worker);
    }
    pub async fn ahatype(&self) -> View {
        self.cloud.view().await
    }
    pub async fn publish_cloud(&self, view: View) {
        let mut state = self.state.lock().await;
        if state.stopping || view.revision <= state.ahatype.revision {
            return;
        }
        state.voice.cloud_enabled = view.enabled;
        state.ahatype = view;
        let view = json!(state.ahatype);
        state.emit("ahatype.changed", view);
    }
    pub async fn control_ahatype(&self, request: Request) -> Result<View> {
        if self.state.lock().await.stopping {
            return Err(Error("RUNTIME_STOPPING"));
        }
        let mut updates = self.cloud.subscribe();
        let future = self.cloud.control(request);
        tokio::pin!(future);
        loop {
            tokio::select! {
                result = &mut future => {
                    self.publish_cloud(self.cloud.view().await).await;
                    return result;
                }
                changed = updates.changed() => {
                    if changed.is_ok() { let view = updates.borrow_and_update().clone(); self.publish_cloud(view).await; }
                }
            }
        }
    }
}
