//! Conversioni fra [`Settings`] e i valori mostrati dalla finestra, senza Slint (testabili).

use std::time::{Duration, Instant};

use os_profiles::model::{Ieq, GEQ_SLIDERS_HZ};
use os_profiles::outputs::{Choice, Listing, Output, Routing};
use os_profiles::settings::Kind;

/// Nomi dei profili come nell'app, nell'ordine di [`Kind::ALL`].
pub const PROFILE_NAMES: [&str; 7] = ["Gaming", "Film", "Musica", "Voce", "Personalizzato 1", "Personalizzato 2", "Personalizzato 3"];

/// Preset IEQ nell'ordine in cui l'app li mostra (indice dei pulsanti).
pub const IEQ_ORDER: [Ieq; 4] = [Ieq::Detailed, Ieq::Balanced, Ieq::Warm, Ieq::Off];

pub fn kind_index(kind: Kind) -> i32 {
    Kind::ALL.iter().position(|&k| k == kind).unwrap() as i32
}

pub fn kind_at(i: i32) -> Option<Kind> {
    usize::try_from(i).ok().and_then(|i| Kind::ALL.get(i).copied())
}

pub fn ieq_index(ieq: Ieq) -> i32 {
    IEQ_ORDER.iter().position(|&x| x == ieq).unwrap() as i32
}

pub fn ieq_at(i: i32) -> Option<Ieq> {
    usize::try_from(i).ok().and_then(|i| IEQ_ORDER.get(i).copied())
}

/// Etichette degli slider del GEQ: 32, 64, …, 1k, …, 16k.
pub fn band_labels() -> [String; 10] {
    GEQ_SLIDERS_HZ.map(|hz| if hz >= 1000 { format!("{}k", hz / 1000) } else { hz.to_string() })
}

/// Valore di uno slider (float della finestra) in 1/16 dB intero.
pub fn slider_value(v: f32) -> i32 {
    v.round() as i32
}

/// Una riga della sezione "Uscita" (doc 12.18).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputLine {
    pub name: String,
    pub description: String,
    pub chosen: bool,
    /// "non connesso" per un dispositivo scelto che il nodo non vede; vuota se il nodo non ha
    /// risposto (non si sa).
    pub note: &'static str,
}

/// Le righe della sezione "Uscita": i dispositivi presenti secondo il nodo, più quelli scelti e
/// assenti, con le spunte della scelta salvata. Senza risposta del nodo, solo quelli scelti.
pub fn output_lines(saved: &Choice, listing: Option<&Listing>) -> Vec<OutputLine> {
    let present: Vec<Output> = listing
        .map(|l| l.devices.iter().filter(|e| e.present).map(|e| Output::new(e.name.as_str(), e.description.as_str())).collect())
        .unwrap_or_default();
    Listing::new(saved, &present)
        .devices
        .into_iter()
        .map(|e| OutputLine { note: if !e.present && listing.is_some() { "non connesso" } else { "" }, name: e.name, description: e.description, chosen: e.chosen })
        .collect()
}

/// La voce "Uscita" nella colonna dei profili.
pub fn outputs_summary(saved: &Choice) -> String {
    match saved.routing() {
        Routing::Auto => "Automatica".to_string(),
        Routing::Single(d) => d.description.clone(),
        Routing::Combined { devices, .. } => format!("{} dispositivi insieme", devices.len()),
    }
}

/// Invio limitato durante il trascinamento di uno slider (doc 12.15, "Cosa non si sa ancora"
/// punto 1): al più un invio ogni `interval`; l'ultimo valore parte comunque, al più
/// `interval` dopo l'ultima modifica.
pub struct Throttle {
    interval: Duration,
    last: Option<Instant>,
}

impl Throttle {
    pub fn new(interval: Duration) -> Self {
        Throttle { interval, last: None }
    }

    /// Fra quanto mandare una modifica fatta ora: zero se si può subito.
    pub fn delay(&self, now: Instant) -> Duration {
        match self.last {
            Some(t) => (t + self.interval).saturating_duration_since(now),
            None => Duration::ZERO,
        }
    }

    pub fn sent(&mut self, now: Instant) {
        self.last = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indici() {
        for (i, k) in Kind::ALL.into_iter().enumerate() {
            assert_eq!(kind_at(kind_index(k)), Some(k));
            assert_eq!(kind_index(k), i as i32);
        }
        assert_eq!(kind_at(7), None);
        assert_eq!(kind_at(-1), None);
        for ieq in Ieq::ALL {
            assert_eq!(ieq_at(ieq_index(ieq)), Some(ieq));
        }
        assert_eq!(ieq_at(4), None);
        assert_eq!(band_labels()[0], "32");
        assert_eq!(band_labels()[5], "1k");
        assert_eq!(band_labels()[9], "16k");
        assert_eq!(slider_value(-144.6), -145);
    }

    #[test]
    fn righe_delle_uscite() {
        let hdmi = Output::new("alsa_output.pci-0000_01_00.1.hdmi-stereo", "Monitor");
        let buds = Output::new("bluez_output.AA_BB_CC_DD_EE_FF.1", "Auricolari");
        let spdif = Output::new("alsa_output.pci-0000_00_1f.3.iec958-stereo", "S/PDIF");
        let saved = Choice::new(vec![hdmi.clone(), buds.clone()], true).unwrap();
        assert_eq!(outputs_summary(&Choice::default()), "Automatica");
        assert_eq!(outputs_summary(&Choice::new(vec![buds.clone()], true).unwrap()), "Auricolari");
        assert_eq!(outputs_summary(&saved), "2 dispositivi insieme");
        // Il nodo vede il monitor e l'S/PDIF, non gli auricolari: restano, "non connesso".
        let node = Listing::new(&Choice::default(), &[hdmi.clone(), spdif.clone()]);
        let lines = output_lines(&saved, Some(&node));
        let show: Vec<(&str, bool, &str)> = lines.iter().map(|l| (l.description.as_str(), l.chosen, l.note)).collect();
        assert_eq!(show, [("Auricolari", true, "non connesso"), ("Monitor", true, ""), ("S/PDIF", false, "")]);
        // Senza risposta del nodo: solo i dispositivi scelti, senza dire se ci sono.
        let lines = output_lines(&saved, None);
        let show: Vec<(&str, &str)> = lines.iter().map(|l| (l.description.as_str(), l.note)).collect();
        assert_eq!(show, [("Auricolari", ""), ("Monitor", "")]);
    }

    #[test]
    fn invio_limitato() {
        let t0 = Instant::now();
        let mut th = Throttle::new(Duration::from_millis(100));
        assert_eq!(th.delay(t0), Duration::ZERO);
        th.sent(t0);
        assert_eq!(th.delay(t0 + Duration::from_millis(30)), Duration::from_millis(70));
        assert_eq!(th.delay(t0 + Duration::from_millis(150)), Duration::ZERO);
    }
}
