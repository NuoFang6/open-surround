//! Icona nella barra di stato (StatusNotifierItem su D-Bus): stato del nodo a colpo d'occhio e
//! uscita completa senza passare dalla finestra.
//!
//! La finestra resta il posto dove si cambia tutto; l'icona serve a due cose che la finestra non
//! fa bene: mostrare che il nodo sta girando quando la finestra è chiusa, e chiudere tutto (nodo
//! compreso) con una voce sola. "Esci" ferma il servizio `open-surround`, che è ciò che tiene in
//! vita il nodo: senza il servizio non ci sono sink virtuali né elaborazione.
//!
//! Il menu si ricostruisce a ogni apertura leggendo lo stato del nodo dal socket, quindi non ha
//! una copia da tenere aggiornata. Tutto il lavoro di rete/D-Bus sta nel thread dell'icona; la
//! finestra riceve i comandi da un canale.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::MenuItem;
use os_profiles::control::{self, Reply};
use os_profiles::settings::Settings;

/// Un comando che l'icona manda alla finestra.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    /// Mostra la finestra (portandola davanti).
    Show,
    /// Cambia l'interruttore generale dell'elaborazione.
    ToggleDolby,
    /// Esci da tutto: finestra e servizio.
    Quit,
}

/// Lo stato che l'icona mostra, letto dal nodo.
#[derive(Clone, Debug, Default)]
pub struct TrayState {
    /// Il nodo risponde.
    pub running: bool,
    /// Elaborazione Dolby accesa.
    pub dolby: bool,
    /// Profilo attivo (per il menu).
    pub profile: String,
    /// Dispositivo su cui suona l'uscita, se il nodo lo dice.
    pub device: Option<String>,
}

/// L'icona: legge lo stato a ogni apertura del menu.
struct Tray {
    socket: PathBuf,
    settings: PathBuf,
    actions: Sender<TrayAction>,
    /// Ultimo stato letto, per l'etichetta dell'icona.
    state: Arc<Mutex<TrayState>>,
}

impl Tray {
    fn read_state(&self) -> TrayState {
        let mut state = TrayState { profile: "-".into(), ..TrayState::default() };
        match control::send(&self.socket, "stato") {
            Ok(Reply::Ok(text)) => {
                state.running = true;
                state.dolby = control::parse_on_off(control::field(&text, "dolby").unwrap_or("on")).unwrap_or(true);
                if let Some(p) = control::field(&text, "profilo") {
                    state.profile = p.to_string();
                }
                // `dispositivo` arriva dal nodo che ha la calibrazione per dispositivo: un nodo
                // più vecchio non lo manda, e la riga resta fuori dal riepilogo.
                state.device = control::field(&text, "dispositivo").filter(|d| *d != "-").map(str::to_string);
            }
            _ => {
                // Il nodo non risponde: lo stato dell'interruttore viene dal file.
                state.dolby = Settings::load(&self.settings).map(|s| s.dolby()).unwrap_or(true);
            }
        }
        state
    }

    fn summary(&self, s: &TrayState) -> String {
        if !s.running {
            return "open-surround: non in esecuzione".to_string();
        }
        let mode = if s.dolby { "Dolby acceso" } else { "Dolby spento" };
        match &s.device {
            Some(d) => format!("open-surround: {mode} · {} · {d}", s.profile),
            None => format!("open-surround: {mode} · {}", s.profile),
        }
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "open-surround".into()
    }

    fn title(&self) -> String {
        "open-surround".into()
    }

    fn icon_name(&self) -> String {
        // Il tema delle icone ha questa; l'assenza non è un problema (l'icona è testuale).
        "audio-headphones".into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let state = self.read_state();
        if let Ok(mut slot) = self.state.lock() {
            *slot = state.clone();
        }
        ksni::ToolTip { title: "open-surround".into(), description: self.summary(&state), ..Default::default() }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.actions.send(TrayAction::Show);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let state = self.read_state();
        if let Ok(mut slot) = self.state.lock() {
            *slot = state.clone();
        }
        let summary = self.summary(&state);
        let toggle = if state.dolby { "Spegni Dolby" } else { "Accendi Dolby" };
        vec![
            MenuItem::Standard(ksni::menu::StandardItem { label: summary, enabled: false, ..Default::default() }),
            MenuItem::Separator,
            MenuItem::Standard(ksni::menu::StandardItem {
                label: "Apri la finestra".into(),
                activate: Box::new(|t: &mut Tray| {
                    let _ = t.actions.send(TrayAction::Show);
                }),
                ..Default::default()
            }),
            MenuItem::Standard(ksni::menu::StandardItem {
                label: toggle.into(),
                enabled: state.running,
                activate: Box::new(|t: &mut Tray| {
                    let _ = t.actions.send(TrayAction::ToggleDolby);
                }),
                ..Default::default()
            }),
            MenuItem::Separator,
            MenuItem::Standard(ksni::menu::StandardItem {
                label: "Esci".into(),
                activate: Box::new(|t: &mut Tray| {
                    let _ = t.actions.send(TrayAction::Quit);
                }),
                ..Default::default()
            }),
        ]
    }
}

/// L'icona avviata, con il canale dei comandi verso la finestra.
pub struct TrayHandle {
    handle: Handle<Tray>,
    actions: std::sync::mpsc::Receiver<TrayAction>,
}

/// Avvia l'icona. Un errore (nessun servizio SNI nel desktop, D-Bus assente) non è fatale: la
/// finestra funziona lo stesso, solo senza icona.
pub fn start(socket: PathBuf, settings: PathBuf) -> Option<TrayHandle> {
    let (tx, rx) = channel();
    let tray = Tray { socket, settings, actions: tx, state: Arc::new(Mutex::new(TrayState::default())) };
    match tray.spawn() {
        Ok(handle) => Some(TrayHandle { handle, actions: rx }),
        Err(e) => {
            eprintln!("icona nella barra di stato non avviata: {e}");
            None
        }
    }
}

impl TrayHandle {
    /// Il nodo è cambiato: l'icona rilegge lo stato alla prossima apertura. `update` sveglia il
    /// servizio D-Bus perché rilegga proprietà e tooltip.
    pub fn refresh(&self) {
        let _ = self.handle.update(|t| {
            if let Ok(mut s) = t.state.lock() {
                *s = t.read_state();
            }
        });
    }

    /// I comandi arrivati dall'icona dopo l'ultima chiamata.
    pub fn poll(&self) -> Vec<TrayAction> {
        self.actions.try_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn riepilogo() {
        let (tx, _rx) = channel();
        let t = Tray {
            socket: PathBuf::from("/nonexistent"),
            settings: PathBuf::from("/nonexistent"),
            actions: tx,
            state: Arc::new(Mutex::new(TrayState::default())),
        };
        let stopped = TrayState::default();
        assert!(t.summary(&stopped).contains("non in esecuzione"));
        let on = TrayState { running: true, dolby: true, profile: "music:balanced".into(), device: Some("bluez_output.X".into()) };
        let s = t.summary(&on);
        assert!(s.contains("Dolby acceso") && s.contains("music:balanced") && s.contains("bluez_output.X"), "{s}");
        // Un nodo senza il campo del dispositivo: il riepilogo non lascia un separatore appeso.
        let unknown = TrayState { device: None, ..on.clone() };
        let s = t.summary(&unknown);
        assert!(s.ends_with("music:balanced"), "{s}");
        let off = TrayState { dolby: false, ..on };
        assert!(t.summary(&off).contains("Dolby spento"));
    }
}
