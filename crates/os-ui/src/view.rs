//! Conversioni fra [`Settings`] e i valori mostrati dalla finestra, senza Slint (testabili).

use std::time::{Duration, Instant};

use os_mirror::plan::{Device, State};
use os_mirror::status::Status;
use os_profiles::model::{Ieq, GEQ_SLIDERS_HZ};
use os_profiles::outputs::{Choice, Listing, Output, Routing};
use os_profiles::settings::{Kind, Settings};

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
    /// Su Linux "non connesso" per un dispositivo scelto che il nodo non vede, vuota se il nodo
    /// non ha risposto (non si sa); su Windows lo stato della copia ([`copy_lines`]).
    pub note: String,
}

/// Le righe della sezione "Uscita": i dispositivi presenti secondo il nodo, più quelli scelti e
/// assenti, con le spunte della scelta salvata. Senza risposta del nodo, solo quelli scelti.
#[cfg_attr(windows, allow(dead_code))] // su Windows le righe sono quelle delle copie
pub fn output_lines(saved: &Choice, listing: Option<&Listing>) -> Vec<OutputLine> {
    let present: Vec<Output> = listing
        .map(|l| l.devices.iter().filter(|e| e.present).map(|e| Output::new(e.name.as_str(), e.description.as_str())).collect())
        .unwrap_or_default();
    Listing::new(saved, &present)
        .devices
        .into_iter()
        .map(|e| OutputLine { note: if !e.present && listing.is_some() { "non connesso".into() } else { String::new() }, name: e.name, description: e.description, chosen: e.chosen })
        .collect()
}

/// Le righe della sezione "Uscita" su Windows (doc 12.18, W3, D6): le spunte scelgono i
/// dispositivi che ricevono una copia del principale (l'uscita predefinita di Windows, dove
/// Dolby Access elabora). Le righe sono i dispositivi presenti tranne il principale, più quelli
/// scelti e assenti, più il principale se è scelto (così si può togliere la spunta), in ordine di
/// nome. La nota dice com'è la copia secondo il processo di fondo (`status`, solo se recente).
#[cfg_attr(not(windows), allow(dead_code))] // usata solo su Windows (e nelle prove)
pub fn copy_lines(saved: &Choice, present: &[Device], main_id: Option<&str>, status: Option<&Status>) -> Vec<OutputLine> {
    let mut lines: Vec<OutputLine> = present
        .iter()
        .filter(|d| Some(d.id.as_str()) != main_id || saved.is_chosen(&d.id))
        .map(|d| OutputLine { name: d.id.clone(), description: d.name.clone(), chosen: saved.is_chosen(&d.id), note: String::new() })
        .collect();
    for d in saved.devices() {
        if !present.iter().any(|p| p.id == d.name) {
            lines.push(OutputLine { name: d.name.clone(), description: d.description.clone(), chosen: true, note: String::new() });
        }
    }
    for l in &mut lines {
        let is_present = present.iter().any(|p| p.id == l.name);
        l.note = if !l.chosen {
            String::new()
        } else if Some(l.name.as_str()) == main_id {
            "è l'uscita predefinita: suona già".into()
        } else if !is_present {
            "non connesso".into()
        } else {
            match status.and_then(|s| s.devices.iter().find(|d| d.id == l.name)) {
                Some(d) => match d.state {
                    State::Active => "copia attiva".into(),
                    State::Retrying if d.message.is_empty() => "in errore, riprovo".into(),
                    State::Retrying => format!("in errore, riprovo ({})", d.message),
                    State::Absent => "non connesso".into(),
                    State::Main => "è l'uscita predefinita: suona già".into(),
                },
                None => String::new(),
            }
        };
    }
    lines.sort_by(|a, b| a.description.to_lowercase().cmp(&b.description.to_lowercase()).then(a.name.cmp(&b.name)));
    lines
}

/// La voce "Uscita" nella colonna dei profili, su Windows.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn copies_summary(saved: &Choice) -> String {
    match saved.devices() {
        [] => "Solo il principale".to_string(),
        [one] => format!("+ {}", one.description),
        many => format!("+ {} dispositivi", many.len()),
    }
}

/// La riga in fondo alla finestra su Windows: il processo di fondo delle copie. `true` se va
/// tutto bene (pallino verde).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn copies_status(saved: &Choice, status: Option<&Status>, now_unix: u64, problem: &str) -> (bool, String) {
    if !problem.is_empty() {
        return (false, problem.to_string());
    }
    if saved.devices().is_empty() {
        return (true, "Nessuna copia: suona solo l'uscita predefinita di Windows".to_string());
    }
    let Some(s) = status.filter(|s| s.is_fresh(now_unix)) else {
        return (false, "Il processo delle copie non è in esecuzione".to_string());
    };
    if !s.error.is_empty() {
        return (false, format!("Copie ferme: {}", s.error));
    }
    let active = s.devices.iter().filter(|d| d.state == State::Active).count();
    let retrying = s.devices.iter().filter(|d| d.state == State::Retrying).count();
    let main = s.main.as_ref().map_or("nessuna uscita predefinita".to_string(), |m| m.name.clone());
    let mut text = match active {
        0 => format!("Nessuna copia attiva · principale: {main}"),
        1 => format!("1 copia attiva · principale: {main}"),
        n => format!("{n} copie attive · principale: {main}"),
    };
    if retrying > 0 {
        text += &format!(" · {retrying} in errore");
    }
    (retrying == 0 && s.main.is_some(), text)
}

