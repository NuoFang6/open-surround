//! Equalizzatore di uscita per dispositivo: legge una curva Equalizer APO (Preamp, PK, LSC,
//! HSC), calcola la risposta in frequenza e la normalizza al picco.
//!
//! Il guadagno statico porta il **picco** della risposta a 0 dB: la curva non alza mai il
//! segnale sopra il livello che aveva prima dell'EQ, quindi non serve un limitatore a valle.
//! È una scelta diversa da quella del livellatore di riferimento (che pareggia il livello medio
//! ponderato A): qui interessa solo non introdurre clipping, e una curva che abbassa il picco
//! resta più bassa di prima.
//!
//! Questo modulo non fa DSP: produce i coefficienti pronti per `os-pipewire::eq`.

use std::path::Path;

use anyhow::{bail, Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::outputs::device_key;

/// Tetto ai filtri attivi di una curva, come nell'app di riferimento.
pub const MAX_FILTERS: usize = 64;
/// Frequenza minima ammessa (sotto si entra nella zona in cui il biquad perde precisione).
pub const MIN_FREQ_HZ: f64 = 5.0;
/// Tetto al guadagno di un singolo filtro, in dB.
pub const MAX_FILTER_GAIN_DB: f64 = 60.0;
/// Tetto alla dimensione del file di curva.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Tipo di filtro: gli unici tre che il formato Equalizer APO usa per la calibrazione delle
/// cuffie.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Peaking,
    LowShelf,
    HighShelf,
}

impl Kind {
    /// L'etichetta del formato Equalizer APO.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Peaking => "PK",
            Kind::LowShelf => "LSC",
            Kind::HighShelf => "HSC",
        }
    }
}

/// Un filtro della curva.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Filter {
    pub kind: Kind,
    pub freq_hz: f64,
    pub q: f64,
    pub gain_db: f64,
}

/// Margine sotto il picco: la griglia di misura può mancare il massimo vero di una frazione di
/// dB, e un `Preamp` positivo (raro) non deve aggiungere livello.
pub const SAFETY_DB: f64 = 0.1;

/// Una curva di calibrazione pronta da applicare: i filtri attivi e il guadagno statico che
/// porta il picco della risposta a [`SAFETY_DB`] sotto 0 dB.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Curve {
    pub filters: Vec<Filter>,
    /// `Preamp` del file, in dB: si riporta per informazione, non entra nel guadagno (la
    /// normalizzazione al picco fa già il suo lavoro e applicarlo due volte attenuerebbe troppo).
    pub preamp_db: f64,
    /// Picco della risposta dei soli filtri, in dB.
    pub peak_db: f64,
    /// Guadagno statico applicato dopo i filtri, in dB (`-peak - SAFETY_DB`, mai positivo).
    pub gain_db: f64,
}

impl Curve {
    /// La curva vuota (EQ non attivo).
    pub fn flat() -> Curve {
        Curve::default()
    }

    pub fn is_flat(&self) -> bool {
        self.filters.is_empty() && self.gain_db == 0.0
    }

    /// Legge una curva da un file Equalizer APO.
    pub fn load(path: &Path) -> Result<Curve> {
        let meta = std::fs::metadata(path).with_context(|| format!("lettura di {}", path.display()))?;
        if meta.len() > MAX_FILE_BYTES {
            bail!("{}: file oltre {} byte", path.display(), MAX_FILE_BYTES);
        }
        let text = std::fs::read_to_string(path).with_context(|| format!("lettura di {}", path.display()))?;
        Curve::parse(&text).with_context(|| path.display().to_string())
    }

