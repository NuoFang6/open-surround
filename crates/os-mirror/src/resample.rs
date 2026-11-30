//! Ricampionatore a rapporto variabile vicino a 1: corregge la differenza fra l'orologio di chi
//! cattura e quello di chi riproduce (qualche centinaio di ppm), non converte frequenze diverse.
//!
//! Sinc a finestra di Kaiser, polifase: [`TAPS`] coefficienti per campione d'uscita, presi da una
//! tabella di [`PHASES`] fasi e interpolati linearmente fra due fasi vicine. Banda passante piatta
//! fino a circa 20 kHz a 48 kHz, nessuna immagine sopra la Nyquist. Ritardo: [`HALF`] frame.

/// Coefficienti per lato e totali.
pub const HALF: usize = 48;
pub const TAPS: usize = 2 * HALF;
/// Fasi della tabella fra due campioni d'ingresso.
pub const PHASES: usize = 256;
/// Taglio, rispetto alla Nyquist dell'ingresso.
const CUTOFF: f64 = 0.92;
/// Parametro della finestra di Kaiser (attenuazione fuori banda intorno a 90 dB).
const BETA: f64 = 9.0;

pub struct Resampler {
    channels: usize,
    /// Righe `PHASES + 1` di `TAPS` coefficienti: la riga p vale per la frazione p/PHASES.
    table: Vec<f32>,
    /// Frame d'ingresso, interleaved, dal più vecchio che serve ancora.
    hist: Vec<f32>,
    /// Istante del prossimo frame d'uscita, in frame di `hist` (con la parte frazionaria).
    pos: f64,
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > 1e-12 * sum {
        term *= (x / (2.0 * k)) * (x / (2.0 * k));
        sum += term;
        k += 1.0;
    }
    sum
}

impl Resampler {
    /// `max_frames`: il periodo d'uscita più lungo previsto (solo per preallocare).
    pub fn new(channels: usize, max_frames: usize) -> Resampler {
        assert!(channels > 0);
        let mut table = vec![0f32; (PHASES + 1) * TAPS];
        let i0b = bessel_i0(BETA);
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let row = &mut table[p * TAPS..(p + 1) * TAPS];
            let mut sum = 0.0;
            let mut coefs = [0f64; TAPS];
            for (j, c) in coefs.iter_mut().enumerate() {
                // Distanza fra l'istante d'uscita e il campione d'ingresso j.
                let d = frac + (HALF - 1) as f64 - j as f64;
                let x = std::f64::consts::PI * CUTOFF * d;
                let sinc = if x.abs() < 1e-12 { 1.0 } else { x.sin() / x };
                let r = d / HALF as f64;
                let w = if r.abs() >= 1.0 { 0.0 } else { bessel_i0(BETA * (1.0 - r * r).sqrt()) / i0b };
                *c = sinc * w;
                sum += *c;
            }
            // Guadagno 1 in continua per ogni fase.
            for (dst, c) in row.iter_mut().zip(coefs) {
                *dst = (c / sum) as f32;
            }
        }
        let mut r = Resampler { channels, table, hist: Vec::with_capacity((2 * max_frames + 2 * TAPS) * channels), pos: 0.0 };
        r.reset();
        r
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Svuota la storia: il prossimo frame d'uscita corrisponde al primo frame d'ingresso che
    /// arriva, e si può produrre quando ne sono arrivati [`HALF`] dopo di lui. Prima del primo
    /// frame la storia vale zero.
    pub fn reset(&mut self) {
        self.hist.clear();
        self.hist.resize((HALF - 1) * self.channels, 0.0);
        self.pos = (HALF - 1) as f64;
    }

    fn hist_frames(&self) -> usize {
        self.hist.len() / self.channels
    }

    /// Frame d'ingresso che mancano per produrre `out_frames` frame con il rapporto `ratio`
    /// (frame d'ingresso per frame d'uscita).
    pub fn needed(&self, out_frames: usize, ratio: f64) -> usize {
        if out_frames == 0 {
            return 0;
        }
        let last = self.pos + (out_frames - 1) as f64 * ratio;
        (last.floor() as usize + HALF + 1).saturating_sub(self.hist_frames())
    }

    /// Frame d'ingresso già presi e non ancora suonati (parte del riempimento).
    pub fn buffered(&self) -> f64 {
        (self.hist_frames() as f64 - self.pos).max(0.0)
    }

    /// Spazio in fondo alla storia per `frames` frame nuovi, da riempire subito (per esempio
    /// leggendo dalla coda); `commit` dice quanti sono stati scritti davvero.
    pub fn append(&mut self, frames: usize) -> &mut [f32] {
        let start = self.hist.len();
        self.hist.resize(start + frames * self.channels, 0.0);
        &mut self.hist[start..]
    }

