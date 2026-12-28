//! JSON-RPC operations for one connection-owned OLED source transfer.
use super::protocol::{FinishResource, decode};
use crate::{
    error::{Error, Result},
    oled::Transfer,
    runtime::Runtime,
};
use serde_json::{Value, json};

pub(super) fn begin(transfer: &mut Option<Transfer>, params: Value) -> Result<Value> {
    if transfer.is_some() {
        return Err(Error("BUSY"));
    }
    let upload = Transfer::begin(decode(params)?)?;
    let reply = json!({"uploadId":upload.id,"chunkBytes":crate::oled::MAX_CHUNK_BYTES});
    *transfer = Some(upload);
    Ok(reply)
}

pub(super) async fn finish(
    runtime: &Runtime,
    transfer: &mut Option<Transfer>,
    params: Value,
) -> Result<Value> {
    let FinishResource { upload_id } = decode(params)?;
    // An unrelated request must leave the active transfer intact.
    let upload = transfer
        .take_if(|t| t.id == upload_id && t.total > 0)
        .ok_or(Error("RESOURCE_UPLOAD_NOT_FOUND"))?;
    let (bytes, hash) = upload.complete(upload_id)?;
    Ok(json!(runtime.resources.finish(bytes, hash).await?))
}

pub(super) fn abort(transfer: &mut Option<Transfer>, params: Value) -> Result<Value> {
    let FinishResource { upload_id } = decode(params)?;
    transfer
        .take_if(|t| t.id == upload_id)
        .ok_or(Error("RESOURCE_UPLOAD_NOT_FOUND"))?;
    Ok(json!({}))
}

pub(super) async fn preview(runtime: &Runtime, params: Value) -> Result<Value> {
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

pub(super) async fn limit_frames(runtime: &Runtime, params: Value) -> Result<Value> {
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