    /// Legge una curva dal testo Equalizer APO: `Preamp: -6.0 dB` e righe
    /// `Filter 1: ON PK Fc 100 Hz Gain -3.5 dB Q 1.41`. Le righe `OFF` sono saltate, `#`
    /// introduce un commento.
    pub fn parse(text: &str) -> Result<Curve> {
        let mut curve = Curve::default();
        let mut preamp_seen = false;
        for (n, line) in text.lines().enumerate() {
            let n = n + 1;
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("preamp") {
                if preamp_seen {
                    bail!("riga {n}: Preamp ripetuto");
                }
                let (_, value) = line.split_once(':').with_context(|| format!("riga {n}: Preamp senza ':'"))?;
                let value = value.trim().trim_end_matches("dB").trim_end_matches("db").trim();
                curve.preamp_db = value.parse().with_context(|| format!("riga {n}: Preamp non numerico ({value})"))?;
                preamp_seen = true;
                continue;
            }
            if !lower.starts_with("filter") {
                bail!("riga {n}: non è una riga Equalizer APO (attesi Preamp, PK, LSC, HSC)");
            }
            let Some(filter) = parse_filter_line(line).with_context(|| format!("riga {n}"))? else {
                continue;
            };
            if curve.filters.len() >= MAX_FILTERS {
                bail!("riga {n}: oltre {MAX_FILTERS} filtri attivi");
            }
            curve.filters.push(filter);
        }
        if !preamp_seen {
            bail!("manca la riga Preamp");
        }
        if curve.filters.is_empty() {
            bail!("nessun filtro attivo (PK, LSC o HSC)");
        }
        curve.peak_db = curve.peak_response_db();
        // Il guadagno statico porta il picco appena sotto 0 dB, mai sopra: una curva che
        // abbassa e basta resta com'è invece di essere alzata. Il Preamp del file si legge ma
        // non si somma: la normalizzazione al picco lo renderebbe un'attenuazione doppia.
        curve.gain_db = (-(curve.peak_db + SAFETY_DB)).min(0.0);
        Ok(curve)
    }

    /// Il picco della risposta dei filtri su tutto lo spettro: gli estremi (DC e Nyquist) e una
    /// griglia logaritmica fitta. È il numero che decide di quanto abbassare la curva.
    pub fn peak_response_db(&self) -> f64 {
        let sr = SAMPLE_RATE;
        let mut peak = response_db(&self.filters, 0.0, sr).max(response_db(&self.filters, sr / 2.0, sr));
        const POINTS: usize = 4096;
        let hi = sr / 2.0;
        for i in 0..POINTS {
            let t = i as f64 / (POINTS - 1) as f64;
            let f = MIN_FREQ_HZ * (hi / MIN_FREQ_HZ).powf(t);
            peak = peak.max(response_db(&self.filters, f, sr));
        }
        peak
    }

    /// La risposta complessiva a una frequenza, in dB: filtri e guadagno statico. Il massimo su
    /// tutto lo spettro è negativo o nullo per costruzione.
    pub fn total_response_db(&self, freq_hz: f64) -> f64 {
        response_db(&self.filters, freq_hz, SAMPLE_RATE) + self.gain_db
    }
}

/// Frequenza di campionamento del grafo del nodo: le curve sono pensate per questa.
pub const SAMPLE_RATE: f64 = 48_000.0;

/// Una riga `Filter N: ON|OFF <tipo> Fc <f> Hz Gain <g> dB Q <q>`. `Ok(None)` per un filtro
/// spento.
fn parse_filter_line(line: &str) -> Result<Option<Filter>> {
    // "Filter 3: ON PK Fc 100 Hz Gain -3 dB Q 1.41"
    let (_, rest) = line.split_once(':').context("manca ':'")?;
    let words: Vec<&str> = rest.split_whitespace().collect();
    let Some(state) = words.first() else { bail!("riga vuota") };
    let on = match state.to_ascii_uppercase().as_str() {
        "ON" => true,
        "OFF" => false,
        s => bail!("stato del filtro sconosciuto: {s}"),
    };
    let Some(kind) = words.get(1) else { bail!("manca il tipo") };
    let kind = match kind.to_ascii_uppercase().as_str() {
        "PK" | "PEQ" => Kind::Peaking,
        "LSC" | "LS" => Kind::LowShelf,
        "HSC" | "HS" => Kind::HighShelf,
        k => bail!("tipo di filtro non supportato: {k} (PK, LSC, HSC)"),
    };
    let number = |key: &str| -> Result<f64> {
        let at = words.iter().position(|w| w.eq_ignore_ascii_case(key));
        let at = at.with_context(|| format!("manca {key}"))?;
        let raw = words.get(at + 1).with_context(|| format!("{key} senza valore"))?;
        raw.parse::<f64>().with_context(|| format!("{key} non numerico: {raw}"))
    };
    let freq_hz = number("Fc")?;
    let gain_db = number("Gain")?;
    let q = number("Q")?;
    if !(MIN_FREQ_HZ..SAMPLE_RATE / 2.0).contains(&freq_hz) {
        bail!("frequenza {freq_hz} Hz fuori da {MIN_FREQ_HZ}–{} Hz", SAMPLE_RATE / 2.0);
    }
    if !(q > 0.0 && q <= 100.0) {
        bail!("Q {q} fuori da 0–100");
    }
    if gain_db.abs() > MAX_FILTER_GAIN_DB {
        bail!("guadagno {gain_db} dB fuori da ±{MAX_FILTER_GAIN_DB} dB");
    }
    if !on {
        return Ok(None);
    }
    Ok(Some(Filter { kind, freq_hz, q, gain_db }))
}

