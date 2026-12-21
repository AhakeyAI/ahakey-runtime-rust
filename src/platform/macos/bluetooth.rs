use crate::{
    ahakey::information::Signal,
    error::{Error, Result},
    runtime::pairing::Peer,
};
use btleplug::{
    api::{Central, Peripheral as _, RetrievePeripheralsOptions},
    platform::{Adapter, Peripheral},
};
use std::{
    ffi::{CStr, CString, c_char},
    time::Duration,
};

pub(crate) const VERIFY_PAIRING: bool = true;

pub(crate) async fn prepare_connection(
    adapter: &Adapter,
    peripheral: &mut Peripheral,
) -> Result<()> {
    // CoreBluetooth removes the internal peripheral on disconnect. Keeping
    // a Rust Peripheral clone alive does not keep that registration alive.
    // Reacquire by stable ID before connecting, including after timeouts.
    let id = peripheral.id();
    let peripherals = adapter
        .retrieve_peripherals(RetrievePeripheralsOptions {
            identifiers: Some(vec![id.clone()]),
            services: None,
        })
        .await
        .map_err(|error| {
            eprintln!("X1 BLE retrieve_peripherals: {error}");
            Error("DEVICE_NOT_READY")
        })?;
    *peripheral = peripherals
        .into_iter()
        .find(|p| p.id() == id)
        .ok_or(Error("DEVICE_NOT_READY"))?;

    Ok(())
}

// A cached scan RSSI is not evidence of the current connection's signal.
pub(crate) async fn signal(peripheral: &Peripheral) -> Option<Signal> {
    let dbm = tokio::time::timeout(Duration::from_millis(500), peripheral.read_rssi())
        .await
        .ok()?
        .ok()?;
    Signal::observed(dbm)
}

unsafe extern "C" {
    fn ahakey_paired_devices() -> *mut c_char;
    fn ahakey_pairing_removed(message: *const c_char) -> bool;
}
pub(crate) fn peers() -> Option<Vec<Peer>> {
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

#[test]
fn macos_pairing_loss_does_not_match_generic_disconnects() {
    let lost = |message: &str| pairing_lost(&btleplug::Error::RuntimeError(message.into()));
    assert!(lost("Peer removed pairing information."));
    assert!(!lost("Connection failed"));
    assert!(!lost("The peripheral disconnected."));
}
