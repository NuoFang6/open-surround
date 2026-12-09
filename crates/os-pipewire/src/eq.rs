//! Catena di biquad sul segnale d'uscita, stereo: la calibrazione del dispositivo scelto.
//!
//! I coefficienti arrivano già pronti da [`os_profiles::output_eq`], che ha anche normalizzato
//! il guadagno statico al picco: qui non serve nessun limitatore, il massimo della risposta è
//! sotto 0 dB per costruzione. La catena si ricrea quando cambia la curva (cambio di
//! dispositivo); il cambio avviene fra un blocco e l'altro, con i filtri ripartiti da zero.
//!
//! Forma diretta I in `f64`, stato per canale. Con 64 filtri il costo è di ~1300
//! moltiplicazioni-addizioni per frame e canale: qualche punto percentuale di un core a
//! 48 kHz, dentro il thread real time.

use os_profiles::output_eq::{coefficients, Curve, Filter};

/// Lo stato di un biquad per un canale.
#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn new(f: &Filter) -> Biquad {
        let (b, a) = coefficients(f, os_profiles::output_eq::SAMPLE_RATE);
        Biquad { b, a, z1: 0.0, z2: 0.0 }
    }

    #[inline]
    fn step(&mut self, x: f64) -> f64 {
        // Forma diretta I: y = b0 x + z1; z1 = b1 x - a1 y + z2; z2 = b2 x - a2 y.
        let y = self.b[0] * x + self.z1;
        self.z1 = self.b[1] * x - self.a[0] * y + self.z2;
        self.z2 = self.b[2] * x - self.a[1] * y;
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// La catena stereo pronta: filtri per canale e guadagno statico.
#[derive(Clone, Default)]
pub struct Chain {
    left: Vec<Biquad>,
    right: Vec<Biquad>,
    /// Guadagno statico lineare (dalla normalizzazione al picco).
    gain: f64,
    /// La curva da cui è stata costruita: serve a riconoscere una ricostruzione inutile.
    filters: usize,
}

impl Chain {
    /// La catena di una curva; `None` se la curva è piatta (nessun filtro, guadagno unitario).
    pub fn new(curve: &Curve) -> Option<Chain> {
        if curve.is_flat() {
            return None;
        }
        let make = || curve.filters.iter().map(Biquad::new).collect::<Vec<_>>();
        Some(Chain { left: make(), right: make(), gain: 10f64.powf(curve.gain_db / 20.0), filters: curve.filters.len() })
    }

    /// Stessa curva di prima: nessuna ricostruzione.
    pub fn same_as(&self, curve: &Curve) -> bool {
        curve.is_flat() == (self.filters == 0 && self.gain == 1.0) && curve.filters.len() == self.filters
    }

    /// Filtra in luogo `frames` frame stereo. `left` e `right` devono essere lunghi uguale.
    pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let g = self.gain;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let mut x = *l as f64;
            for f in &mut self.left {
                x = f.step(x);
            }
            *l = (x * g) as f32;
            let mut x = *r as f64;
            for f in &mut self.right {
                x = f.step(x);
            }
            *r = (x * g) as f32;
        }
    }

    /// Riporta i filtri a riposo: dopo un cambio di dispositivo la coda del precedente non deve
    /// finire nel nuovo.
    pub fn reset(&mut self) {
        for f in self.left.iter_mut().chain(self.right.iter_mut()) {
            f.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use os_profiles::output_eq::{Curve, Filter, Kind, SAFETY_DB};

    fn curve(gain_db: f64, freq: f64, q: f64) -> Curve {
        let mut c = Curve { filters: vec![Filter { kind: Kind::Peaking, freq_hz: freq, q, gain_db }], preamp_db: 0.0, peak_db: 0.0, gain_db: 0.0 };
        c.peak_db = c.peak_response_db();
        c.gain_db = (-(c.peak_db + SAFETY_DB)).min(0.0);
        c
    }

    /// La risposta misurata in ampiezza a una frequenza, con una sinusoide lunga.
    fn measure(c: &Curve, freq: f64) -> f64 {
        let mut ch = Chain::new(c).expect("catena");
        let n = 48_000;
        let mut l = vec![0.0f32; n];
        let mut r = vec![0.0f32; n];
        for (i, x) in l.iter_mut().enumerate() {
            *x = (2.0 * std::f64::consts::PI * freq * i as f64 / 48_000.0).sin() as f32;
        }
        r.copy_from_slice(&l);
        ch.process(&mut l, &mut r);
        // RMS nel tratto finale (transitorio escluso), diviso per quello dell'ingresso.
        let tail = &l[n - 12_000..];
        let rms = (tail.iter().map(|x| (*x as f64) * (*x as f64)).sum::<f64>() / tail.len() as f64).sqrt();
        rms * std::f64::consts::SQRT_2
    }

    #[test]
    fn risposta_della_catena() {
        // PK +6 dB a 1 kHz: la catena normalizzata al picco dà 0 dB a 1 kHz e attenua altrove.
        let c = curve(6.0, 1000.0, 1.0);
        let at_1k = measure(&c, 1000.0);
        assert!((20.0 * at_1k.log10()).abs() < 0.1, "guadagno a 1 kHz {at_1k}");
        let at_100 = measure(&c, 100.0);
        assert!(20.0 * at_100.log10() < -4.0, "a 100 Hz {at_100}");
        // Una campana negativa resta negativa e non viene alzata.
        let cut = curve(-8.0, 2000.0, 1.0);
        assert!(20.0 * measure(&cut, 2000.0).log10() < -1.0);
    }

    #[test]
    fn catena_piatta() {
        assert!(Chain::new(&Curve::flat()).is_none());
    }
}
