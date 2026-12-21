//! Read only local same-user processes. Pass identities, never paths, to Runtime.
use crate::hooks::{ExecutionHost, Terminal};
fn user_process(pid: i32) -> Option<libc::proc_bsdinfo> {
    if pid <= 1 {
        return None;
    }
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // proc_pidinfo must fill the entire fixed-size kernel record before it is read.
    if unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    } != size
    {
        return None;
    }
    let info = unsafe { info.assume_init() };
    (info.pbi_uid == unsafe { libc::geteuid() }).then_some(info)
}

fn process(pid: i32) -> Option<libc::proc_bsdinfo> {
    user_process(pid).filter(|info| info.pbi_flags & 4 == 0)
}

impl Terminal {
    fn capture(device: u32, process_group: i32) -> Option<Self> {
        let leader = process(process_group)?;
        if device == u32::MAX
            || leader.e_tdev != device
            || leader.pbi_pgid != process_group as u32
            || leader.pbi_start_tvsec == 0
        {
            return None;
        }
        Some(Self {
            device,
            process_group,
            leader_started_seconds: leader.pbi_start_tvsec,
            leader_started_microseconds: leader.pbi_start_tvusec,
        })
    }
    pub fn current() -> Option<Self> {
        let info = process(std::process::id() as i32)?;
        if info.pbi_flags & 0x40 == 0 {
            return None;
        } // PROC_FLAG_CTTY
        Self::capture(info.e_tdev, info.pbi_pgid.try_into().ok()?)
    }
    pub fn alive(&self) -> bool {
        Self::capture(self.device, self.process_group) == Some(*self)
    }
}

fn bundle_host(path: &str) -> Option<ExecutionHost> {
    for part in path.rsplit('/') {
        match part.to_ascii_lowercase().as_str() {
            "orca.app" => return Some(ExecutionHost::Orca),
            "t3 code.app" | "t3code.app" => return Some(ExecutionHost::T3Code),
            "lobehub.app" | "lobe hub.app" => return Some(ExecutionHost::LobeHub),
            _ => {}
        }
    }
    None
}
pub fn parent_host() -> Option<ExecutionHost> {
    // The process records are fixed-size C structs. Do not inspect another user's path.
    let mut pid = unsafe { libc::getppid() };
    for _ in 0..24 {
        let info = user_process(pid)?;
        let mut path = [0u8; 4096];
        let count = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
        if count > 0
            && let Some(bytes) = path.get(..count as usize)
            && let Some(host) = bundle_host(&String::from_utf8_lossy(bytes))
        {
            return Some(host);
        }
        pid = info.pbi_ppid as i32;
    }
    None
}
#[test]
fn launcher_uses_complete_bundle_names_only() {
    assert_eq!(
        bundle_host("/Applications/T3 Code.app/Contents/MacOS/T3"),
        Some(ExecutionHost::T3Code)
    );
    assert_eq!(
        bundle_host("/Applications/LobeHub.app/Contents/Plugin.app/program"),
        Some(ExecutionHost::LobeHub)
    );
    assert_eq!(bundle_host("/Applications/OtherOrca.app/program"), None);
    assert_eq!(
        serde_json::to_value(ExecutionHost::T3Code).unwrap(),
        "t3Code"
    );
}
