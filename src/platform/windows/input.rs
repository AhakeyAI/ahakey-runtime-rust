//! Per-device Raw Input. Forward only unmodified F18 transitions on AhaKey keyboards.
use crate::{
    input::{InputDevice, InputMessage, InputState, KeyEvent},
    runtime::Runtime,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ptr::{null, null_mut},
    sync::Arc,
    time::Instant,
};
use tokio::sync::mpsc;
use windows_sys::Win32::{
    Devices::HumanInterfaceDevice::{HIDD_ATTRIBUTES, HidD_GetAttributes, HidD_GetProductString},
    Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
    UI::{
        Input::{KeyboardAndMouse::*, *},
        WindowsAndMessaging::*,
    },
};

type Devices = HashMap<HANDLE, InputDevice>;
const VENDOR: u16 = 2007;

pub(super) async fn run(runtime: Arc<Runtime>) {
    let (sender, mut events) = mpsc::channel(64);
    std::thread::spawn(move || listen(sender));
    while let Some(event) = events.recv().await {
        runtime.input_message(event).await;
    }
    runtime
        .input_message(InputMessage::State(InputState {
            status: "unavailable".into(),
            ..Default::default()
        }))
        .await;
}

fn vendor_path(path: &str) -> bool {
    // Bluetooth HID embeds a vendor ID source (Bluetooth SIG or USB-IF).
    ["vid_07d7", "vid&000107d7", "vid&000207d7"]
        .iter()
        .any(|vid| {
            path.split_once(vid).is_some_and(|(before, after)| {
                (before.is_empty() || before.ends_with(['#', '&', '_']))
                    && (after.is_empty() || after.starts_with(['#', '&', '_']))
            })
        })
}

