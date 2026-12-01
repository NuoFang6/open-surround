//! Il file di stato del processo di fondo `os-mirror-serve` (doc 12.18, W3): lo scrive il
//! processo ogni [`INTERVAL_SECONDS`] secondi, lo legge la finestra per mostrare se le copie
//! girano. Un file più vecchio di [`STALE_SECONDS`] vuol dire che il processo non c'è più.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::plan::{Device, State};

/// Ogni quanto il processo riscrive il file.
pub const INTERVAL_SECONDS: u64 = 2;
/// Oltre questa età il file non vale più.
pub const STALE_SECONDS: u64 = 6;

/// Lo stato del processo di fondo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub pid: u32,
    /// Secondi dall'epoca Unix dell'ultima scrittura.
    pub updated: u64,
    /// Il principale (None: Windows non ha un'uscita predefinita).
    pub main: Option<Device>,
    /// I dispositivi scelti, con il loro stato.
    pub devices: Vec<DeviceStatus>,
    /// Un errore generale (impostazioni illeggibili, cattura del principale fermata).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceStatus {
    pub id: String,
    pub name: String,
    pub state: State,
    /// Il motivo dell'ultimo errore, per [`State::Retrying`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Il file accanto alle impostazioni: `<cartella delle impostazioni>/mirror-status.json`.
pub fn path_next_to(settings: &Path) -> PathBuf {
    settings.with_file_name("mirror-status.json")
}

impl Status {
    /// Il file è recente: il processo è vivo.
    pub fn is_fresh(&self, now: u64) -> bool {
        now.saturating_sub(self.updated) <= STALE_SECONDS
    }

    /// Scrive il file (prima in un file temporaneo, poi lo rinomina: chi legge non vede mai un
    /// file a metà).
    pub fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)? + "\n").with_context(|| tmp.display().to_string())?;
        std::fs::rename(&tmp, path).with_context(|| path.display().to_string())
    }

    pub fn load(path: &Path) -> Result<Status> {
        let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
        serde_json::from_str(&text).with_context(|| path.display().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrittura_lettura_e_eta() {
        let dir = std::env::temp_dir().join(format!("os-mirror-status-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = path_next_to(&dir.join("settings.json"));
        let s = Status {
            pid: 42,
            updated: 1000,
            main: Some(Device::new("{0.0.0.00000000}.{a}", "Cuffie")),
            devices: vec![
                DeviceStatus { id: "{0.0.0.00000000}.{b}".into(), name: "Casse".into(), state: State::Active, message: String::new() },
                DeviceStatus { id: "{0.0.0.00000000}.{c}".into(), name: "Auricolari".into(), state: State::Retrying, message: "il dispositivo non è più disponibile".into() },
            ],
            error: String::new(),
        };
        s.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"retrying\"") && !text.contains("\"error\""), "{text}");
        assert_eq!(Status::load(&path).unwrap(), s);
        assert!(s.is_fresh(1006) && !s.is_fresh(1007));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