/// La voce "Uscita" nella colonna dei profili.
#[cfg_attr(windows, allow(dead_code))]
pub fn outputs_summary(saved: &Choice) -> String {
    match saved.routing() {
        Routing::Auto => "Automatica".to_string(),
        Routing::Single(d) => d.description.clone(),
        Routing::Combined { devices, .. } => format!("{} dispositivi insieme", devices.len()),
    }
}

/// Una riga della sezione "Calibrazione".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EqLine {
    pub name: String,
    pub description: String,
    /// È il dispositivo su cui suona l'uscita adesso.
    pub active: bool,
    pub enabled: bool,
    /// Nome del file della curva, o "nessuna".
    pub file: String,
    /// Stato della curva (filtri, guadagno) o l'errore.
    pub note: String,
}

/// Il nome del file di una curva, per mostrarlo.
pub fn file_name(path: &str) -> String {
    if path.is_empty() {
        return "nessuna".to_string();
    }
    std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string())
}

fn same_device(a: &str, b: &str) -> bool {
    os_profiles::outputs::device_key(a) == os_profiles::outputs::device_key(b)
}

/// Le righe della sezione "Calibrazione": i dispositivi presenti (quelli del nodo, più quelli
/// della scelta salvata se assenti), con la curva scelta per ognuno e lo stato della curva di
/// quello attivo.
pub fn eq_lines(settings: &Settings, present: &[Output], active_device: Option<&str>) -> Vec<EqLine> {
    let mut devices = present.to_vec();
    for d in settings.outputs().devices() {
        if !devices.iter().any(|p| same_device(&p.name, &d.name)) {
            devices.push(d.clone());
        }
    }
    devices.sort_by(|a, b| a.description.to_lowercase().cmp(&b.description.to_lowercase()).then(a.name.cmp(&b.name)));
    devices
        .into_iter()
        .map(|d| {
            let eq = settings.eq_for(&d.name);
            let active = active_device.is_some_and(|a| same_device(a, &d.name));
            // Lo stato si calcola solo per il dispositivo attivo: è l'unica curva che il nodo sta
            // applicando adesso, e leggerla costa un file.
            let note = if active && eq.enabled && !eq.path.is_empty() {
                match os_profiles::OutputEqCurve::load(std::path::Path::new(&eq.path)) {
                    Ok(c) => format!("{} filtri · guadagno {:+.2} dB", c.filters.len(), c.gain_db),
                    Err(e) => format!("curva illeggibile: {e:#}"),
                }
            } else {
                String::new()
            };
            EqLine { name: d.name, description: d.description, active, enabled: eq.enabled, file: file_name(&eq.path), note }
        })
        .collect()
}