    /// Toglie dalla fine i frame preparati con [`append`](Self::append) e non scritti.
    pub fn truncate_unwritten(&mut self, unwritten: usize) {
        let n = self.hist.len() - unwritten * self.channels;
        self.hist.truncate(n);
    }

    /// Produce `out.len() / channels` frame interleaved. Servono almeno [`needed`](Self::needed)
    /// frame nella storia: è l'unico che chiama, e lo controlla.
    pub fn process(&mut self, out: &mut [f32], ratio: f64) {
        let ch = self.channels;
        let frames = out.len() / ch;
        assert!(self.needed(frames, ratio) == 0, "storia del ricampionatore troppo corta");
        for f in 0..frames {
            let t = self.pos + f as f64 * ratio;
            let i0 = t.floor();
            let frac = t - i0;
            let base = i0 as usize + 1 - HALF; // primo frame d'ingresso usato
            let pf = frac * PHASES as f64;
            let p = (pf.floor() as usize).min(PHASES - 1);
            let a = (pf - p as f64) as f32;
            let r0 = &self.table[p * TAPS..(p + 1) * TAPS];
            let r1 = &self.table[(p + 1) * TAPS..(p + 2) * TAPS];
            for c in 0..ch {
                let mut acc = 0f32;
                for j in 0..TAPS {
                    let h = r0[j] + a * (r1[j] - r0[j]);
                    acc += h * self.hist[(base + j) * ch + c];
                }
                out[f * ch + c] = acc;
            }
        }
        self.pos += frames as f64 * ratio;
        // Via i frame che non servono più.
        let drop = (self.pos.floor() as usize + 1).saturating_sub(HALF).min(self.hist_frames());
        if drop > 0 {
            self.hist.drain(..drop * ch);
            self.pos -= drop as f64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rapporto segnale/rumore (dB) di un seno ricampionato con rapporto fisso, contro il seno
    /// ideale allo stesso istante.
    fn snr(freq: f64, ratio: f64) -> f64 {
        let fs = 48_000.0;
        let mut r = Resampler::new(1, 512);
        let input: Vec<f32> = (0..60_000).map(|k| (0.5 * (2.0 * std::f64::consts::PI * freq * k as f64 / fs).sin()) as f32).collect();
        let mut fed = 0;
        let mut out = Vec::new();
        let mut buf = [0f32; 480];
        while out.len() < 40_000 {
            let need = r.needed(buf.len(), ratio);
            let dst = r.append(need);
            dst.copy_from_slice(&input[fed..fed + need]);
            fed += need;
            r.process(&mut buf, ratio);
            out.extend_from_slice(&buf);
        }
        // L'uscita n corrisponde all'ingresso n·ratio (il primo frame d'uscita è il frame 0).
        let (mut sig, mut err) = (0.0, 0.0);
        for (n, &y) in out.iter().enumerate().skip(1000) {
            let t = n as f64 * ratio;
            let x = 0.5 * (2.0 * std::f64::consts::PI * freq * t / fs).sin();
            sig += x * x;
            err += (y as f64 - x) * (y as f64 - x);
        }
        10.0 * (sig / err).log10()
    }

    #[test]
    fn qualita() {
        for (freq, ratio, min_db) in [(1000.0, 1.0, 110.0), (1000.0, 1.0003, 110.0), (1000.0, 0.9995, 110.0), (10_000.0, 1.0002, 100.0), (18_000.0, 0.9998, 80.0)] {
            let s = snr(freq, ratio);
            eprintln!("seno a {freq} Hz, rapporto {ratio}: {s:.1} dB");
            assert!(s >= min_db, "{freq} Hz, rapporto {ratio}: {s:.1} dB < {min_db}");
        }
    }

    #[test]
    fn continua_e_ritardo() {
        let mut r = Resampler::new(2, 64);
        let need = r.needed(64, 1.0);
        assert_eq!(need, 64 + HALF);
        r.append(need).fill(0.25);
        let mut out = [0f32; 128];
        r.process(&mut out, 1.0);
        // I primi HALF − 1 frame d'uscita vedono gli zeri prima del primo frame d'ingresso.
        assert!(out[2 * (HALF - 1)..].iter().all(|&y| (y - 0.25).abs() < 1e-6), "guadagno 1 in continua");
        assert!(out[0] < 0.249, "attacco dal silenzio: {}", out[0]);
        assert!((r.buffered() - HALF as f64).abs() < 1e-9, "restano HALF frame non suonati");
    }
}
