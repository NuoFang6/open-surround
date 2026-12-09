//! Il servizio utente `open-surround.service`: avviarlo, fermarlo, sapere com'è.
//!
//! La finestra lo usa per due cose che il nodo da solo non può fare:
//! - dopo un'uscita completa il servizio è fermo, e riaprire la finestra dal menu deve riportare
//!   l'audio: se il nodo non risponde e l'unità esiste, la finestra la avvia;
//! - l'interruttore "avvio automatico" legge lo stato vero (`systemctl --user is-enabled`), non
//!   il file delle impostazioni, perché l'utente può averlo cambiato con `systemctl`.
//!
//! Tutto con `systemctl --user`: nessun `sudo`, nessun servizio di sistema.

use std::process::Command;

use anyhow::{Context as _, Result};

/// Il nome dell'unità.
pub const UNIT: &str = "open-surround.service";

/// Il servizio sta girando adesso?
pub fn running() -> bool {
    Command::new("systemctl")
        .args(["--user", "is-active", UNIT])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "active")
        .unwrap_or(false)
}

/// Il servizio è abilitato all'avvio?
pub fn autostart_enabled() -> bool {
    Command::new("systemctl")
        .args(["--user", "is-enabled", UNIT])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "enabled")
        .unwrap_or(false)
}

/// L'unità esiste (installata)? Senza di lei non c'è niente da avviare: il nodo è stato avviato a
/// mano, e la finestra non deve provare a gestirlo.
pub fn known() -> bool {
    Command::new("systemctl").args(["--user", "cat", UNIT]).output().map(|o| o.status.success()).unwrap_or(false)
}

/// Abilita o disabilita l'avvio automatico.
pub fn set_autostart(on: bool) -> Result<()> {
    let verb = if on { "enable" } else { "disable" };
    let out = Command::new("systemctl").args(["--user", verb, UNIT]).output().context("esecuzione di systemctl")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("systemctl --user {verb} {UNIT}: {}", err.trim());
    }
    Ok(())
}

/// Avvia il servizio (e con lui il nodo). Torna subito: il servizio parte in background.
pub fn start() -> Result<()> {
    let out = Command::new("systemctl").args(["--user", "start", UNIT]).output().context("esecuzione di systemctl")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("systemctl --user start {UNIT}: {}", err.trim());
    }
    Ok(())
}

/// Ferma il servizio (e con lui il nodo).
pub fn stop() -> Result<()> {
    let out = Command::new("systemctl").args(["--user", "stop", UNIT]).output().context("esecuzione di systemctl")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("systemctl --user stop {UNIT}: {}", err.trim());
    }
    Ok(())
}
