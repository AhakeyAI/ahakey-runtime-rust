//! Parent-stdin and operating-system shutdown signals.
/// Continuous discovery must stay alive. An unexpected exit reaches the supervisor
/// instead of leaving a healthy IPC listener with device discovery stopped.
pub(super) async fn discovery_failed(task: &mut Option<tokio::task::JoinHandle<()>>) -> String {
    if let Some(handle) = task.as_mut() {
        let result = handle.await;
        *task = None;
        return match result {
            Ok(()) => "continuous Bluetooth discovery stopped unexpectedly".into(),
            Err(error) => error.to_string(),
        };
    }
    std::future::pending().await
}

pub(super) async fn parent_closed() {
    // A dedicated thread avoids keeping Tokio's blocking pool alive on SIGTERM
    // while the parent still owns the pipe's write end.
    let (closed, receiver) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut input = std::io::stdin().lock();
        let mut buffer = [0; 32];
        while let Ok(count) = input.read(&mut buffer) {
            if count == 0 {
                break;
            }
        }
        let _ = closed.send(());
    });
    let _ = receiver.await;
}
pub(super) async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! { result = tokio::signal::ctrl_c() => result, _ = terminate.recv() => Ok(()) }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}

#[cfg(test)]
mod tests {
    use super::discovery_failed;
    use std::time::Duration;

    #[tokio::test]
    async fn discovery_panic_is_reported_for_process_recovery() {
        let mut task = Some(tokio::spawn(async { panic!("discovery failed") }));
        let error = tokio::time::timeout(Duration::from_secs(1), discovery_failed(&mut task))
            .await
            .expect("discovery panic must not be swallowed");
        assert!(error.contains("panic"));
        assert!(task.is_none());
    }

    #[tokio::test]
    async fn unexpected_discovery_exit_is_reported_but_mock_mode_keeps_running() {
        let mut task = Some(tokio::spawn(async {}));
        let error = tokio::time::timeout(Duration::from_secs(1), discovery_failed(&mut task))
            .await
            .unwrap();
        assert!(error.contains("stopped unexpectedly"));
        assert!(task.is_none());
        assert!(
            tokio::time::timeout(Duration::from_millis(20), discovery_failed(&mut task))
                .await
                .is_err()
        );
    }
}
