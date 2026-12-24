//! An X1 already connected as a Windows HID keyboard can be silent over the air.
//! Read the system's BLE endpoint name and address together, without opening
//! GATT sessions on unrelated devices or relying on cached service discovery.
use crate::ahakey::x1::is_keyboard_name;
use btleplug::{
    api::{BDAddr, Central, ScanFilter},
    platform::{Adapter, Peripheral},
};
use std::time::Duration;
use windows::{
    Devices::{
        Bluetooth::{BluetoothConnectionStatus, BluetoothLEDevice},
        Enumeration::{DeviceInformation, DeviceInformationKind},
    },
    Foundation::IPropertyValue,
    core::{HSTRING, Interface},
};
use windows_collections::IIterable;

pub(crate) fn scan_filter() -> ScanFilter {
    // X1 advertises a name, HID and battery. 7340 is verified after connecting.
    ScanFilter::default()
}

fn keyboard(name: String, address: &str) -> Option<(BDAddr, String)> {
    if !is_keyboard_name(&name) || !address.is_ascii() {
        return None;
    }
    let addr = address.trim().replace('-', ":").parse::<BDAddr>().ok()?;
    (addr != BDAddr::default()).then_some((addr, name))
}

async fn endpoints() -> windows::core::Result<Vec<(BDAddr, String)>> {
    let selector = BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(
        BluetoothConnectionStatus::Connected,
    )?;
    let address = HSTRING::from("System.Devices.Aep.DeviceAddress");
    let operation = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(
        &selector,
        &IIterable::<HSTRING>::from(vec![address.clone()]),
        DeviceInformationKind::AssociationEndpoint,
    )?;
    let devices = operation.await?;
    Ok(devices
        .into_iter()
        .filter_map(|info| {
            let name = info.Name().ok()?.to_string();
            let value = info.Properties().ok()?.Lookup(&address).ok()?;
            let addr = value.cast::<IPropertyValue>().ok()?.GetString().ok()?;
            keyboard(name, &addr.to_string())
        })
        .collect())
}

pub(crate) async fn connected(
    adapter: &Adapter,
) -> btleplug::Result<Vec<(Peripheral, Option<String>)>> {
    // Leave time for the active scan results even if the Windows directory stalls.
    let limit = Duration::from_secs(3);
    let devices = tokio::time::timeout(limit, endpoints())
        .await
        .map_err(|_| btleplug::Error::TimedOut(limit))??;
    // Do not race add_peripheral with the watcher's insertion of the same address.
    // The outer cleanup also stops the watcher on timeout or cancellation.
    if !devices.is_empty() {
        let _ = adapter.stop_scan().await;
    }
    let mut found = Vec::new();
    for (address, name) in devices {
        if let Ok(peripheral) = adapter.add_peripheral(&address.into()).await {
            found.push((peripheral, Some(name)));
        }
    }
    Ok(found)
}

#[test]
fn invalid_or_unrelated_endpoint_does_not_hide_a_connected_keyboard() {
    let endpoints = [
        ("Other Keyboard", "ab:cd:ef:12:34:56"),
        ("AhaKey old", "invalid"),
        ("AhaKey", "00:00:00:00:00:00"),
        ("AhaKey 12AB", "01:2a:03:04:05:06"),
        ("Vibe Code X1", "01-2A-03-04-05-07"),
    ];
    let ids = endpoints
        .into_iter()
        .filter_map(|(name, addr)| keyboard(name.into(), addr))
        .map(|(addr, _)| addr.to_string())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["01:2A:03:04:05:06", "01:2A:03:04:05:07"]);
}
