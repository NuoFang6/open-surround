//! Quali copie devono girare (doc 12.18, W3): la logica del processo di fondo
//! `os-mirror-serve`, senza WASAPI, provata ovunque.
//!
//! Su Windows le spunte della pagina "Uscita" scelgono i dispositivi che ricevono una copia; il
//! principale è l'uscita predefinita di Windows, dove Dolby Access elabora, e suona sempre (D6).
//! Le copie da far girare sono quindi i dispositivi scelti, presenti e diversi dal principale. Un
//! dispositivo scelto ma assente resta nella scelta ed entra da solo quando compare; uno la cui
//! riproduzione si ferma con un errore si riprova dopo un'attesa che cresce ([`Backoff`]).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Un dispositivo di uscita: l'identificativo dell'endpoint e il nome che mostra Windows.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
}

impl Device {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Device {
        Device { id: id.into(), name: name.into() }
    }
}

/// Che cosa deve girare.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Il principale (None: Windows non ha un'uscita predefinita).
    pub main: Option<Device>,
    /// Le copie da far girare, in ordine di identificativo.
    pub copies: Vec<Device>,
}

impl Plan {
    /// Niente da far girare.
    pub fn is_idle(&self) -> bool {
        self.main.is_none() || self.copies.is_empty()
    }
}

/// Come sta un dispositivo scelto.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// La copia gira (o deve girare).
    Active,
    /// Non è fra i dispositivi attivi (spento, scollegato, disattivato).
    Absent,
    /// È il principale: suona già, niente copia.
    Main,
    /// La riproduzione si è fermata con un errore: si riprova più tardi.
    Retrying,
}

/// Le copie da far girare: dispositivi scelti (`chosen`, identificativi), presenti e diversi dal
/// principale, esclusi quelli in attesa di un nuovo tentativo. Restituisce anche lo stato di ogni
/// dispositivo scelto, nell'ordine di `chosen`.
pub fn plan(chosen: &[String], present: &[Device], main_id: Option<&str>, retrying: &dyn Fn(&str) -> bool) -> (Plan, Vec<State>) {
    let main = main_id.and_then(|id| present.iter().find(|d| d.id == id)).cloned();
    let mut copies = Vec::new();
    let mut states = Vec::new();
    for id in chosen {
        let state = match present.iter().find(|d| &d.id == id) {
            None => State::Absent,
            Some(_) if main.as_ref().is_some_and(|m| &m.id == id) => State::Main,
            Some(_) if retrying(id) => State::Retrying,
            Some(d) => {
                if main.is_some() {
                    copies.push(d.clone());
                }
                State::Active
            }
        };
        states.push(state);
    }
    copies.sort();
    copies.dedup_by(|a, b| a.id == b.id);
    (Plan { main, copies }, states)
}

/// Attesa prima di riprovare un dispositivo la cui riproduzione si è fermata con un errore:
/// raddoppia a ogni errore, da [`Backoff::FIRST`] a [`Backoff::MAX`] secondi, e si azzera dopo
/// [`Backoff::HEALTHY`] secondi di copia senza errori. I tempi sono secondi di un orologio
/// qualsiasi.
#[derive(Default)]
pub struct Backoff {
    /// Per dispositivo: fino a quando aspettare e l'attesa dell'ultimo errore.
    waits: HashMap<String, (f64, f64)>,
    /// Da quando gira senza errori.
    since: HashMap<String, f64>,
}

impl Backoff {
    pub const FIRST: f64 = 2.0;
    pub const MAX: f64 = 60.0;
    pub const HEALTHY: f64 = 30.0;

    /// La riproduzione su `id` si è fermata con un errore.
    pub fn failed(&mut self, id: &str, now: f64) {
        let wait = match self.waits.get(id) {
            Some(&(_, w)) => (w * 2.0).min(Self::MAX),
            None => Self::FIRST,
        };
        self.waits.insert(id.to_string(), (now + wait, wait));
        self.since.remove(id);
    }

    /// La copia su `id` gira: dopo [`Backoff::HEALTHY`] secondi l'attesa si azzera.
    pub fn running(&mut self, id: &str, now: f64) {
        let since = *self.since.entry(id.to_string()).or_insert(now);
        if now - since >= Self::HEALTHY {
            self.waits.remove(id);
        }
    }

