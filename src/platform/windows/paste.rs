//! A single-use paste destination, captured for a physical voice gesture.
//! Keep UI Automation objects on one MTA thread, away from the audio and Tokio loops.
use crate::runtime::Runtime;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::sync::oneshot;
use windows::Win32::{
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
    UI::Accessibility::{
        CUIAutomation8, IUIAutomation2, IUIAutomationElement, IUIAutomationValuePattern,
        UIA_ComboBoxControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
        UIA_ValuePatternId,
    },
};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{
        Controls::{EM_GETPASSWORDCHAR, EM_REPLACESEL},
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::*,
    },
};

const CHANGED: &str = "targetChanged";
const FAILED: &str = "insertFailed";
const SECURE: &str = "secureField";
type Checked<T> = Result<T, &'static str>;

pub(super) struct Target {
    id: String,
    commit: oneshot::Sender<()>,
}

impl Target {
    pub fn begin(runtime: &Arc<Runtime>, id: &str) -> Option<Self> {
        let focus = Focus::current().ok()?;
        let (commit, request) = oneshot::channel();
        let runtime = Arc::downgrade(runtime);
        let session = id.to_owned();
        let handle = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("voice-paste".into())
            .spawn(move || {
                let _com = Com::initialize();
                let destination = Destination::capture(focus, _com.is_some());
                // Cancelling or superseding a recording drops its uncommitted sender.
                if request.blocking_recv().is_err() {
                    return;
                }
                let Some(runtime) = runtime.upgrade() else {
                    return;
                };
                let result = destination.and_then(|target| {
                    target.validate()?;
                    // Recheck after the potentially slow cross-process UIA queries.
                    let view = handle.block_on(runtime.voice());
                    if view.session_id.as_deref() != Some(&session)
                        || view.status != "inserting"
                        || view.requires_review
                        || view.text.is_empty()
                        || view.text.contains('\0')
                    {
                        return Err(CHANGED);
                    }
                    target.insert(&view.text)
                });
                handle.block_on(runtime.voice_event(json!({
                    "type":"output","sessionId":session,"result":result.err().unwrap_or("pasteSent")
                })));
            })
            .ok()?;
        Some(Self {
            id: id.into(),
            commit,
        })
    }

    pub fn matches(&self, id: &str) -> bool {
        self.id == id
    }

    pub fn send(self) -> bool {
        self.commit.send(()).is_ok()
    }
}

struct Com;
impl Com {
    fn initialize() -> Option<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .ok()
            .map(|_| Self)
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

// HWNDs are identities of externally owned windows, never dereferenced or closed by us.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Focus {
    window: usize,
    field: usize,
    pid: u32,
    thread: u32,
}
impl Focus {
    fn current() -> Checked<Self> {
        unsafe {
            let window = GetForegroundWindow();
            let mut pid = 0;
            let thread = GetWindowThreadProcessId(window, &mut pid);
            let mut info = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            if window.is_null()
                || thread == 0
                || GetGUIThreadInfo(thread, &mut info) == 0
                || info.hwndActive != window
                || info.hwndFocus.is_null()
                || info.flags
                    & (GUI_INMENUMODE | GUI_INMOVESIZE | GUI_SYSTEMMENUMODE | GUI_POPUPMENUMODE)
                    != 0
                || IsWindowEnabled(info.hwndFocus) == 0
            {
                return Err(CHANGED);
            }
            Ok(Self {
                window: window as usize,
                field: info.hwndFocus as usize,
                pid,
                thread,
            })
        }
    }
    fn verify(self) -> Checked<()> {
        if Self::current()? == self {
            Ok(())
        } else {
            Err(CHANGED)
        }
    }
    fn native(self) -> bool {
        let mut name = [0u16; 64];
        let n = unsafe { GetClassNameW(self.field as HWND, name.as_mut_ptr(), name.len() as i32) };
        matches!(
            String::from_utf16_lossy(&name[..n as usize])
                .to_ascii_lowercase()
                .as_str(),
            "edit" | "richedit" | "richedit20w" | "richedit50w" | "richeditd2dpt"
        )
    }
    fn message(self, msg: u32, wparam: usize, lparam: isize) -> Checked<usize> {
        let mut result = 0;
        // Both Edit messages are below WM_USER and marshalled by the OS.
        let sent = unsafe {
            SendMessageTimeoutW(
                self.field as HWND,
                msg,
                wparam,
                lparam,
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                300,
                &mut result,
            )
        };
        if sent == 0 { Err(FAILED) } else { Ok(result) }
    }
    fn editable(self) -> Checked<()> {
        let style = unsafe { GetWindowLongW(self.field as HWND, GWL_STYLE) };
        if style & ES_PASSWORD != 0 || self.message(EM_GETPASSWORDCHAR, 0, 0)? != 0 {
            return Err(SECURE);
        }
        if style & ES_READONLY != 0 {
            return Err(CHANGED);
        }
        Ok(())
    }
}

