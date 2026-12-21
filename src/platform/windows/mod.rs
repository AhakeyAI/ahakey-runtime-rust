//! Windows preview uses the native btleplug backend. Studio owns the Runtime stdin pipe.
use crate::runtime::Runtime;
use std::{path::PathBuf, sync::Arc};
use tokio::task::JoinHandle;

pub(crate) fn runtime_directory() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("AhaKey/runtime"))
}

pub fn quote_hook_path(value: &str) -> String {
    format!("\"{value}\"")
}

pub fn start_native(
    _runtime: Arc<Runtime>,
    input_monitor: bool,
) -> std::io::Result<Vec<JoinHandle<()>>> {
    if input_monitor {
        eprintln!("Input monitoring is unavailable on Windows.");
    }
    Ok(Vec::new())
}

#[test]
fn hook_paths_preserve_spaces() {
    assert_eq!(
        quote_hook_path(r"C:\AhaKey Studio\ahakey-hook.exe"),
        r#""C:\AhaKey Studio\ahakey-hook.exe""#
    );
}