    /// `id` è in attesa del prossimo tentativo.
    pub fn waiting(&self, id: &str, now: f64) -> bool {
        self.waits.get(id).is_some_and(|&(until, _)| now < until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str) -> Device {
        Device::new(id, format!("nome {id}"))
    }

    fn ids(p: &Plan) -> Vec<&str> {
        p.copies.iter().map(|d| d.id.as_str()).collect()
    }

    #[test]
    fn scelti_presenti_e_diversi_dal_principale() {
        let present = [dev("cuffie"), dev("casse"), dev("ottica")];
        let chosen: Vec<String> = ["ottica", "bluetooth", "cuffie", "casse"].map(String::from).to_vec();
        let (p, states) = plan(&chosen, &present, Some("cuffie"), &|_| false);
        assert_eq!(p.main, Some(dev("cuffie")));
        assert_eq!(ids(&p), ["casse", "ottica"], "in ordine, senza il principale né l'assente");
        assert_eq!(states, [State::Active, State::Absent, State::Main, State::Active]);
        assert!(!p.is_idle());
    }

    #[test]
    fn nessuna_scelta_o_nessun_principale() {
        let present = [dev("cuffie"), dev("casse")];
        let (p, states) = plan(&[], &present, Some("cuffie"), &|_| false);
        assert!(p.is_idle() && states.is_empty());
        // Senza uscita predefinita (o con una che non è fra le attive) non si copia niente.
        let chosen = vec!["casse".to_string()];
        let (p, states) = plan(&chosen, &present, None, &|_| false);
        assert!(p.is_idle() && p.copies.is_empty());
        assert_eq!(states, [State::Active]);
        let (p, _) = plan(&chosen, &present, Some("sparito"), &|_| false);
        assert!(p.main.is_none() && p.is_idle());
    }

    #[test]
    fn cambio_del_principale() {
        let present = [dev("cuffie"), dev("casse")];
        let chosen = vec!["casse".to_string(), "cuffie".to_string()];
        let (p, _) = plan(&chosen, &present, Some("cuffie"), &|_| false);
        assert_eq!(ids(&p), ["casse"]);
        // L'utente sceglie le casse come uscita predefinita in Windows: ora la copia va alle cuffie.
        let (p, states) = plan(&chosen, &present, Some("casse"), &|_| false);
        assert_eq!(p.main, Some(dev("casse")));
        assert_eq!(ids(&p), ["cuffie"]);
        assert_eq!(states, [State::Main, State::Active]);
    }

    #[test]
    fn dispositivo_in_attesa_di_riprova() {
        let present = [dev("cuffie"), dev("casse"), dev("ottica")];
        let chosen = vec!["casse".to_string(), "ottica".to_string()];
        let (p, states) = plan(&chosen, &present, Some("cuffie"), &|id| id == "ottica");
        assert_eq!(ids(&p), ["casse"]);
        assert_eq!(states, [State::Active, State::Retrying]);
    }

    #[test]
    fn attesa_che_raddoppia_e_si_azzera() {
        let mut b = Backoff::default();
        assert!(!b.waiting("x", 0.0));
        b.failed("x", 0.0);
        assert!(b.waiting("x", 1.9) && !b.waiting("x", 2.0), "prima attesa 2 s");
        b.failed("x", 2.0);
        assert!(b.waiting("x", 5.9) && !b.waiting("x", 6.0), "poi 4 s");
        for _ in 0..10 {
            b.failed("x", 10.0);
        }
        assert!(b.waiting("x", 69.9) && !b.waiting("x", 70.0), "al più 60 s");
        // Gira senza errori per 30 s: al prossimo errore si riparte da 2 s.
        b.running("x", 100.0);
        b.running("x", 129.0);
        b.failed("x", 129.5);
        assert!(b.waiting("x", 129.5 + 59.9), "a 29 s senza errori non è ancora azzerata: resta 60 s");
        b.running("x", 200.0);
        b.running("x", 230.0);
        b.failed("x", 230.0);
        assert!(!b.waiting("x", 232.0), "azzerata dopo 30 s senza errori: di nuovo 2 s");
        // Gli altri dispositivi non ne risentono.
        assert!(!b.waiting("y", 230.0));
    }
}