struct Destination {
    focus: Focus,
    // Chromium/WebView fields can all share one HWND. Compare the actual UIA elements.
    element: Option<(IUIAutomation2, IUIAutomationElement)>,
}

fn focused(automation: &IUIAutomation2) -> Checked<IUIAutomationElement> {
    unsafe {
        let element = automation.GetFocusedElement().map_err(|_| CHANGED)?;
        if element.CurrentIsPassword().map_err(|_| CHANGED)?.as_bool() {
            return Err(SECURE);
        }
        let kind = element.CurrentControlType().map_err(|_| CHANGED)?;
        if !element.CurrentIsEnabled().map_err(|_| CHANGED)?.as_bool()
            || !element
                .CurrentHasKeyboardFocus()
                .map_err(|_| CHANGED)?
                .as_bool()
            || ![
                UIA_EditControlTypeId,
                UIA_DocumentControlTypeId,
                UIA_ComboBoxControlTypeId,
            ]
            .contains(&kind)
        {
            return Err(CHANGED);
        }
        match element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
            Ok(value) if !value.CurrentIsReadOnly().map_err(|_| CHANGED)?.as_bool() => {}
            Err(_) if kind == UIA_EditControlTypeId => {}
            _ => return Err(CHANGED),
        }
        Ok(element)
    }
}

impl Destination {
    fn capture(focus: Focus, com: bool) -> Checked<Self> {
        focus.verify()?;
        let element = if focus.native() {
            focus.editable()?;
            None
        } else {
            if !com {
                return Err(CHANGED);
            }
            let automation: IUIAutomation2 =
                unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }
                    .map_err(|_| CHANGED)?;
            unsafe {
                let _ = automation.SetConnectionTimeout(600);
                let _ = automation.SetTransactionTimeout(600);
            }
            let element = focused(&automation)?;
            Some((automation, element))
        };
        focus.verify()?;
        Ok(Self { focus, element })
    }

    fn validate(&self) -> Checked<()> {
        self.focus.verify()?;
        if let Some((automation, original)) = &self.element {
            let current = focused(automation)?;
            if !unsafe { automation.CompareElements(original, &current) }
                .map_err(|_| CHANGED)?
                .as_bool()
            {
                return Err(CHANGED);
            }
        } else {
            if !self.focus.native() {
                return Err(CHANGED);
            }
            self.focus.editable()?;
        }
        Ok(())
    }

    fn insert(&self, text: &str) -> Checked<()> {
        self.focus.verify()?;
        if self.element.is_none() {
            // Target the exact control, preserving selection semantics and the clipboard.
            let wide: Vec<_> = text.encode_utf16().chain([0]).collect();
            self.focus
                .message(EM_REPLACESEL, 1, wide.as_ptr() as isize)?;
            Ok(())
        } else {
            paste_shortcut(self.focus, text)
        }
    }
}

