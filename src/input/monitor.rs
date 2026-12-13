use super::{InputMessage, InputState};
use crate::runtime::Runtime;
use std::{path::PathBuf, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt},
    process::Command,
};

/// The native adapter is bundled beside the Runtime, inherits its app identity,
/// and exits on stdin EOF. Dropping this task also kills the child.
pub async fn monitor(runtime: Arc<Runtime>, executable: PathBuf) {
    runtime
        .input_message(InputMessage::State(InputState {
            status: "starting".into(),
            permission: "unknown".into(),
            devices: vec![],
        }))
        .await;
    let result = async {
        let mut commands = runtime.input_commands().await;
        let mut child = Command::new(executable)
            .arg("--fn-journal")
            .arg(&runtime.fn_journal_path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let mut stdin = child.stdin.take().unwrap();
        loop {
            let command = commands.borrow_and_update().clone();
            stdin.write_all(format!("{}\n", serde_json::to_string(&command)?).as_bytes()).await?;
            stdin.flush().await?;
            let timeout = tokio::time::sleep(std::time::Duration::from_secs(3));
            tokio::pin!(timeout);
            let mut reported_timeout = false;
            loop {
                let line = tokio::select! {
                    changed = commands.changed() => { if changed.is_err() { return Ok(()); } break; },
                    line = lines.next_line() => line?,
                    _ = &mut timeout, if !reported_timeout => {
                        reported_timeout = true;
                        runtime.input_message(InputMessage::FnMapping(crate::voice::function::Status {
                            request_id: command.request_id.clone(), input_device_id: command.input_device_id.clone(), status: "timeout".into()
                        })).await;
                        continue;
                    },
                };
                let Some(line) = line else { return Ok(()); };

                if line.len() > 16_384 {
                    return Err(std::io::Error::other("Oversized input event"));
                }
                let message: InputMessage =
                    serde_json::from_str(&line).map_err(std::io::Error::other)?;
                runtime.input_message(message).await;
            }
        }
    }
    .await;
    if let Err(error) = result {
        eprintln!("Input monitor: {error}");
    }
    runtime
        .input_message(InputMessage::State(InputState {
            status: "error".into(),
            permission: "unknown".into(),
            devices: vec![],
        }))
        .await;
}
