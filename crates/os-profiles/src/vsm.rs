//! Convivenza con virtual-surround-manager (VSM): avvio automatico e presa in consegna.
//!
//! **Avvio automatico.** open-surround è un servizio utente; abilitarlo (`enable`) lo fa partire
//! a ogni accesso. L'interruttore della finestra scrive [`set_autostart`].
//!
//! **VSM.** VSM crea i suoi sink virtuali e instrada le applicazioni; due catene di
//! virtualizzazione insieme si sommano (doppia spazializzazione, volume sbagliato). Quando
//! open-surround parte con l'avvio automatico attivo:
//! 1. se un processo `virtual-surround-manager` è in esecuzione, gli si manda `SIGTERM` (VSM esce
//!    in modo pulito e toglie il suo grafo: è lo stesso percorso del suo pulsante "Esci");
//! 2. si toglie VSM dall'avvio automatico marcando il suo file `.desktop` con `Hidden=true`:
//!    reversibile, VSM stesso o l'utente può rimettere `false`.
//!
//! VSM non si modifica: si usano solo le sue interfacce pubbliche (SIGTERM e il file di autostart
//! XDG).
//!
//! **Ripristino.** Spegnendo l'avvio automatico di open-surround si rimette VSM com'era: si toglie
//! `Hidden=true` solo se l'aveva messo open-surround (lo si annota in un file di stato accanto
//! alle impostazioni).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};

/// Il nome del processo di VSM, come appare in `/proc/<pid>/comm`.
/// L'inizio del nome del processo di VSM. `/proc/<pid>/comm` è troncato a 15 caratteri
/// (`TASK_COMM_LEN` − 1), quindi il confronto è per prefisso di questa stringa più corta.
pub const VSM_PROCESS: &str = "virtual-surrou";
/// Il nome completo, per riconoscerlo anche in `cmdline` (che non è troncato).
pub const VSM_CMDLINE: &str = "virtual-surround-manager";
/// Il file di autostart di VSM.
pub const VSM_DESKTOP: &str = "de.berny23.virtual_surround_manager.desktop";
/// Quanto aspettare che VSM esca dopo `SIGTERM`.
pub const VSM_EXIT_TIMEOUT: Duration = Duration::from_secs(3);

/// Il file che ricorda di aver messo noi `Hidden=true` sul `.desktop` di VSM.
fn marker(dir: &Path) -> PathBuf {
    dir.join("vsm-autostart-disabled")
}

/// I processi `virtual-surround-manager` in esecuzione.
///
/// Si guarda `comm` (troncato a 15 caratteri) e, se il processo non è già stato riconosciuto,
/// `cmdline` (intero). Il confronto su `cmdline` serve anche quando il processo è stato lanciato
/// con un nome diverso dal file (per esempio uno script wrapper).
pub fn vsm_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc") else { return pids };
    for e in dir.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        let by_comm = comm.trim().starts_with(VSM_PROCESS);
        let by_cmdline = !by_comm
            && std::fs::read(format!("/proc/{pid}/cmdline"))
                .map(|b| b.split(|&c| c == 0).any(|arg| std::str::from_utf8(arg).is_ok_and(|a| a.ends_with(VSM_CMDLINE))))
                .unwrap_or(false);
        if by_comm || by_cmdline {
            pids.push(pid);
        }
    }
    pids
}

/// Manda `SIGTERM` a VSM e aspetta che esca. `true` se non c'era o è uscito.
pub fn stop_vsm(verbose: bool) -> bool {
    let pids = vsm_pids();
    if pids.is_empty() {
        return true;
    }
    if verbose {
        eprintln!("[vsm] virtual-surround-manager in esecuzione ({}): chiedo di uscire", pids.iter().map(u32::to_string).collect::<Vec<_>>().join(", "));
    }
    for pid in &pids {
        // SAFETY: kill su un pid letto da /proc; se è sparito nel frattempo fallisce e basta.
        unsafe { libc::kill(*pid as i32, libc::SIGTERM) };
    }
    let deadline = Instant::now() + VSM_EXIT_TIMEOUT;
    while Instant::now() < deadline {
        if vsm_pids().is_empty() {
            if verbose {
                eprintln!("[vsm] uscito");
            }
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let left = vsm_pids();
    if verbose {
        eprintln!("[vsm] ancora in esecuzione dopo {} s: {}", VSM_EXIT_TIMEOUT.as_secs(), left.iter().map(u32::to_string).collect::<Vec<_>>().join(", "));
    }
    left.is_empty()
}

/// Il file di autostart di VSM, se c'è.
pub fn vsm_desktop_path() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").filter(|v| !v.is_empty())?).join(".config"),
    };
    let path = base.join("autostart").join(VSM_DESKTOP);
    path.is_file().then_some(path)
}

/// La cartella dove sta il file di stato di open-surround (accanto alle impostazioni).
fn state_dir(settings: &Path) -> PathBuf {
    settings.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
}

/// Toglie VSM dall'avvio automatico, se non lo è già. `true` se il file è cambiato.
pub fn disable_vsm_autostart(settings: &Path, verbose: bool) -> Result<bool> {
    let Some(path) = vsm_desktop_path() else { return Ok(false) };
    let text = std::fs::read_to_string(&path).with_context(|| format!("lettura di {}", path.display()))?;
    if has_hidden(&text) {
        return Ok(false);
    }
    let hidden = set_hidden(&text, true);
    std::fs::write(&path, hidden).with_context(|| format!("scrittura di {}", path.display()))?;
    // Il marcatore dice che l'`Hidden` l'ha messo open-surround: al ripristino si toglie solo
    // quello.
    let _ = std::fs::write(marker(&state_dir(settings)), format!("{}\n", path.display()));
    if verbose {
        eprintln!("[vsm] tolto dall'avvio automatico: {}", path.display());
    }
    Ok(true)
}