/// La somma delle risposte dei filtri a una frequenza (RBJ cookbook, come il resto della
/// catena).
pub fn response_db(filters: &[Filter], freq_hz: f64, sample_rate: f64) -> f64 {
    let mut db = 0.0;
    for f in filters {
        db += filter_response_db(f, freq_hz, sample_rate);
    }
    db
}

fn filter_response_db(f: &Filter, freq_hz: f64, sample_rate: f64) -> f64 {
    let (b, a) = coefficients(f, sample_rate);
    let w = 2.0 * std::f64::consts::PI * freq_hz / sample_rate;
    // z^-1 = e^{-jw}; la risposta è (b0 + b1 z + b2 z²)/(1 + a1 z + a2 z²), senza normalizzare:
    // il rapporto non cambia.
    let (cos1, sin1) = (w.cos(), w.sin());
    let (cos2, sin2) = ((2.0 * w).cos(), (2.0 * w).sin());
    let num_re = b[0] + b[1] * cos1 + b[2] * cos2;
    let num_im = -(b[1] * sin1 + b[2] * sin2);
    let den_re = 1.0 + a[0] * cos1 + a[1] * cos2;
    let den_im = -(a[0] * sin1 + a[1] * sin2);
    let num = (num_re * num_re + num_im * num_im).sqrt();
    let den = (den_re * den_re + den_im * den_im).sqrt().max(1e-30);
    20.0 * (num / den).log10()
}

/// I coefficienti biquad RBJ della forma diretta I, `b0..b2` e `a1,a2` (a0 = 1 implicito).
pub fn coefficients(f: &Filter, sample_rate: f64) -> ([f64; 3], [f64; 2]) {
    let w0 = 2.0 * std::f64::consts::PI * f.freq_hz / sample_rate;
    let alpha = w0.sin() / (2.0 * f.q);
    let cos = w0.cos();
    let a = 10f64.powf(f.gain_db / 40.0);
    let sqrt_a = a.sqrt();
    let k2 = 2.0 * sqrt_a * alpha;
    let (plus, minus) = (a + 1.0, a - 1.0);
    let (b0, b1, b2, a0, a1, a2) = match f.kind {
        Kind::Peaking => (1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a),
        Kind::LowShelf => (
            a * (plus - minus * cos + k2),
            2.0 * a * (minus - plus * cos),
            a * (plus - minus * cos - k2),
            plus + minus * cos + k2,
            -2.0 * (minus + plus * cos),
            plus + minus * cos - k2,
        ),
        Kind::HighShelf => (
            a * (plus + minus * cos + k2),
            -2.0 * a * (minus + plus * cos),
            a * (plus + minus * cos - k2),
            plus - minus * cos + k2,
            2.0 * (minus - plus * cos),
            plus - minus * cos - k2,
        ),
    };
    ([b0 / a0, b1 / a0, b2 / a0], [a1 / a0, a2 / a0])
}

/// L'EQ scelto per un dispositivo, come sta nel file delle impostazioni. La chiave è
/// [`device_key`], così il suffisso del profilo Bluetooth non conta.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceEq {
    /// Il dispositivo (chiave di [`device_key`]).
    pub device: String,
    pub enabled: bool,
    /// Percorso della curva Equalizer APO; vuoto se non è mai stata scelta.
    #[serde(default)]
    pub path: String,
}

