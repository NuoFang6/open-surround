//! os-mirror-serve: il processo di fondo della copia su più dispositivi, su Windows (doc 12.18,
//! passo W3).
//!
//! Legge la scelta delle uscite dal file delle impostazioni di open-surround (lo stesso della
//! finestra: `%APPDATA%\open-surround\settings.json`) e copia l'uscita predefinita di Windows,
//! dove Dolby Access elabora, sui dispositivi scelti. Segue da solo:
//! - i cambi della scelta (rilegge il file quando cambia);
//! - i dispositivi che compaiono e scompaiono, e il cambio dell'uscita predefinita (rilegge
//!   l'elenco ogni 2 s);
//! - una riproduzione che si ferma con un errore (la riprova con un'attesa che cresce).
//!
//! Scrive il suo stato in `mirror-status.json` e un log in `mirror.log`, accanto alle
//! impostazioni. Esce da solo quando la scelta non ha più dispositivi. Ne gira uno solo per
//! utente: un secondo avvio esce subito. Non apre finestre né console: lo avvia la finestra, e
//! all'accesso la voce `open-surround-mirror` in `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//!
//! Uso:
//!   os-mirror-serve [--settings <file>]

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("os-mirror-serve funziona solo su Windows");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    if let Err(e) = serve::main() {
        serve::log(&format!("errore: {e:#}"));
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod serve {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant, SystemTime};

    use anyhow::{Context, Result};
    use os_mirror::plan::{self, Backoff, Device, Plan, State};
    use os_mirror::session::{Options, Session};
    use os_mirror::status::{self, DeviceStatus, Status};
    use os_mirror::wasapi;
    use os_profiles::settings::{default_path, Settings};
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    /// Ogni quanto si guarda la scelta e lo stato delle copie.
    const TICK: Duration = Duration::from_millis(500);
    /// Ogni quanto si rilegge l'elenco dei dispositivi e l'uscita predefinita.
    const DEVICES_EVERY: Duration = Duration::from_secs(2);
    /// Oltre questa dimensione il log riparte da zero all'avvio.
    const LOG_MAX: u64 = 1 << 20;

    static LOG: OnceLock<PathBuf> = OnceLock::new();

    /// Una riga nel log, con l'ora.
    pub fn log(line: &str) {
        let Some(path) = LOG.get() else { return };
        let secs = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{secs} {line}");
        }
    }

    fn settings_path() -> Result<PathBuf> {
        let mut it = std::env::args().skip(1);
        let mut path = None;
        while let Some(flag) = it.next() {
            match flag.as_str() {
                "--settings" => path = Some(PathBuf::from(it.next().context("manca il valore di --settings")?)),
                _ => anyhow::bail!("opzione sconosciuta: {flag}"),
            }
        }
        path.map_or_else(default_path, Ok)
    }

    fn modified(path: &Path) -> Option<SystemTime> {
        std::fs::metadata(path).and_then(|m| m.modified()).ok()
    }

    /// I dispositivi scelti: identificativo e nome salvato.
    fn chosen(s: &Settings) -> Vec<(String, String)> {
        s.outputs().devices().iter().map(|d| (d.name.clone(), d.description.clone())).collect()
    }

    pub fn main() -> Result<()> {
        let settings_path = settings_path()?;
        if let Some(dir) = settings_path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let log_path = settings_path.with_file_name("mirror.log");
        if std::fs::metadata(&log_path).is_ok_and(|m| m.len() > LOG_MAX) {
            let _ = std::fs::remove_file(&log_path);
        }
        let _ = LOG.set(log_path);
        let status_path = status::path_next_to(&settings_path);

        // Un solo processo per utente: il mutex resta finché il processo vive.
        let _mutex = unsafe { CreateMutexW(None, true, w!("Local\\open-surround-mirror"))? };
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            log("un altro os-mirror-serve è già in esecuzione: esco");
            return Ok(());
        }
        wasapi::com_init()?;
        log(&format!("avvio, versione {}, impostazioni {}", env!("CARGO_PKG_VERSION"), settings_path.display()));

        let mut settings_mtime = None;
        let mut wanted: Vec<(String, String)> = Vec::new();
        let mut settings_error = String::new();
        let mut present: Vec<Device> = Vec::new();
        let mut main_id: Option<String> = None;
        let mut devices_at: Option<Instant> = None;
        let mut status_at: Option<Instant> = None;
        let mut session: Option<Session> = None;
        let mut backoff = Backoff::default();
        let mut messages: std::collections::HashMap<String, String> = Default::default();
        // Le copie fermate di questa sessione già contate (si azzera a ogni sessione nuova).
        let mut handled: std::collections::HashSet<String> = Default::default();
        let clock = Instant::now();

        loop {
            let now = clock.elapsed().as_secs_f64();
            // La scelta, quando il file cambia.
            let mtime = modified(&settings_path);
            if mtime != settings_mtime || settings_mtime.is_none() {
                settings_mtime = mtime;
                match Settings::load(&settings_path) {
                    Ok(s) => {
                        let new = chosen(&s);
                        if new != wanted {
                            log(&format!("scelta: {}", if new.is_empty() { "nessun dispositivo".to_string() } else { new.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(", ") }));
                        }
                        wanted = new;
                        settings_error.clear();
                    }
                    // Un file illeggibile (anche scritto a metà): si tiene la scelta di prima.
                    Err(e) => settings_error = format!("impostazioni illeggibili: {e:#}"),
                }
            }
            if wanted.is_empty() && settings_error.is_empty() {
                log("nessun dispositivo scelto: esco");
                drop(session.take());
                let _ = std::fs::remove_file(&status_path);
                return Ok(());
            }
            // Dispositivi e uscita predefinita.
            if devices_at.is_none_or(|t| t.elapsed() >= DEVICES_EVERY) {
                devices_at = Some(Instant::now());
                match wasapi::endpoints() {
                    Ok(list) => present = list.into_iter().map(|e| Device::new(e.id, e.name)).collect(),
                    Err(e) => log(&format!("elenco dei dispositivi: {e:#}")),
                }
                let id = wasapi::default_endpoint_id().ok();
                if id != main_id {
                    log(&format!("principale: {}", id.as_deref().and_then(|id| present.iter().find(|d| d.id == id)).map_or("nessuno", |d| d.name.as_str())));
                    main_id = id;
                }
            }
            // Le copie che si sono fermate.
            if let Some(s) = session.as_mut() {
                s.update();
                for c in s.copies() {
                    match c.error() {
                        Some(e) if !handled.contains(&c.id) => {
                            handled.insert(c.id.clone());
                            log(&format!("copia su {} fermata: {e}", c.name));
                            backoff.failed(&c.id, now);
                            messages.insert(c.id.clone(), e.to_string());
                        }
                        Some(_) => {}
                        None => {
                            backoff.running(&c.id, now);
                            messages.remove(&c.id);
                        }
                    }
                }
                if let Some(e) = s.capture_error() {
                    log(&format!("cattura del principale fermata: {e}"));
                    backoff.failed(&s.main_id, now);
                    messages.insert(s.main_id.clone(), e.to_string());
                    session = None;
                }
            }
            // Che cosa deve girare.
            let ids: Vec<String> = wanted.iter().map(|(id, _)| id.clone()).collect();
            let (mut target, states) = plan::plan(&ids, &present, main_id.as_deref(), &|id| backoff.waiting(id, now));
            if target.main.as_ref().is_some_and(|m| backoff.waiting(&m.id, now)) {
                target = Plan { main: target.main, copies: Vec::new() };
            }
            let running = session.as_ref().map(|s| (s.main_id.clone(), s.copies().iter().filter(|c| c.running()).map(|c| c.id.clone()).collect::<Vec<_>>()));
            let wanted_now = (!target.is_idle()).then(|| (target.main.as_ref().unwrap().id.clone(), target.copies.iter().map(|d| d.id.clone()).collect::<Vec<_>>()));
            if running != wanted_now {
                drop(session.take());
                handled.clear();
                if let Some(main) = &target.main {
                    if !target.copies.is_empty() {
                        session = start(main, &target.copies, &mut backoff, &mut messages, now);
                    }
                }
            }
            // Lo stato, per la finestra.
            if status_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(status::INTERVAL_SECONDS)) {
                status_at = Some(Instant::now());
                let devices = wanted
                    .iter()
                    .zip(&states)
                    .map(|((id, name), &state)| {
                        let name = present.iter().find(|d| &d.id == id).map_or(name.clone(), |d| d.name.clone());
                        let message = if state == State::Retrying { messages.get(id).cloned().unwrap_or_default() } else { String::new() };
                        DeviceStatus { id: id.clone(), name, state, message }
                    })
                    .collect();
                let error = if !settings_error.is_empty() {
                    settings_error.clone()
                } else {
                    target.main.as_ref().and_then(|m| messages.get(&m.id)).filter(|_| target.main.as_ref().is_some_and(|m| backoff.waiting(&m.id, now))).map(|e| format!("cattura del principale: {e}")).unwrap_or_default()
                };
                let st = Status { pid: std::process::id(), updated: status::now_unix(), main: target.main.clone(), devices, error };
                if let Err(e) = st.save(&status_path) {
                    log(&format!("stato: {e:#}"));
                }
            }
            std::thread::sleep(TICK);
        }
    }

    /// Fa partire una sessione. Prima prova ogni copia da sola (un dispositivo che non risponde
    /// va in attesa e non blocca gli altri).
    fn start(main: &Device, copies: &[Device], backoff: &mut Backoff, messages: &mut std::collections::HashMap<String, String>, now: f64) -> Option<Session> {
        let rate = match wasapi::format_of(&main.id) {
            Ok(f) => f.rate,
            Err(e) => {
                let e = wasapi::describe(&e);
                log(&format!("principale {}: {e}", main.name));
                backoff.failed(&main.id, now);
                messages.insert(main.id.clone(), e);
                return None;
            }
        };
        let ok: Vec<(String, String)> = copies
            .iter()
            .filter(|d| match wasapi::period_of(&d.id, rate) {
                Ok(_) => true,
                Err(e) => {
                    let e = wasapi::describe(&e);
                    log(&format!("copia su {}: {e}", d.name));
                    backoff.failed(&d.id, now);
                    messages.insert(d.id.clone(), e);
                    false
                }
            })
            .map(|d| (d.id.clone(), d.name.clone()))
            .collect();
        if ok.is_empty() {
            return None;
        }
        match Session::start((&main.id, &main.name), &ok, Options::default()) {
            Ok(s) => {
                log(&format!("copia di {} su {}", main.name, ok.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(", ")));
                Some(s)
            }
            Err(e) => {
                let e = wasapi::describe(&e);
                log(&format!("avvio della copia: {e}"));
                backoff.failed(&main.id, now);
                messages.insert(main.id.clone(), e);
                None
            }
        }
    }
}
