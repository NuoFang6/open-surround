//! Stima della deriva fra i due orologi dal riempimento della coda.
//!
//! Il riempimento (frame d'ingresso in attesa) sale se chi cattura va più veloce di chi
//! riproduce, scende nel caso opposto. Il regolatore lo tiene al valore voluto cambiando il
//! rapporto del ricampionatore (frame d'ingresso per frame d'uscita): un PI sul riempimento medio,
//! con l'errore in secondi. Se la deriva vale ε, l'errore `e` segue `e'' + kp·e' + ki·e = 0`: il
//! rapporto converge a 1 + ε e il riempimento al valore voluto, senza oscillare.
//!
//! Il riempimento istantaneo è un dente di sega (la cattura arriva a blocchi, la riproduzione
//! consuma a blocchi): la media su [`TAU`] secondi lo toglie prima del PI.

/// Costante di tempo della media del riempimento, in secondi.
pub const TAU: f64 = 1.0;
/// Pulsazione propria del regolatore (rad/s) e smorzamento: assestamento in circa un minuto.
const OMEGA: f64 = 0.1;
const ZETA: f64 = 0.8;
/// Massimo scarto del rapporto da 1: oltre, non è deriva ma un guasto.
pub const MAX_DEVIATION: f64 = 0.005;

pub struct Drift {
    rate: f64,
    target: f64,
    avg: Option<f64>,
    integ: f64,
    ratio: f64,
}

impl Drift {
    /// `target`: riempimento voluto, in frame.
    pub fn new(rate: u32, target: usize) -> Drift {
        Drift { rate: rate as f64, target: target as f64, avg: None, integ: 0.0, ratio: 1.0 }
    }

    /// Il riempimento è saltato (prima partenza, buco, scarto): la media riparte dal prossimo
    /// valore. La stima della deriva resta.
    pub fn restart(&mut self) {
        self.avg = None;
    }

    /// Un periodo d'uscita di `dt` secondi con il riempimento `fill` (frame): il rapporto da usare.
    pub fn update(&mut self, fill: f64, dt: f64) -> f64 {
        let a = 1.0 - (-dt / TAU).exp();
        let avg = match self.avg {
            Some(v) => v + a * (fill - v),
            None => fill,
        };
        self.avg = Some(avg);
        let e = (avg - self.target) / self.rate;
        let ki = OMEGA * OMEGA;
        let kp = 2.0 * ZETA * OMEGA;
        self.integ = (self.integ + ki * e * dt).clamp(-MAX_DEVIATION, MAX_DEVIATION);
        self.ratio = 1.0 + (self.integ + kp * e).clamp(-MAX_DEVIATION, MAX_DEVIATION);
        self.ratio
    }

    pub fn ratio(&self) -> f64 {
        self.ratio
    }

    /// La deriva stimata (rapporto senza la parte proporzionale), in ppm.
    pub fn drift_ppm(&self) -> f64 {
        self.integ * 1e6
    }

    /// Il riempimento medio, in frame (None prima della prima misura).
    pub fn average(&self) -> Option<f64> {
        self.avg
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Modello continuo: la coda si riempie con la deriva ε e si svuota con il rapporto.
    fn simulate(eps: f64, seconds: f64) -> (Drift, f64) {
        let rate = 48_000u32;
        let target = 2400;
        let mut d = Drift::new(rate, target);
        let dt = 0.005;
        let mut fill = target as f64;
        let mut peak: f64 = 0.0;
        let steps = (seconds / dt) as usize;
        for _ in 0..steps {
            let r = d.update(fill, dt);
            fill += rate as f64 * dt * (eps - (r - 1.0));
            peak = peak.max((fill - target as f64).abs());
        }
        (d, peak / rate as f64)
    }

    #[test]
    fn converge_senza_oscillare() {
        for eps in [500e-6, -500e-6, 50e-6, 1500e-6] {
            let (d, peak) = simulate(eps, 300.0);
            assert!((d.ratio() - 1.0 - eps).abs() < 1e-7, "ε {eps}: rapporto {}", d.ratio());
            assert!((d.average().unwrap() - 2400.0).abs() < 1.0, "ε {eps}: riempimento {:?}", d.average());
            // Scarto massimo del riempimento durante l'assestamento: pochi ms.
            assert!(peak < 0.02, "ε {eps}: scarto massimo {:.1} ms", peak * 1e3);
        }
    }
}
