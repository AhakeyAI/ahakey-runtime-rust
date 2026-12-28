//! A single catalog for negotiation, dispatch and redacted diagnostics.
//! Hello bootstraps the session and is never advertised as a capability.
use serde::Deserialize;
use serde_json::Value;

macro_rules! methods {
    ($($variant:ident => $name:literal,)+) => {
        pub const METHODS: &[&str] = &[$($name,)+];

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
        #[serde(from = "String")]
        pub(super) enum Method {
            Hello,
            $($variant,)+
            Unknown,
        }

        impl From<String> for Method {
            fn from(name: String) -> Self {
                match name.as_str() {
                    "runtime.hello" => Self::Hello,
                    $($name => Self::$variant,)+
                    _ => Self::Unknown,
                }
            }
        }

        impl Method {
            pub(super) fn name(self) -> &'static str {
                match self {
                    Self::Hello => "runtime.hello",
                    $(Self::$variant => $name,)+
                    Self::Unknown => "unknown",
                }
            }
        }
    };
}

methods! {
    HooksGet => "hooks.get",
    HooksConfigure => "hooks.configure",
    HooksEvent => "hooks.event",
    HooksHostEvent => "hooks.hostEvent",
    HooksTerminalEvent => "hooks.terminalEvent",
    HooksForeground => "hooks.foreground",
    HooksPoll => "hooks.poll",
    HooksDecide => "hooks.decide",
    HooksSelect => "hooks.select",
    AhaTypeGet => "ahatype.get",
    AhaTypeControl => "ahatype.control",
    VoiceGet => "voice.get",
    VoiceRoutes => "voice.routes",
    VoiceSetup => "voice.setup",
    VoiceInitialize => "voice.initialize",
    VoiceHandoff => "voice.handoff",
    VoiceTranscript => "voice.transcript",
    VoiceConfigure => "voice.configure",
    VoiceControl => "voice.control",
    RuntimeSubscribe => "runtime.subscribe",
    ConfigurationGet => "configuration.get",
    ConfigurationRead => "configuration.read",
    ConfigurationReadComponent => "configuration.readComponent",
    ConfigurationCancelRead => "configuration.cancelRead",
    ConfigurationApply => "configuration.apply",
    ConfigurationPatch => "configuration.patch",
    BrightnessEdit => "brightness.edit",
    KeymapApply => "keymap.apply",
    KeymapEdit => "keymap.edit",
    OperationGet => "operation.get",
    DeviceConnect => "device.connect",
    DeviceDisconnect => "device.disconnect",
    DeviceScan => "device.scan",
    DeviceControl => "device.control",
    LeverGet => "lever.get",
    LeverEdit => "lever.edit",
    ResourceBegin => "resource.begin",
    ResourceFinish => "resource.finish",
    ResourceAbort => "resource.abort",
    OledGet => "oled.get",
    OledEdit => "oled.edit",
    ResourcePreview => "resource.preview",
    ResourceLimitFrames => "resource.limitFrames",
    OledUpload => "oled.upload",
    OperationPause => "operation.pause",
    OperationResume => "operation.resume",
}

impl Method {
    /// Only independent observations may bypass the ordered socket path.
    /// Reserve one additional slot for cancellation when all reads are blocked.
    pub(super) fn observation_limit(self, params: &Value) -> Option<usize> {
        const MAX_READS: usize = 4;
        let observe = match self {
            Self::ConfigurationCancelRead => return Some(MAX_READS + 1),
            Self::VoiceHandoff | Self::VoiceInitialize => {
                matches!(params["action"].as_str(), Some("prepare" | "verify"))
            }
            Self::VoiceSetup => params["action"] == "prepare",
            Self::LeverGet | Self::OledGet => params.get("readId").is_some(),
            Self::DeviceControl => matches!(
                params["control"]["action"].as_str(),
                Some("readLights" | "readRestore" | "readStandby" | "verifyRestore")
            ),
            _ => false,
        };
        observe.then_some(MAX_READS)
    }
}
