//! Numeric, local-only identity for matching a hook to a foreground terminal.
//! It has no effect on routing a key press or on an authorization decision.
use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Terminal {
    pub device: u32,
    pub process_group: i32,
    pub leader_started_seconds: u64,
    pub leader_started_microseconds: u64,
}

#[cfg(target_os = "macos")]
fn process(pid: i32) -> Option<libc::proc_bsdinfo> {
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
    (info.pbi_uid == unsafe { libc::geteuid() } && info.pbi_flags & 4 == 0).then_some(info)
}
impl Terminal {
    #[cfg(target_os = "macos")]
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
        #[cfg(target_os = "macos")]
        {
            let info = process(std::process::id() as i32)?;
            if info.pbi_flags & 0x40 == 0 {
                return None;
            } // PROC_FLAG_CTTY
            Self::capture(info.e_tdev, info.pbi_pgid.try_into().ok()?)
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }
    pub fn alive(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            Self::capture(self.device, self.process_group) == Some(*self)
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }
}
