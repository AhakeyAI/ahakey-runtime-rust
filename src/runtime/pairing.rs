//! Keep the OS pairing address private. A CoreBluetooth UUID alone does not prove pairing.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Mutex,
};

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    paused: BTreeSet<String>,
    bindings: BTreeMap<String, String>,
}
#[derive(Default)]
struct State {
    saved: Saved,
    managed: BTreeSet<String>,
    #[cfg(any(target_os = "macos", test))]
    previous: Option<(BTreeSet<String>, BTreeSet<String>)>,
}
#[cfg(any(target_os = "macos", test))]
#[derive(Deserialize)]
struct Peer {
    address: String,
    name: String,
    connected: bool,
}
#[cfg(any(target_os = "macos", test))]
fn normalized(address: &str) -> String {
    address.trim().replace(':', "-").to_ascii_lowercase()
}
pub(crate) struct Directory {
    path: PathBuf,
    state: Mutex<State>,
}

impl Directory {
    pub(super) fn open(path: PathBuf) -> Self {
        let saved = std::fs::read(&path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        Self {
            path,
            state: Mutex::new(State {
                saved,
                ..State::default()
            }),
        }
    }
    fn save(&self, saved: &Saved) {
        if crate::storage::atomic_write(&self.path, &serde_json::to_vec(saved).unwrap()).is_err() {
            eprintln!("Cannot persist Bluetooth pairing state");
        }
    }
    pub(super) fn pause(&self, id: &str) {
        let mut state = self.state.lock().unwrap();
        if state.saved.paused.insert(id.into()) {
            self.save(&state.saved);
        }
    }
    pub(super) fn verified(&self, id: &str) {
        let mut state = self.state.lock().unwrap();
        if state.saved.paused.remove(id) {
            self.save(&state.saved);
        }
    }
    pub(crate) fn scan(
        &self,
        devices: Option<&[(String, String)]>,
        discovered: &[crate::ahakey::device::AhaKey],
    ) {
        #[cfg(target_os = "macos")]
        {
            self.state
                .lock()
                .unwrap()
                .managed
                .extend(discovered.iter().map(|device| device.device_id.clone()));
            if let Some(devices) = devices {
                self.observe(devices, mac::peers());
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (devices, discovered);
    }
    pub(super) fn allows_auto(&self, id: &str) -> bool {
        let state = self.state.lock().unwrap();
        if state.saved.paused.contains(id) {
            return false;
        }
        if !state.managed.contains(id) {
            return true;
        }
        if !state.saved.bindings.contains_key(id) {
            return false;
        }
        drop(state);
        #[cfg(target_os = "macos")]
        {
            self.allowed(id, mac::peers().as_deref())
        }
        #[cfg(not(target_os = "macos"))]
        {
            true
        }
    }
    #[cfg(any(target_os = "macos", test))]
    fn allowed(&self, id: &str, peers: Option<&[Peer]>) -> bool {
        let Some(peers) = peers else {
            return false;
        };
        let mut state = self.state.lock().unwrap();
        if state.saved.paused.contains(id) {
            return false;
        }
        let Some(address) = state.saved.bindings.get(id) else {
            return false;
        };
        if peers.iter().any(|p| normalized(&p.address) == *address) {
            return true;
        }
        state.saved.paused.insert(id.into());
        self.save(&state.saved);
        false
    }
    // Compare two complete service snapshots. Do not infer from discovery order or
    // from a single unrelated connected device. A cold start needs a unique name on both sides.
    #[cfg(any(target_os = "macos", test))]
    fn observe(&self, devices: &[(String, String)], peers: Option<Vec<Peer>>) {
        let mut state = self.state.lock().unwrap();
        let Some(peers) = peers else {
            // Keep the last complete snapshot. An unavailable directory is not a cold start.
            return;
        };
        let ids: BTreeSet<_> = devices.iter().map(|(id, _)| id.clone()).collect();
        let addresses: BTreeSet<_> = peers
            .iter()
            .filter(|p| p.connected)
            .map(|p| normalized(&p.address))
            .collect();
        let previous = state.previous.replace((ids, addresses));
        // A new pairing may reuse a CoreBluetooth UUID with a different address.
        // Retire the old proof, but only a successful manual connection clears the pause.
        let paired: BTreeSet<_> = peers.iter().map(|p| normalized(&p.address)).collect();
        let Saved { paused, bindings } = &mut state.saved;
        let before = bindings.len();
        bindings.retain(|id, addr| {
            if paired.contains(addr) {
                return true;
            }
            paused.insert(id.clone());
            false
        });
        let mut changed = before != bindings.len();
        for (id, name) in devices {
            if state.saved.bindings.contains_key(id) || name.is_empty() {
                continue;
            }
            // Require a new address even on later scans of the same UUID. A re-pair can
            // retain the service UUID, so still count all unbound names in that case.
            let fresh = previous.as_ref().filter(|(ids, _)| !ids.contains(id));
            let unbound = |other: &str| !state.saved.bindings.contains_key(other);
            let same = devices
                .iter()
                .filter(|(other, n)| {
                    n.eq_ignore_ascii_case(name)
                        && unbound(other)
                        && fresh.is_none_or(|(ids, _)| !ids.contains(other))
                })
                .count();
            if same != 1 {
                continue;
            }
            let mut candidates = peers
                .iter()
                .filter(|p| p.connected && p.name.eq_ignore_ascii_case(name))
                .map(|p| normalized(&p.address))
                .filter(|addr| !state.saved.bindings.values().any(|a| a == addr))
                .filter(|addr| previous.as_ref().is_none_or(|(_, old)| !old.contains(addr)));
            let Some(addr) = candidates.next() else {
                continue;
            };
            if candidates.next().is_some() {
                continue;
            }
            state.saved.bindings.insert(id.clone(), addr);
            changed = true;
        }
        if changed {
            self.save(&state.saved);
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod mac {
    use super::Peer;
    use std::ffi::{CStr, CString, c_char};
    unsafe extern "C" {
        fn ahakey_paired_devices() -> *mut c_char;
        fn ahakey_pairing_removed(message: *const c_char) -> bool;
    }
    pub(super) fn peers() -> Option<Vec<Peer>> {
        // Pairing.m returns a strdup buffer or NULL. No Objective-C references escape.
        unsafe {
            let json = ahakey_paired_devices();
            if json.is_null() {
                return None;
            }
            let peers = serde_json::from_slice(CStr::from_ptr(json).to_bytes()).ok();
            libc::free(json.cast());
            peers
        }
    }
    pub(crate) fn pairing_lost(error: &btleplug::Error) -> bool {
        if let btleplug::Error::RuntimeError(text) = error
            && let Ok(message) = CString::new(text.as_str())
        {
            // The C string is borrowed only for the duration of this call.
            return unsafe { ahakey_pairing_removed(message.as_ptr()) };
        }
        false
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_pairing_loss_does_not_match_generic_disconnects() {
        let lost =
            |message: &str| mac::pairing_lost(&btleplug::Error::RuntimeError(message.into()));
        assert!(lost("Peer removed pairing information."));
        assert!(!lost("Connection failed"));
        assert!(!lost("The peripheral disconnected."));
    }

    #[test]
    fn binding_requires_unique_evidence_and_forgetting_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pairing.json");
        let db = Directory::open(path.clone());
        let system = |raw: &[(&str, &str, bool)]| {
            raw.iter()
                .map(|(address, name, connected)| Peer {
                    address: address.to_string(),
                    name: name.to_string(),
                    connected: *connected,
                })
                .collect::<Vec<_>>()
        };
        let mouse = ("01:00", "Mouse", true);
        let a = ("aa:01", "AhaKey X1", true);
        let b = ("aa:02", "AhaKey X1", true);
        let c = ("aa:03", "AhaKey X1", true);
        // Repeating the same snapshot cannot turn an unrelated old address into evidence.
        let stale = Directory::open(dir.path().join("stale.json"));
        stale.observe(&[], Some(system(&[mouse, a])));
        for _ in 0..2 {
            stale.observe(
                &[("new".into(), "AhaKey X1".into())],
                Some(system(&[mouse, a])),
            );
            assert!(!stale.allowed("new", Some(&system(&[a]))));
            stale.observe(&[], None);
        }
        stale.observe(
            &[("new".into(), "AhaKey X1".into())],
            Some(system(&[mouse, a, b])),
        );
        assert!(stale.allowed("new", Some(&system(&[b]))));
        let duplicate = Directory::open(dir.path().join("duplicate.json"));
        duplicate.observe(
            &[
                ("x".into(), "AhaKey X1".into()),
                ("y".into(), "AhaKey X1".into()),
            ],
            Some(system(&[mouse, a, b])),
        );
        assert!(!duplicate.allowed("x", Some(&system(&[a, b]))));
        assert!(!duplicate.allowed("y", Some(&system(&[a, b]))));
        db.observe(&[], Some(system(&[mouse, a])));
        db.observe(
            &[("b".into(), "AhaKey X1".into())],
            Some(system(&[mouse, a, b])),
        );
        assert!(db.allowed("b", Some(&system(&[mouse, ("AA-02", "AhaKey X1", false)]))));
        assert!(!db.allowed("b", None));
        db.observe(
            &[
                ("b".into(), "AhaKey X1".into()),
                ("ambiguous".into(), "AhaKey X1".into()),
            ],
            Some(system(&[mouse, a, b, c, ("aa:04", "AhaKey X1", true)])),
        );
        assert!(!db.allowed("ambiguous", Some(&system(&[mouse, a, b, c]))));
        assert!(!db.allowed("b", Some(&system(&[mouse, a, c]))));
        let db = Directory::open(path);
        assert!(!db.allowed("b", Some(&system(&[mouse, a, b]))));
        db.observe(
            &[("b".into(), "AhaKey X1".into())],
            Some(system(&[mouse, c])),
        );
        assert!(!db.allowed("b", Some(&system(&[mouse, c]))));
        db.verified("b");
        assert!(db.allowed("b", Some(&system(&[mouse, c]))));
    }
}