impl DeviceEq {
    pub fn new(device: impl AsRef<str>, enabled: bool, path: impl Into<String>) -> DeviceEq {
        DeviceEq { device: device_key(device.as_ref()).to_string(), enabled, path: path.into() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APO: &str = "# calibrazione cuffie\nPreamp: -6.0 dB\nFilter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.70\nFilter 2: ON PK Fc 3000 Hz Gain -4.0 dB Q 2.00\nFilter 3: OFF PK Fc 9000 Hz Gain 3.0 dB Q 1.00\n";

    #[test]
    fn curva_apo() {
        let c = Curve::parse(APO).unwrap();
        assert_eq!(c.filters.len(), 2, "il filtro OFF è saltato");
        assert_eq!(c.preamp_db, -6.0);
        assert_eq!(c.filters[0].kind, Kind::LowShelf);
        assert_eq!(c.filters[1].freq_hz, 3000.0);
        // Il picco dei soli filtri è il guadagno del LSC in banda bassa; il guadagno statico lo
        // porta appena sotto 0 dB, senza sommare il Preamp del file.
        assert!((c.peak_db - 5.5).abs() < 0.2, "picco {}", c.peak_db);
        assert!((c.gain_db + c.peak_db + SAFETY_DB).abs() < 1e-12);
        assert!(c.gain_db <= 0.0, "l'EQ non alza mai il livello: {}", c.gain_db);
        // Il massimo della curva totale sta sotto 0 e vicino a −SAFETY_DB.
        let mut max = f64::NEG_INFINITY;
        for i in 0..2000 {
            let f = MIN_FREQ_HZ * (24_000.0 / MIN_FREQ_HZ).powf(i as f64 / 1999.0);
            max = max.max(c.total_response_db(f));
        }
        assert!(max <= 1e-9, "picco totale {max} oltre 0 dB");
        assert!((max + SAFETY_DB).abs() < 0.05, "picco totale {max}");
    }

    #[test]
    fn errori() {
        assert!(Curve::parse("Filter 1: ON PK Fc 100 Hz Gain 3 dB Q 1\n").is_err(), "manca Preamp");
        assert!(Curve::parse("Preamp: -3 dB\n").is_err(), "nessun filtro");
        assert!(Curve::parse("Preamp: -3 dB\nFilter 1: ON BP Fc 100 Hz Gain 3 dB Q 1\n").is_err(), "tipo ignoto");
        assert!(Curve::parse("Preamp: -3 dB\nFilter 1: ON PK Fc 100 Hz Gain 3 dB Q 0\n").is_err(), "Q zero");
        assert!(Curve::parse("Preamp: -3 dB\nFilter 1: ON PK Fc 100 Hz Gain 300 dB Q 1\n").is_err(), "guadagno enorme");
        assert!(Curve::parse("Preamp: -3 dB\nPreamp: -3 dB\n").is_err(), "Preamp ripetuto");
        assert!(Curve::parse("Preamp: -3 dB\nVolume: 0 dB\n").is_err(), "riga sconosciuta");
    }

    #[test]
    fn chiave_del_dispositivo() {
        let e = DeviceEq::new("bluez_output.AA_BB_CC_DD_EE_FF.1", true, "/tmp/x.txt");
        assert_eq!(e.device, "bluez_output.AA_BB_CC_DD_EE_FF");
        assert!(e.enabled);
    }

    #[test]
    fn guadagno_di_un_solo_filtro() {
        // Un PK a 1 kHz con Q 1 e +6 dB: la risposta a 1 kHz è +6 dB, il picco coincide.
        let f = Filter { kind: Kind::Peaking, freq_hz: 1000.0, q: 1.0, gain_db: 6.0 };
        assert!((filter_response_db(&f, 1000.0, 48_000.0) - 6.0).abs() < 1e-9);
        assert!((filter_response_db(&f, 0.0, 48_000.0)).abs() < 1e-9);
        let c = Curve { filters: vec![f], preamp_db: 0.0, peak_db: 6.0, gain_db: -6.0 };
        assert!(c.total_response_db(1000.0).abs() < 1e-9);
    }
}