fn key(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn send(focus: Focus, events: &[INPUT]) -> Checked<()> {
    focus.verify()?;
    if [VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN, VK_SHIFT]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(key.into()) < 0 })
    {
        return Err(FAILED);
    }
    let sent = unsafe {
        SendInput(
            events.len() as u32,
            events.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    if sent as usize == events.len() {
        Ok(())
    } else {
        Err(FAILED)
    }
}

fn paste_shortcut(focus: Focus, text: &str) -> Checked<()> {
    use clipboard_win::{Clipboard, formats::*, raw};
    let clipboard = Clipboard::new_attempts(8).map_err(|_| FAILED)?;
    // If a bitmap, file, rich text or private format is present, leave it intact.
    // Unicode packets also avoid sending a physical Enter in a chat input.
    let formats: Vec<_> = raw::EnumFormats::new().collect();
    if formats
        .iter()
        .any(|f| !matches!(*f, CF_TEXT | CF_UNICODETEXT | CF_OEMTEXT | CF_LOCALE))
    {
        drop(clipboard);
        let events: Vec<_> = text
            .encode_utf16()
            .flat_map(|unit| {
                [
                    key(0, unit, KEYEVENTF_UNICODE),
                    key(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
                ]
            })
            .collect();
        return send(focus, &events);
    }
    let previous: Option<String> = if formats.is_empty() {
        None
    } else {
        Some(clipboard_win::get(Unicode).map_err(|_| FAILED)?)
    };
    let exclude =
        raw::register_format("ExcludeClipboardContentFromMonitorProcessing").ok_or(FAILED)?;
    focus.verify()?;
    raw::set_string(text).map_err(|_| FAILED)?;
    let private = raw::set_without_clear(exclude.get(), &0u32.to_ne_bytes()).is_ok();
    let sequence = raw::seq_num();
    drop(clipboard);
    let result = if private && sequence.is_some() && raw::seq_num() == sequence {
        send(
            focus,
            &[
                key(VK_CONTROL, 0, 0),
                key(VK_V, 0, 0),
                key(VK_V, 0, KEYEVENTF_KEYUP),
                key(VK_CONTROL, 0, KEYEVENTF_KEYUP),
            ],
        )
    } else {
        Err(FAILED)
    };
    if result.is_ok() {
        std::thread::sleep(Duration::from_millis(500));
    }
    // Do not overwrite anything the user copied while the paste was in flight.
    if let Ok(_clipboard) = Clipboard::new_attempts(10)
        && raw::seq_num() == sequence
    {
        if let Some(previous) = previous {
            let _ = raw::set_string(&previous);
        } else {
            let _ = raw::empty();
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::core::w;

    // No external application is a test destination. Only send EM_REPLACESEL to
    // controls created on this thread, and never read or modify the user clipboard.
    #[test]
    #[ignore = "requires an interactive Windows desktop"]
    fn edit_control_pastes_once_and_refuses_changed_or_protected_fields() {
        unsafe {
            let parent = CreateWindowExW(
                0,
                w!("STATIC"),
                w!("AhaKey paste test"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                50,
                50,
                340,
                160,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!parent.is_null());
            let edit = |top, style| {
                CreateWindowExW(
                    0,
                    w!("EDIT"),
                    w!("abcdef"),
                    WS_CHILD | WS_VISIBLE | style,
                    5,
                    top,
                    300,
                    24,
                    parent,
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            let field = edit(5, 0);
            let other = edit(35, 0);
            let secret = edit(65, ES_PASSWORD as u32);
            let readonly = edit(95, ES_READONLY as u32);
            SetForegroundWindow(parent);
            SetFocus(field);
            let focus = Focus::current().unwrap();
            assert_eq!(focus.field, field as usize);
            let destination = Destination::capture(focus, false).unwrap();
            SendMessageW(field, windows_sys::Win32::UI::Controls::EM_SETSEL, 2, 4);
            destination.validate().unwrap();
            destination.insert("语音").unwrap();
            let mut text = [0u16; 64];
            let n = GetWindowTextW(field, text.as_mut_ptr(), 64);
            assert_eq!(String::from_utf16_lossy(&text[..n as usize]), "ab语音ef");
            SetFocus(other);
            assert_eq!(destination.validate(), Err(CHANGED));
            SetFocus(secret);
            assert!(matches!(
                Destination::capture(Focus::current().unwrap(), false),
                Err(SECURE)
            ));
            SetFocus(readonly);
            assert!(matches!(
                Destination::capture(Focus::current().unwrap(), false),
                Err(CHANGED)
            ));
            DestroyWindow(parent);
        }
    }
}
