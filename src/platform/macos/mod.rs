pub(crate) mod bluetooth;
mod hooks;
use crate::runtime::Runtime;
pub use hooks::parent_host;
use std::{path::PathBuf, sync::Arc};
use tokio::task::JoinHandle;

pub(crate) fn runtime_directory() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support/AhaKey/runtime"),
    )
}

/// Only the macOS distribution contains these signed helper processes.
pub fn start_native(
    runtime: Arc<Runtime>,
    input_monitor: bool,
) -> std::io::Result<Vec<JoinHandle<()>>> {
    let exe = std::env::current_exe()?;
    let speech = exe
        .with_file_name("AhaKey Speech.app")
        .join("Contents/MacOS/ahakey-speech");
    let mut tasks = Vec::new();
    if speech.is_file() {
        tasks.push(tokio::spawn(crate::voice::native::run(
            runtime.clone(),
            speech,
        )));
    }
    if input_monitor {
        tasks.push(tokio::spawn(crate::input::monitor(
            runtime,
            exe.with_file_name("ahakey-input-monitor"),
        )));
    }
    Ok(tasks)
}
