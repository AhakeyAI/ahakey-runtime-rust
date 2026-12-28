//! Business-method dispatch; no socket IO or per-client transfer ownership.
use super::method::Method;
use super::protocol::{DeviceParams, OperationParams, decode};
use crate::{
    error::{Error, Result},
    runtime::Runtime,
};
use serde_json::{Value, json};

// Admission reports the operation id and state. Verification always comes from the journal.
fn receipt(operation: crate::operation::Operation) -> Value {
    json!({"operationId":operation.operation_id,"status":operation.status})
}

pub(super) async fn dispatch(runtime: &Runtime, method: Method, params: Value) -> Result<Value> {
    let mut params = params;
    let read_id = if matches!(
        method,
        Method::LeverGet | Method::OledGet | Method::DeviceControl
    ) {
        if let Some(value) = params.as_object_mut().and_then(|p| p.remove("readId")) {
            Some(decode::<uuid::Uuid>(value)?.to_string())
        } else {
            None
        }
    } else {
        None
    };
    match method {
        Method::HooksGet => Ok(runtime.hooks().await),
        Method::HooksConfigure => runtime.configure_hooks(decode(params)?).await,
        Method::HooksTerminalEvent => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Located {
                host: Option<crate::hooks::ExecutionHost>,
                terminal: crate::hooks::Terminal,
                event: crate::hooks::HookEvent,
            }
            let located: Located = decode(params)?;
            runtime
                .host_event(located.event, located.host, Some(located.terminal))
                .await
        }
        Method::HooksForeground => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields, rename_all = "camelCase")]
            struct Focus {
                connection_id: String,
                terminal: Option<crate::hooks::Terminal>,
            }
            let focus: Focus = decode(params)?;
            runtime
                .foreground(&focus.connection_id, focus.terminal)
                .await
        }
        Method::HooksHostEvent => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Hosted {
                host: crate::hooks::ExecutionHost,
                event: crate::hooks::HookEvent,
            }
            let hosted: Hosted = decode(params)?;
            runtime
                .host_event(hosted.event, Some(hosted.host), None)
                .await
        }
        Method::HooksEvent => runtime.hook_event(decode(params)?).await,
        Method::HooksPoll | Method::HooksDecide => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Request {
                request_id: String,
                decision: Option<String>,
            }
            let request: Request = decode(params)?;
            if method == Method::HooksPoll {
                runtime.hook_poll(&request.request_id).await
            } else {
                runtime
                    .hook_decide(
                        &request.request_id,
                        request.decision.as_deref().ok_or(Error("INVALID_PARAMS"))?,
                    )
                    .await
            }
        }
        Method::HooksSelect => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Selection {
                request_id: Option<String>,
                learning: Option<String>,
            }
            let selection: Selection = decode(params)?;
            runtime
                .hook_select(selection.request_id, selection.learning)
                .await
        }
        Method::VoiceTranscript => runtime.voice_transcript(decode(params)?).await,
        Method::AhaTypeGet => Ok(json!(runtime.ahatype().await)),
        Method::AhaTypeControl => Ok(json!(runtime.control_ahatype(decode(params)?).await?)),
        Method::VoiceGet => Ok(json!(runtime.voice().await)),
        Method::VoiceRoutes => {
            let params: DeviceParams = decode(params)?;
            runtime.configuration(&params.device_id).await?;
            Ok(json!(
                runtime
                    .voice()
                    .await
                    .routes
                    .get(&params.device_id)
                    .cloned()
                    .unwrap_or_default()
            ))
        }
        Method::VoiceSetup => runtime.voice_setup(decode(params)?).await,
        Method::VoiceInitialize => runtime.voice_initialization(decode(params)?).await,
        Method::VoiceHandoff => runtime.voice_handoff(decode(params)?).await,
        Method::VoiceConfigure => Ok(json!(runtime.configure_voice(decode(params)?).await?)),
        Method::VoiceControl => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Control {
                action: String,
                session_id: Option<String>,
            }
            let control: Control = decode(params)?;
            Ok(json!(
                runtime
                    .control_voice(&control.action, control.session_id.as_deref())
                    .await?
            ))
        }
        Method::DeviceScan => {
            if !params.is_object() {
                return Err(Error("INVALID_PARAMS"));
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Empty {}
            let _: Empty = decode(params)?;
            Ok(json!(runtime.request_device_scan().await?))
        }
        Method::ConfigurationCancelRead => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct CancelRead {
                device_id: String,
                request_id: String,
            }
            let params: CancelRead = decode(params)?;
            let cancelled = runtime
                .cancel_read(&params.device_id, &params.request_id)
                .await?;
            Ok(json!({"cancelled":cancelled}))
        }
        Method::ConfigurationReadComponent => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Request {
                device_id: String,
                target: crate::configuration::ReadTarget,
            }
            let request: Request = decode(params)?;
            Ok(json!(
                runtime
                    .read_component(&request.device_id, request.target)
                    .await?
            ))
        }
        Method::ConfigurationRead => {
            let params: DeviceParams = decode(params)?;
            Ok(json!(runtime.read_configuration(&params.device_id).await?))
        }
        Method::ConfigurationGet => {
            let params: DeviceParams = decode(params)?;
            Ok(json!(runtime.configuration(&params.device_id).await?))
        }
        Method::LeverEdit => {
            let operation = runtime.edit_lever(decode(params)?).await?;
            Ok(receipt(operation))
        }
        Method::DeviceControl => {
            runtime
                .device_control_with_id(decode(params)?, read_id)
                .await
        }
        Method::LeverGet => {
            let params: DeviceParams = decode(params)?;
            Ok(json!(
                runtime
                    .read_lever_with_id(&params.device_id, read_id)
                    .await?
            ))
        }
        Method::OledGet => {
            let params: DeviceParams = decode(params)?;
            Ok(json!(
                runtime
                    .oled_state_with_id(&params.device_id, read_id)
                    .await?
            ))
        }
        Method::OledEdit => {
            let operation = runtime.edit_oled(decode(params)?).await?;
            Ok(receipt(operation))
        }
        Method::ResourcePreview => super::resources::preview(runtime, params).await,
        Method::ResourceLimitFrames => super::resources::limit_frames(runtime, params).await,
        Method::OledUpload => {
            let operation = runtime.upload_oled(decode(params)?).await?;
            Ok(receipt(operation))
        }
        Method::OperationPause | Method::OperationResume => {
            let params: OperationParams = decode(params)?;
            let operation = if method == Method::OperationPause {
                runtime.pause_operation(&params.operation_id).await?
            } else {
                runtime.resume_operation(&params.operation_id).await?
            };
            Ok(json!(operation))
        }
        Method::OperationGet => {
            let params: OperationParams = decode(params)?;
            Ok(json!(runtime.operation(&params.operation_id).await?))
        }
        Method::ConfigurationPatch | Method::BrightnessEdit => {
            let request: crate::configuration::patch::ConfigurationPatch = decode(params)?;
            if method == Method::BrightnessEdit {
                request.validate_brightness_editor()?;
            }
            let operation = runtime.patch_configuration(request).await?;
            Ok(receipt(operation))
        }
        Method::KeymapApply | Method::KeymapEdit => {
            let request: crate::configuration::keymap::KeymapApply = decode(params)?;
            if method == Method::KeymapEdit {
                request.validate_editor()?;
            }
            let operation = runtime.apply_keymap(request).await?;
            Ok(receipt(operation))
        }
        Method::ConfigurationApply => {
            let operation = runtime.apply(decode(params)?).await?;
            Ok(receipt(operation))
        }
        Method::DeviceConnect | Method::DeviceDisconnect => {
            let params: DeviceParams = decode(params)?;
            runtime
                .connect(&params.device_id, method == Method::DeviceConnect)
                .await?;
            Ok(json!({}))
        }
        // Handshake, subscription and upload ownership belong to ClientSession.
        Method::Hello
        | Method::RuntimeSubscribe
        | Method::ResourceBegin
        | Method::ResourceFinish
        | Method::ResourceAbort
        | Method::Unknown => Err(Error("UNSUPPORTED_CAPABILITY")),
    }
}
