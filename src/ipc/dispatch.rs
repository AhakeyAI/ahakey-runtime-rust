//! Business-method dispatch; no socket IO or per-client transfer ownership.
use super::protocol::{DeviceParams, OperationParams, decode};
use crate::{
    error::{Error, Result},
    runtime::Runtime,
};
use serde_json::{Value, json};
pub(super) async fn dispatch(runtime: &Runtime, method: &str, params: Value) -> Result<Value> {
    let mut params = params;
    let read_id = if matches!(method, "lever.get" | "oled.get" | "device.control") {
        if let Some(value) = params.as_object_mut().and_then(|p| p.remove("readId")) {
            Some(decode::<uuid::Uuid>(value)?.to_string())
        } else {
            None
        }
    } else {
        None
    };
    match method {
        "hooks.get" => Ok(runtime.hooks().await),
        "hooks.configure" => runtime.configure_hooks(decode(params)?).await,
        "hooks.terminalEvent" => {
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
        "hooks.foreground" => {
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
        "hooks.hostEvent" => {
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
        "hooks.event" => runtime.hook_event(decode(params)?).await,
        "hooks.poll" | "hooks.decide" => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Request {
                request_id: String,
                decision: Option<String>,
            }
            let request: Request = decode(params)?;
            if method == "hooks.poll" {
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
        "hooks.select" => {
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
        "voice.transcript" => runtime.voice_transcript(decode(params)?).await,
        "ahatype.get" => Ok(json!(runtime.ahatype().await)),
        "ahatype.control" => Ok(json!(runtime.control_ahatype(decode(params)?).await?)),
        "voice.get" => Ok(json!(runtime.voice().await)),
        "voice.routes" => {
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
        "voice.setup" => runtime.voice_setup(decode(params)?).await,
        "voice.initialize" => runtime.voice_initialization(decode(params)?).await,
        "voice.handoff" => runtime.voice_handoff(decode(params)?).await,
        "voice.configure" => Ok(json!(runtime.configure_voice(decode(params)?).await?)),
        "voice.control" => {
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
        "device.scan" => {
            if !params.is_object() {
                return Err(Error("INVALID_PARAMS"));
            }
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Empty {}
            let _: Empty = decode(params)?;
            Ok(json!(runtime.request_device_scan().await?))
        }
        "configuration.cancelRead" => {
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
        "configuration.readComponent" => {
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
        "configuration.read" => {
            let params: DeviceParams = decode(params)?;
            Ok(json!(runtime.read_configuration(&params.device_id).await?))
        }
        "configuration.get" => {
            let params: DeviceParams = decode(params)?;
            Ok(json!(runtime.configuration(&params.device_id).await?))
        }
        "lever.edit" => {
            let operation = runtime.edit_lever(decode(params)?).await?;
            Ok(json!({"operationId":operation.operation_id,"status":operation.status}))
        }
        "device.control" => {
            runtime
                .device_control_with_id(decode(params)?, read_id)
                .await
        }
        "lever.get" => {
            let params: DeviceParams = decode(params)?;
            Ok(json!(
                runtime
                    .read_lever_with_id(&params.device_id, read_id)
                    .await?
            ))
        }
        "oled.get" => {
            let params: DeviceParams = decode(params)?;
            Ok(json!(
                runtime
                    .oled_state_with_id(&params.device_id, read_id)
                    .await?
            ))
        }
        "oled.edit" => {
            let operation = runtime.edit_oled(decode(params)?).await?;
            Ok(json!({"operationId":operation.operation_id,"status":operation.status}))
        }
        "resource.preview" => {
            use crate::oled::{FRAME_BYTES, HEIGHT, WIDTH};
            use std::fmt::Write;
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Preview {
                resource_id: String,
            }
            let args: Preview = decode(params)?;
            let asset = runtime.resources.load(&args.resource_id).await?;
            // Only the visible pixels. The firmware padding is not a row stride.
            // At twelve frames the maximum response is 614,400 hex digits.
            let visible = (WIDTH * HEIGHT * 2) as usize;
            let mut pixels = String::with_capacity(2 * visible * asset.info.frame_count as usize);
            for frame in asset.bytes.as_chunks::<FRAME_BYTES>().0 {
                for byte in &frame[..visible] {
                    write!(&mut pixels, "{byte:02x}").unwrap();
                }
            }
            Ok(json!({"resourceId":args.resource_id,"rgb565":pixels}))
        }
        "resource.limitFrames" => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Limit {
                resource_id: String,
                max_frames: u16,
            }
            let args: Limit = decode(params)?;
            Ok(json!(
                runtime
                    .resources
                    .limit_frames(&args.resource_id, args.max_frames)
                    .await?
            ))
        }
        "oled.upload" => {
            let operation = runtime.upload_oled(decode(params)?).await?;
            Ok(json!({"operationId":operation.operation_id,"status":operation.status}))
        }
        "operation.pause" | "operation.resume" => {
            let params: OperationParams = decode(params)?;
            let operation = if method == "operation.pause" {
                runtime.pause_operation(&params.operation_id).await?
            } else {
                runtime.resume_operation(&params.operation_id).await?
            };
            Ok(json!(operation))
        }
        "operation.get" => {
            let params: OperationParams = decode(params)?;
            Ok(json!(runtime.operation(&params.operation_id).await?))
        }
        "configuration.patch" | "brightness.edit" => {
            let request: crate::configuration::patch::ConfigurationPatch = decode(params)?;
            if method == "brightness.edit" {
                request.validate_brightness_editor()?;
            }
            let operation = runtime.patch_configuration(request).await?;
            Ok(json!({"operationId":operation.operation_id,"status":operation.status}))
        }
        "keymap.apply" | "keymap.edit" => {
            let request: crate::configuration::keymap::KeymapApply = decode(params)?;
            if method == "keymap.edit" {
                request.validate_editor()?;
            }
            let operation = runtime.apply_keymap(request).await?;
            Ok(json!({"operationId":operation.operation_id,"status":operation.status}))
        }
        "configuration.apply" => {
            let operation = runtime.apply(decode(params)?).await?;
            Ok(json!({"operationId":operation.operation_id,"status":operation.status}))
        }
        "device.connect" | "device.disconnect" => {
            let params: DeviceParams = decode(params)?;
            runtime
                .connect(&params.device_id, method == "device.connect")
                .await?;
            Ok(json!({}))
        }
        _ => Err(Error("UNSUPPORTED_CAPABILITY")),
    }
}
