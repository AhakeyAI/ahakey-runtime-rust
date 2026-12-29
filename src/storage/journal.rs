use super::atomic::atomic_write;
use crate::{
    configuration::Configuration,
    error::{Error, Result},
    operation::{Mutation, Operation},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::PathBuf};

#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    pub request: Mutation,
    pub operation: Operation,
    /// Persisted before an OLED write can start; controls post-crash recovery checks.
    #[serde(default, skip_serializing_if = "is_false")]
    pub oled_transaction: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration_transaction: Option<crate::configuration::transaction::Checkpoint>,
}
fn is_false(value: &bool) -> bool {
    !*value
}
impl Record {
    pub(crate) fn resumable(&self) -> bool {
        matches!(self.request, Mutation::Oled(_) | Mutation::OledEdit(_))
            || self.configuration_transaction.is_some()
    }

    fn recover(&mut self, id: &str) -> Result<()> {
        // A resume uses the stored request to select both the device and the job.
        // The lookup key and the receipt must describe that same request.
        if id != self.request.operation_id()
            || id != self.operation.operation_id
            || self.operation.device_id != self.request.device_id()
        {
            return Err(Error("STORAGE_CORRUPT"));
        }
        if self.operation.terminal() || self.operation.status == "paused" {
            return Ok(());
        }
        self.operation.status = if self.resumable() { "paused" } else { "failed" }.into();
        self.operation.effect = "unknown".into();
        self.operation.error_code = Some("RUNTIME_RESTARTED".into());
        if let Some(progress) = &mut self.operation.configuration_progress {
            progress.phase = "paused".into();
            progress.fields_verified = 0;
        }
        Ok(())
    }

    pub fn needs_oled_recovery(&self) -> bool {
        self.oled_transaction
            && self.operation.status == "paused"
            && matches!(self.request, Mutation::Oled(_) | Mutation::OledEdit(_))
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Journal {
    pub version: u8,
    #[serde(default)]
    pub voice_routes: crate::voice::routes::Store,
    pub operations: BTreeMap<String, Record>,
    // Last ACK-confirmed configurations for audit. A new BLE session cannot trust these.
    pub configurations: BTreeMap<String, Configuration>,
}
impl Default for Journal {
    fn default() -> Self {
        Self {
            version: 1,
            voice_routes: Default::default(),
            operations: BTreeMap::new(),
            configurations: BTreeMap::new(),
        }
    }
}
#[derive(Clone)]
pub struct Storage {
    path: PathBuf,
}
impl Storage {
    pub async fn open(path: PathBuf) -> Result<(Self, Journal)> {
        let read_path = path.clone();
        let mut journal: Journal = tokio::task::spawn_blocking(move || -> Result<Journal> {
            match fs::read(read_path) {
                Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| Error("STORAGE_CORRUPT")),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Journal::default()),
                Err(e) => Err(e.into()),
            }
        })
        .await
        .map_err(|_| Error("STORAGE_ERROR"))??;
        if journal.version != 1 {
            return Err(Error("STORAGE_VERSION_UNSUPPORTED"));
        }
        crate::voice::routes::validate_store(&journal.voice_routes)?;
        for (id, record) in &mut journal.operations {
            record.recover(id)?;
        }
        let store = Self { path };
        store.save(&journal).await?;
        Ok((store, journal))
    }
    pub async fn save(&self, journal: &Journal) -> Result<()> {
        let storage = self.clone();
        let snapshot = journal.clone();
        tokio::task::spawn_blocking(move || storage.save_blocking(&snapshot))
            .await
            .map_err(|_| Error("STORAGE_ERROR"))?
    }

    /// For callers that already own the journal on a blocking worker.
    pub(crate) fn save_blocking(&self, journal: &Journal) -> Result<()> {
        let bytes = serde_json::to_vec(journal).map_err(|_| Error("STORAGE_ERROR"))?;
        atomic_write(&self.path, &bytes)
    }
}
