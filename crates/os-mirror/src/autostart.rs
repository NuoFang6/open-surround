//! Avvio all'accesso del processo di fondo (doc 12.18, W3, D8): la voce
//! `open-surround-mirror` in `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, per l'utente
//! corrente, senza privilegi di amministratore. La mette e la toglie la finestra, secondo la
//! scelta: con almeno una copia c'è, senza copie no.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};

const KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE: PCWSTR = w!("open-surround-mirror");
/// Il processo di fondo, accanto alla finestra.
pub const SERVE_EXE: &str = "os-mirror-serve.exe";

/// Il processo di fondo accanto all'eseguibile che chiama.
pub fn serve_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe()?.with_file_name(SERVE_EXE);
    if !exe.is_file() {
        bail!("{} non trovato accanto alla finestra ({})", SERVE_EXE, exe.display());
    }
    Ok(exe)
}

/// Il comando della voce per `exe`, tra virgolette.
pub fn command_for(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

fn check(e: WIN32_ERROR, what: &str) -> Result<()> {
    if e.0 != 0 {
        bail!("{what}: errore {}", e.0);
    }
    Ok(())
}

/// Il comando registrato adesso (None: nessuna voce).
pub fn current() -> Result<Option<String>> {
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let e = unsafe { RegGetValueW(HKEY_CURRENT_USER, KEY, VALUE, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) };
    if e == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check(e, "lettura dell'avvio all'accesso")?;
    let len = (size as usize / 2).saturating_sub(1);
    Ok(Some(String::from_utf16_lossy(&buf[..len.min(buf.len())])))
}

/// Mette (con `Some(exe)`) o toglie la voce. Non tocca il registro se è già così.
pub fn set(exe: Option<&Path>) -> Result<()> {
    let want = exe.map(command_for);
    if current()? == want {
        return Ok(());
    }
    match want {
        Some(cmd) => {
            let wide: Vec<u16> = cmd.encode_utf16().chain([0]).collect();
            let e = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, KEY, VALUE, REG_SZ.0, Some(wide.as_ptr().cast()), (wide.len() * 2) as u32) };
            check(e, "avvio all'accesso")
        }
        None => {
            let e = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, VALUE) };
            if e == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            check(e, "tolta dell'avvio all'accesso")
        }
    }
}

/// Avvia il processo di fondo, staccato dalla finestra (se ne gira già uno, il nuovo esce da
/// solo). `settings`: il file delle impostazioni, se non è quello di default.
pub fn spawn(exe: &Path, settings: Option<&Path>) -> Result<()> {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let mut cmd = std::process::Command::new(exe);
    if let Some(s) = settings {
        cmd.arg("--settings").arg(s);
    }
    cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    cmd.spawn().with_context(|| format!("avvio di {}", exe.display()))?;
    Ok(())
}