fn identify(handle: HANDLE) -> Option<InputDevice> {
    let mut len = 0;
    // RIDI_DEVICENAME reports UTF-16 code units, including room for the terminator.
    let path = unsafe {
        GetRawInputDeviceInfoW(handle, RIDI_DEVICENAME, null_mut(), &mut len);
        if len == 0 || len > 32768 {
            return None;
        }
        let mut path = vec![0u16; len as usize + 1];
        if GetRawInputDeviceInfoW(handle, RIDI_DEVICENAME, path.as_mut_ptr().cast(), &mut len)
            == u32::MAX
        {
            return None;
        }
        path
    };
    let key = String::from_utf16_lossy(&path)
        .trim_end_matches('\0')
        .to_ascii_lowercase();
    let mut vendor = vendor_path(&key);
    let mut product = String::new();
    // Metadata-only access. Some keyboard collections cannot be opened even for metadata.
    unsafe {
        let file = CreateFileW(
            path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        );
        if file != INVALID_HANDLE_VALUE {
            let mut attributes = HIDD_ATTRIBUTES {
                Size: size_of::<HIDD_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            if HidD_GetAttributes(file, &mut attributes) {
                vendor = attributes.VendorID == VENDOR;
            }
            let mut buffer = [0u16; 256];
            if vendor
                && HidD_GetProductString(
                    file,
                    buffer.as_mut_ptr().cast(),
                    size_of_val(&buffer) as u32,
                )
            {
                product = String::from_utf16_lossy(&buffer)
                    .trim_end_matches('\0')
                    .trim()
                    .to_owned();
            }
            CloseHandle(file);
        }
    }
    if !vendor {
        return None;
    }
    if product.is_empty() {
        product = "AhaKey".into();
    }
    let lower = product.to_ascii_lowercase();
    if !lower.starts_with("ahakey") && !lower.starts_with("vibe code") {
        return None;
    }
    let digest = format!("{:x}", Sha256::digest(key));
    Some(InputDevice {
        input_device_id: format!("win-{}", &digest[..16]),
        stable_id: Some(digest),
        name: product,
        pressed_usages: vec![],
    })
}

fn enumerate(devices: &mut Devices, sender: &mpsc::Sender<InputMessage>) {
    let size = size_of::<RAWINPUTDEVICELIST>() as u32;
    let mut count = 0;
    // A new device can arrive between the size query and the second call.
    let mut list = Vec::new();
    for _ in 0..3 {
        if unsafe { GetRawInputDeviceList(null_mut(), &mut count, size) } == u32::MAX {
            return;
        }
        list.resize(count as usize + 1, RAWINPUTDEVICELIST::default());
        count = list.len() as u32;
        let n = unsafe { GetRawInputDeviceList(list.as_mut_ptr(), &mut count, size) };
        if n == u32::MAX {
            continue;
        }
        list.truncate(n as usize);
        let mut next = Devices::new();
        for item in list.iter().filter(|d| d.dwType == RIM_TYPEKEYBOARD) {
            if let Some(device) = devices
                .remove(&item.hDevice)
                .or_else(|| identify(item.hDevice))
            {
                next.insert(item.hDevice, device);
            }
        }
        *devices = next;
        let mut entries: Vec<_> = devices.values().cloned().collect();
        entries.sort_by(|a, b| a.input_device_id.cmp(&b.input_device_id));
        let _ = sender.blocking_send(InputMessage::State(InputState {
            status: if entries.is_empty() {
                "deviceUnavailable"
            } else {
                "listening"
            }
            .into(),
            permission: "granted".into(),
            devices: entries,
        }));
        break;
    }
}

fn key_event(devices: &mut Devices, raw: &RAWINPUT, start: Instant) -> Option<InputMessage> {
    if raw.header.dwType != RIM_TYPEKEYBOARD {
        return None;
    }
    let device = devices.get_mut(&raw.header.hDevice)?;
    // Header type selects the keyboard field of the RAWINPUT union.
    let key = unsafe { raw.data.keyboard };
    if key.VKey != VK_F18 {
        return None;
    }
    let pressed = u32::from(key.Flags) & RI_KEY_BREAK == 0;
    if pressed == device.pressed_usages.contains(&109) {
        return None;
    }
    if pressed {
        if [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
            .into_iter()
            .any(|vk| unsafe { GetAsyncKeyState(vk.into()) < 0 })
        {
            return None;
        }
        device.pressed_usages.push(109);
    } else {
        device.pressed_usages.clear();
    }
    Some(InputMessage::Key(KeyEvent {
        input_device_id: device.input_device_id.clone(),
        name: device.name.clone(),
        usage: 109,
        pressed,
        timestamp_ms: start.elapsed().as_millis().to_string(),
        held_ms: None,
    }))
}

fn listen(sender: mpsc::Sender<InputMessage>) {
    // Create, pump and destroy the message-only window on the same OS thread.
    unsafe {
        let window = CreateWindowExW(
            0,
            windows_sys::core::w!("STATIC"),
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            null_mut(),
            null(),
        );
        if window.is_null() {
            return;
        }
        let mut keyboard = RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 6,
            dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
            hwndTarget: window,
        };
        let size = size_of::<RAWINPUTDEVICE>() as u32;
        // A timer wakes the thread on shutdown even when the keyboard is idle.
        if SetTimer(window, 1, 500, None) == 0 || RegisterRawInputDevices(&keyboard, 1, size) == 0 {
            DestroyWindow(window);
            return;
        }
        let start = Instant::now();
        let mut devices = Devices::new();
        enumerate(&mut devices, &sender);
        let mut msg = MSG::default();
        while !sender.is_closed() && GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            match msg.message {
                WM_INPUT_DEVICE_CHANGE => enumerate(&mut devices, &sender),
                WM_INPUT => {
                    let mut raw = RAWINPUT::default();
                    let mut bytes = size_of::<RAWINPUT>() as u32;
                    if GetRawInputData(
                        msg.lParam as HRAWINPUT,
                        RID_INPUT,
                        (&raw mut raw).cast(),
                        &mut bytes,
                        size_of::<RAWINPUTHEADER>() as u32,
                    ) != u32::MAX
                        && let Some(event) = key_event(&mut devices, &raw, start)
                    {
                        let _ = sender.blocking_send(event);
                    }
                }
                _ => {}
            }
            DispatchMessageW(&msg);
        }
        keyboard.dwFlags = RIDEV_REMOVE;
        keyboard.hwndTarget = null_mut();
        RegisterRawInputDevices(&keyboard, 1, size);
        DestroyWindow(window);
    }
}

#[test]
fn matches_usb_and_bluetooth_identifiers() {
    assert!(vendor_path("hid#vid_07d7&pid_1234"));
    assert!(vendor_path("hid#{1812}_vid&000207d7_pid&0011"));
    assert!(!vendor_path("hid#vid_07d70&pid_1234"));
    assert!(!vendor_path("hid#vid_1234&pid_07d7"));
    assert!(!vendor_path("hid#vid_07d70&pid_07d7"));
}
