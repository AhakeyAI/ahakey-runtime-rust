use super::{
    FRAME_BYTES, MAX_SOURCE_BYTES, Prepared, Resource, codec, integrity::valid_id, sha256,
};
use crate::error::{Error, Result};
use std::path::PathBuf;
const MAX_STORE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone)]
pub struct Resources {
    directory: PathBuf,
    writing: std::sync::Arc<tokio::sync::Mutex<()>>,
}
impl Resources {
    pub fn new(directory: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self {
            directory,
            writing: Default::default(),
        })
    }
    pub async fn finish(&self, source: Vec<u8>, expected_sha256: String) -> Result<Resource> {
        if source.is_empty() || source.len() > MAX_SOURCE_BYTES {
            return Err(Error("INVALID_PARAMS"));
        }
        let _writing = self.writing.lock().await;
        let directory = self.directory.clone();
        tokio::task::spawn_blocking(move || {
            if sha256(&source) != expected_sha256 {
                return Err(Error("RESOURCE_HASH_MISMATCH"));
            }
            let asset = codec::decode(&source)?;
            persist(&directory, asset)
        })
        .await
        .map_err(|_| Error("RESOURCE_ERROR"))?
    }
    /// Evenly sample frames while retaining the first/last frame and exact pixel slots.
    pub async fn limit_frames(&self, id: &str, max_frames: u16) -> Result<Resource> {
        if !(1..=12).contains(&max_frames) {
            return Err(Error("INVALID_PARAMS"));
        }
        let asset = self.load(id).await?;
        if asset.info.frame_count <= max_frames {
            return Ok(asset.info);
        }
        let _writing = self.writing.lock().await;
        let directory = self.directory.clone();
        tokio::task::spawn_blocking(move || {
            let count = max_frames as usize;
            let source = asset.info.frame_count as usize;
            let mut bytes = Vec::with_capacity(count * FRAME_BYTES);
            for index in 0..count {
                let original = if count == 1 {
                    0
                } else {
                    index * (source - 1) / (count - 1)
                };
                bytes.extend_from_slice(
                    &asset.bytes[original * FRAME_BYTES..(original + 1) * FRAME_BYTES],
                );
            }
            persist(&directory, codec::prepared(bytes)?)
        })
        .await
        .map_err(|_| Error("RESOURCE_ERROR"))?
    }
    pub async fn load(&self, id: &str) -> Result<Prepared> {
        if !valid_id(id) {
            return Err(Error("INVALID_PARAMS"));
        }
        let path = self.directory.join(format!("{id}.rgb565"));
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let metadata = std::fs::metadata(&path).map_err(|_| Error("RESOURCE_NOT_FOUND"))?;
            if metadata.len() > (12 * FRAME_BYTES) as u64 {
                return Err(Error("RESOURCE_CORRUPT"));
            }
            let asset = codec::prepared(std::fs::read(path)?)?;
            if asset.info.resource_id != id {
                return Err(Error("RESOURCE_CORRUPT"));
            }
            Ok(asset)
        })
        .await
        .map_err(|_| Error("RESOURCE_ERROR"))?
    }
}

fn persist(directory: &std::path::Path, asset: Prepared) -> Result<Resource> {
    let path = directory.join(format!("{}.rgb565", asset.info.resource_id));
    if !path.exists() {
        let total = std::fs::read_dir(directory)?
            .try_fold(0u64, |sum, entry| -> std::io::Result<_> {
                Ok(sum.saturating_add(entry?.metadata()?.len()))
            })?;
        if total + asset.bytes.len() as u64 > MAX_STORE_BYTES {
            return Err(Error("RESOURCE_STORE_FULL"));
        }
        crate::storage::atomic_write(&path, &asset.bytes)?;
    }
    Ok(asset.info)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn derives_default_frames_without_mutating_source_or_pixel_layout() {
        let dir = tempfile::tempdir().unwrap();
        let resources = Resources::new(dir.path().to_owned()).unwrap();
        let bytes: Vec<u8> = (0..12u8)
            .flat_map(|index| vec![index; FRAME_BYTES])
            .collect();
        let source = persist(dir.path(), codec::prepared(bytes.clone()).unwrap()).unwrap();
        let derived = resources
            .limit_frames(&source.resource_id, 8)
            .await
            .unwrap();
        assert_ne!(derived.resource_id, source.resource_id);
        let frames = resources.load(&derived.resource_id).await.unwrap();
        for (frame, expected) in frames
            .bytes
            .as_chunks::<FRAME_BYTES>()
            .0
            .iter()
            .zip([0, 1, 3, 4, 6, 7, 9, 11])
        {
            assert!(frame.iter().all(|byte| *byte == expected));
        }
        assert_eq!(
            resources.load(&source.resource_id).await.unwrap().bytes,
            bytes
        );
        assert_eq!(
            resources
                .limit_frames(&derived.resource_id, 8)
                .await
                .unwrap()
                .resource_id,
            derived.resource_id
        );
        for count in [0, 13] {
            assert_eq!(
                resources
                    .limit_frames(&source.resource_id, count)
                    .await
                    .unwrap_err()
                    .0,
                "INVALID_PARAMS"
            );
        }
    }
}
