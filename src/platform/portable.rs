//! Standard btleplug connection and no native terminal tracking.
use crate::hooks::{ExecutionHost, Terminal};
pub fn parent_host() -> Option<ExecutionHost> {
    None
}
impl Terminal {
    pub fn current() -> Option<Self> {
        None
    }
    pub fn alive(&self) -> bool {
        false
    }
}

pub(crate) mod bluetooth {
    use crate::{ahakey::information::Signal, error::Result, runtime::pairing::Peer};
    use btleplug::platform::{Adapter, Peripheral};
    pub(crate) const VERIFY_PAIRING: bool = false;
    pub(crate) fn peers() -> Option<Vec<Peer>> {
        None
    }
    pub(crate) fn pairing_lost(_: &btleplug::Error) -> bool {
        false
    }
    pub(crate) async fn prepare_connection(_: &Adapter, _: &mut Peripheral) -> Result<()> {
        Ok(())
    }
    pub(crate) async fn signal(_: &Peripheral) -> Option<Signal> {
        None
    }
}

#[cfg(not(windows))]
pub(crate) fn runtime_directory() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
    Some(dir.join("ahakey"))
}
#[cfg(not(windows))]
pub fn start_native(
    runtime: std::sync::Arc<crate::runtime::Runtime>,
    input_monitor: bool,
) -> std::io::Result<Vec<tokio::task::JoinHandle<()>>> {
    let mut tasks = Vec::new();
    if input_monitor {
        let helper = std::env::current_exe()?.with_file_name("ahakey-input-monitor");
        tasks.push(tokio::spawn(crate::input::monitor(runtime, helper)));
    }
    Ok(tasks)
}