/// La voce "Calibrazione" nella colonna dei profili: "attiva" o "spenta".
///
/// Solo lo stato, non il nome del file: nella colonna stretta un nome come
/// `qcy-h3-pro-…-conservative-fill.txt` non entra e sborda sulla riga di sotto. Il file e il
/// dispositivo si leggono nella pagina, che ha lo spazio per entrambi.
pub fn eq_summary(settings: &Settings, active_device: Option<&str>) -> String {
    let Some(d) = active_device else { return "spenta".to_string() };
    let eq = settings.eq_for(d);
    if eq.enabled && !eq.path.is_empty() {
        "attiva".to_string()
    } else {
        "spenta".to_string()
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
    fn righe_della_calibrazione() {
        let buds = Output::new("bluez_output.AA_BB_CC_DD_EE_FF.1", "Auricolari");
        let hdmi = Output::new("alsa_output.pci-0000_01_00.1.hdmi-stereo", "Monitor");
        let mut s = Settings::default();
        // Nessuna curva: spenta, "nessuna".
        let lines = eq_lines(&s, std::slice::from_ref(&hdmi), None);
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].enabled && lines[0].file == "nessuna" && !lines[0].active);
        // La chiave è il dispositivo: il suffisso del Bluetooth non conta.
        s.set_eq("bluez_output.AA_BB_CC_DD_EE_FF.1", true, "/tmp/curve.txt");
        s.outputs_mut().set_devices(vec![buds.clone()]).unwrap();
        let lines = eq_lines(&s, std::slice::from_ref(&hdmi), Some("bluez_output.AA_BB_CC_DD_EE_FF.2"));
        let buds_line = lines.iter().find(|l| l.name == buds.name).unwrap();
        assert!(buds_line.enabled && buds_line.active, "{buds_line:?}");
        assert_eq!(buds_line.file, "curve.txt");
        // Lo stato si legge solo per il dispositivo attivo e solo se il file c'è: qui non c'è.
        assert!(buds_line.note.contains("illeggibile"), "{}", buds_line.note);
        // Un dispositivo della scelta assente dal grafo compare lo stesso.
        assert!(lines.iter().any(|l| l.name == hdmi.name));
        // Riepilogo.
        assert_eq!(eq_summary(&s, Some("bluez_output.AA_BB_CC_DD_EE_FF.2")), "attiva");
        assert_eq!(eq_summary(&s, None), "spenta");
        s.set_eq("bluez_output.AA_BB_CC_DD_EE_FF.1", false, "/tmp/curve.txt");
        assert_eq!(eq_summary(&s, Some(buds.name.as_str())), "spenta");
        assert_eq!(file_name(""), "nessuna");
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
        let show: Vec<(&str, bool, &str)> = lines.iter().map(|l| (l.description.as_str(), l.chosen, l.note.as_str())).collect();
        assert_eq!(show, [("Auricolari", true, "non connesso"), ("Monitor", true, ""), ("S/PDIF", false, "")]);
        // Senza risposta del nodo: solo i dispositivi scelti, senza dire se ci sono.
        let lines = output_lines(&saved, None);
        let show: Vec<(&str, &str)> = lines.iter().map(|l| (l.description.as_str(), l.note.as_str())).collect();
        assert_eq!(show, [("Auricolari", ""), ("Monitor", "")]);
    }

    #[test]
    fn righe_delle_copie_su_windows() {
        use os_mirror::status::DeviceStatus;
        let id = |s: &str| format!("{{0.0.0.00000000}}.{{{s}}}");
        let cuffie = Device::new(id("a"), "Cuffie");
        let ottica = Device::new(id("b"), "Uscita ottica");
        let monitor = Device::new(id("c"), "Monitor 2");
        let present = [cuffie.clone(), ottica.clone(), monitor.clone()];
        let buds = Output::new(id("d"), "Auricolari");
        let saved = Choice::new(vec![Output::new(&ottica.id, "Uscita ottica"), buds.clone()], true).unwrap();
        assert_eq!(copies_summary(&Choice::default()), "Solo il principale");
        assert_eq!(copies_summary(&Choice::new(vec![buds.clone()], true).unwrap()), "+ Auricolari");
        assert_eq!(copies_summary(&saved), "+ 2 dispositivi");

        // Senza stato del processo: niente note sui presenti, l'assente "non connesso", il
        // principale (non scelto) non c'è.
        let lines = copy_lines(&saved, &present, Some(&cuffie.id), None);
        let show: Vec<(&str, bool, &str)> = lines.iter().map(|l| (l.description.as_str(), l.chosen, l.note.as_str())).collect();
        assert_eq!(show, [("Auricolari", true, "non connesso"), ("Monitor 2", false, ""), ("Uscita ottica", true, "")]);

        // Con lo stato: copia attiva, poi in errore.
        let mut st = Status {
            pid: 1,
            updated: 100,
            main: Some(cuffie.clone()),
            devices: vec![DeviceStatus { id: ottica.id.clone(), name: ottica.name.clone(), state: State::Active, message: String::new() }],
            error: String::new(),
        };
        let lines = copy_lines(&saved, &present, Some(&cuffie.id), Some(&st));
        assert_eq!(lines[2].note, "copia attiva");
        assert_eq!(copies_status(&saved, Some(&st), 101, ""), (true, "1 copia attiva · principale: Cuffie".to_string()));
        st.devices[0].state = State::Retrying;
        st.devices[0].message = "il dispositivo non è più disponibile".into();
        let lines = copy_lines(&saved, &present, Some(&cuffie.id), Some(&st));
        assert_eq!(lines[2].note, "in errore, riprovo (il dispositivo non è più disponibile)");
        assert!(!copies_status(&saved, Some(&st), 101, "").0);
        // Stato vecchio: il processo non c'è.
        assert_eq!(copies_status(&saved, Some(&st), 200, ""), (false, "Il processo delle copie non è in esecuzione".to_string()));
        // Nessuna scelta: va bene così.
        assert!(copies_status(&Choice::default(), None, 0, "").0);
        // Un problema della finestra (processo non avviato) vince.
        assert_eq!(copies_status(&saved, Some(&st), 101, "os-mirror-serve.exe non trovato"), (false, "os-mirror-serve.exe non trovato".to_string()));

        // L'uscita ottica diventa il principale: resta nelle righe, scelta, con la nota.
        let lines = copy_lines(&saved, &present, Some(&ottica.id), None);
        let show: Vec<(&str, &str)> = lines.iter().map(|l| (l.description.as_str(), l.note.as_str())).collect();
        assert_eq!(show, [("Auricolari", "non connesso"), ("Cuffie", ""), ("Monitor 2", ""), ("Uscita ottica", "è l'uscita predefinita: suona già")]);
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
