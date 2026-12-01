//! La copia su più dispositivi su Windows, dal lato della finestra (doc 12.18, W3).
//!
//! Su Windows non c'è un nodo: l'elaborazione è di Dolby Access sull'uscita predefinita, e le
//! copie le fa il processo di fondo `os-mirror-serve`, che legge la scelta dal file delle
//! impostazioni. La finestra qui:
//! - legge i dispositivi presenti e l'uscita predefinita (WASAPI), per le righe della pagina;
//! - legge il file di stato del processo, per le note e la riga in fondo;
//! - dopo ogni salvataggio applica la scelta (D8): con almeno una copia mette l'avvio
//!   all'accesso e avvia il processo se non gira; senza copie toglie l'avvio all'accesso (il
//!   processo esce da solo).

use std::path::PathBuf;

use os_mirror::plan::Device;
use os_mirror::status::{self, Status};
use os_mirror::{autostart, wasapi};
use os_profiles::outputs::Choice;
use os_profiles::settings::default_path;

pub struct Copies {
    /// I dispositivi di uscita attivi e l'uscita predefinita, all'ultima lettura.
    pub present: Vec<Device>,
    pub main_id: Option<String>,
    /// L'ultimo stato del processo di fondo (None: nessun file).
    pub status: Option<Status>,
    /// Un problema della finestra con il processo (eseguibile mancante, registro), da mostrare.
    pub problem: String,
    settings: PathBuf,
}

impl Copies {
    pub fn new(settings: PathBuf) -> Copies {
        let problem = match wasapi::com_init_ui() {
            Ok(()) => String::new(),
            Err(e) => format!("COM: {e:#}"),
        };
        let mut c = Copies { present: Vec::new(), main_id: None, status: None, problem, settings };
        c.poll();
        c
    }

    fn default_settings(&self) -> bool {
        default_path().is_ok_and(|p| p == self.settings)
    }

    /// Rilegge dispositivi, uscita predefinita e stato del processo.
    pub fn poll(&mut self) {
        if let Ok(list) = wasapi::endpoints() {
            self.present = list.into_iter().map(|e| Device::new(e.id, e.name)).collect();
        }
        self.main_id = wasapi::default_endpoint_id().ok();
        self.status = Status::load(&status::path_next_to(&self.settings)).ok();
    }

    /// Lo stato del processo, se è recente.
    pub fn fresh_status(&self) -> Option<&Status> {
        self.status.as_ref().filter(|s| s.is_fresh(status::now_unix()))
    }

    /// Il nome dell'uscita predefinita.
    pub fn main_name(&self) -> Option<&str> {
        let id = self.main_id.as_deref()?;
        self.present.iter().find(|d| d.id == id).map(|d| d.name.as_str())
    }

    /// Applica la scelta salvata (D8).
    pub fn apply(&mut self, choice: &Choice) {
        self.problem.clear();
        // L'avvio all'accesso vale solo per il file di default (con --settings si prova senza
        // toccare il registro).
        let default = self.default_settings();
        if choice.devices().is_empty() {
            if default {
                if let Err(e) = autostart::set(None) {
                    self.problem = format!("Avvio all'accesso non tolto: {e:#}");
                }
            }
            return;
        }
        let exe = match autostart::serve_exe() {
            Ok(exe) => exe,
            Err(e) => {
                self.problem = format!("{e:#}");
                return;
            }
        };
        if default {
            if let Err(e) = autostart::set(Some(&exe)) {
                self.problem = format!("Avvio all'accesso non registrato: {e:#}");
            }
        }
        if self.fresh_status().is_none() {
            let settings = (!default).then_some(self.settings.as_path());
            if let Err(e) = autostart::spawn(&exe, settings) {
                self.problem = format!("{e:#}");
            }
        }
    }
}