/// Rimette VSM nell'avvio automatico, solo se era open-surround ad averlo tolto.
pub fn restore_vsm_autostart(settings: &Path, verbose: bool) -> Result<bool> {
    let mark = marker(&state_dir(settings));
    let Ok(marked) = std::fs::read_to_string(&mark) else { return Ok(false) };
    let path = PathBuf::from(marked.trim());
    let _ = std::fs::remove_file(&mark);
    if !path.is_file() {
        return Ok(false);
    }
    let text = std::fs::read_to_string(&path).with_context(|| format!("lettura di {}", path.display()))?;
    if !has_hidden(&text) {
        return Ok(false);
    }
    std::fs::write(&path, set_hidden(&text, false)).with_context(|| format!("scrittura di {}", path.display()))?;
    if verbose {
        eprintln!("[vsm] rimesso nell'avvio automatico: {}", path.display());
    }
    Ok(true)
}

/// Il `.desktop` ha `Hidden=true`?
fn has_hidden(text: &str) -> bool {
    text.lines().any(|l| match key_value(l) {
        Some(("Hidden", v)) => matches!(v, "true" | "1"),
        _ => false,
    })
}

/// La chiave e il valore di una riga `Chiave=valore`, con gli spazi attorno a `=` tolti. Le
/// righe di commento e di sezione danno `None`.
fn key_value(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
        return None;
    }
    let (k, v) = line.split_once('=')?;
    Some((k.trim(), v.trim()))
}

/// Mette `Hidden=true|false` nel `.desktop`, sostituendo la riga se c'è e aggiungendola in fondo
/// altrimenti. Un `Hidden=true` esplicito è ciò che i desktop environment leggono per saltare la
/// voce: è il modo supportato di disattivare un file di autostart senza cancellarlo.
fn set_hidden(text: &str, hidden: bool) -> String {
    let value = if hidden { "true" } else { "false" };
    let mut out = String::with_capacity(text.len() + 16);
    let mut done = false;
    for line in text.lines() {
        if matches!(key_value(line), Some(("Hidden", _))) {
            if !done {
                out.push_str(&format!("Hidden={value}\n"));
                done = true;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !done {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("Hidden={value}\n"));
    }
    out
}

/// Abilita o disabilita il servizio utente `open-surround`. Non passa da `sudo`: è un servizio
/// utente. `true` se il comando è riuscito.
pub fn set_autostart(on: bool) -> Result<()> {
    let verb = if on { "enable" } else { "disable" };
    let out = Command::new("systemctl")
        .args(["--user", verb, "open-surround.service"])
        .output()
        .context("esecuzione di systemctl")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("systemctl --user {verb} open-surround.service: {}", err.trim());
    }
    Ok(())
}

/// Il servizio è abilitato all'avvio?
pub fn autostart_enabled() -> bool {
    Command::new("systemctl")
        .args(["--user", "is-enabled", "open-surround.service"])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "enabled")
        .unwrap_or(false)
}

/// Il servizio sta girando adesso?
pub fn service_running() -> bool {
    Command::new("systemctl")
        .args(["--user", "is-active", "open-surround.service"])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "active")
        .unwrap_or(false)
}

/// L'unità `open-surround.service` esiste (installata)? Senza di lei non c'è niente da avviare:
/// il nodo è partito a mano, e la finestra non deve provare a gestirlo.
pub fn service_known() -> bool {
    Command::new("systemctl")
        .args(["--user", "cat", "open-surround.service"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Avvia il servizio (e con lui il nodo), se non è già in moto. `Ok(true)` se il comando è
/// andato a buon fine.
///
/// Serve alla finestra: dopo "完全退出" il servizio è fermo, e senza questo la finestra riaperta
/// dal menu resterebbe a dire "节点未运行" senza modo di ripartire.
pub fn start_service() -> Result<()> {
    let out = Command::new("systemctl")
        .args(["--user", "start", "open-surround.service"])
        .output()
        .context("esecuzione di systemctl")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("systemctl --user start open-surround.service: {}", err.trim());
    }
    Ok(())
}

/// Ferma il servizio (e con lui il nodo).
pub fn stop_service() -> Result<()> {
    let out = Command::new("systemctl")
        .args(["--user", "stop", "open-surround.service"])
        .output()
        .context("esecuzione di systemctl")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("systemctl --user stop open-surround.service: {}", err.trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_riga() {
        let base = "[Desktop Entry]\nName=Virtual Surround\nType=Application\nExec=vsm\n";
        let off = set_hidden(base, true);
        assert!(has_hidden(&off));
        assert!(off.contains("Exec=vsm\n"), "{off}");
        assert_eq!(off.matches("Hidden=").count(), 1);
        // Idempotente e reversibile.
        let again = set_hidden(&off, true);
        assert_eq!(again, off);
        let back = set_hidden(&off, false);
        assert!(!has_hidden(&back));
        assert!(back.contains("Hidden=false"));
        // Un `Hidden=false` già presente non conta come disattivato.
        assert!(!has_hidden(&set_hidden(base, false)));
        assert!(has_hidden("Hidden=true\n"));
        assert!(has_hidden("Hidden = 1\n"));
        assert!(!has_hidden("Hidden=false\n"));
    }

    #[test]
    fn processo_vsm() {
        // Nessun VSM in questo ambiente di prova: la funzione risponde senza errori.
        let _ = vsm_pids();
        // Il confronto è per prefisso: `comm` del kernel è troncato a 15 caratteri.
        assert!("virtual-surroun".starts_with(VSM_PROCESS));
        assert_eq!(VSM_PROCESS, "virtual-surrou");
        assert!(VSM_CMDLINE.starts_with(VSM_PROCESS));
    }
}
