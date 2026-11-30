//! Compensazione del volume del dispositivo principale.
//!
//! La cattura in loopback di Windows prende l'uscita dopo il volume dell'endpoint: con il
//! principale al 50% la copia arriverebbe a metà. Dividendo per quel volume la copia torna al
//! livello pieno e si regola con il volume del suo dispositivo. Con il principale muto, o con il
//! volume quasi a zero, non c'è niente da recuperare: silenzio. I cambi vanno a rampa (10 ms), per
//! non sentire scatti. Si può spegnere (la copia segue allora il volume del principale).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// Sotto questo volume (−60 dB) il principale vale muto.
pub const MIN_VOLUME: f32 = 0.001;

/// Il guadagno voluto, scritto da un thread qualsiasi (le notifiche del volume) e letto dalla
/// riproduzione.
#[derive(Clone)]
pub struct VolumeHandle {
    target: Arc<AtomicU32>,
    compensate: bool,
}

impl VolumeHandle {
    pub fn new(compensate: bool) -> VolumeHandle {
        VolumeHandle { target: Arc::new(AtomicU32::new(1f32.to_bits())), compensate }
    }

    /// Il volume scalare (0-1) e il muto del dispositivo principale.
    pub fn set_main_volume(&self, volume: f32, muted: bool) {
        let g = if !self.compensate {
            1.0
        } else if muted || volume < MIN_VOLUME {
            0.0
        } else {
            1.0 / volume
        };
        self.target.store(g.to_bits(), Ordering::Relaxed);
    }

    pub fn target(&self) -> f32 {
        f32::from_bits(self.target.load(Ordering::Relaxed))
    }
}

/// Il guadagno applicato, con la rampa.
pub struct Gain {
    current: f32,
    step_frames: usize,
}

impl Gain {
    /// `rate`: per la durata della rampa.
    pub fn new(rate: u32) -> Gain {
        Gain { current: 1.0, step_frames: (rate / 100).max(1) as usize }
    }

    pub fn current(&self) -> f32 {
        self.current
    }

    /// Applica il guadagno `target` a `buf` (interleaved, `channels` canali), arrivandoci a rampa.
    pub fn apply(&mut self, buf: &mut [f32], channels: usize, target: f32) {
        if self.current == target && target == 1.0 {
            return;
        }
        let step = (target - self.current) / self.step_frames as f32;
        for frame in buf.chunks_exact_mut(channels) {
            if self.current != target {
                self.current = if (target - self.current).abs() <= step.abs() { target } else { self.current + step };
            }
            for x in frame {
                *x *= self.current;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compensazione() {
        let v = VolumeHandle::new(true);
        let mut g = Gain::new(48_000);
        let mut buf = vec![0.25f32; 2 * 960];
        v.set_main_volume(0.5, false);
        g.apply(&mut buf, 2, v.target());
        assert!((buf[0] - 0.25).abs() < 0.01, "la rampa parte dal guadagno di prima");
        assert_eq!(buf[2 * 959], 0.5, "dopo 10 ms il principale a metà è compensato");
        assert_eq!(g.current(), 2.0);
        v.set_main_volume(0.8, true);
        let mut buf = vec![0.25f32; 2 * 960];
        g.apply(&mut buf, 2, v.target());
        assert_eq!(buf[2 * 959], 0.0, "principale muto: silenzio");
        v.set_main_volume(0.0005, false);
        assert_eq!(v.target(), 0.0, "volume quasi a zero: muto");
        let off = VolumeHandle::new(false);
        off.set_main_volume(0.5, false);
        assert_eq!(off.target(), 1.0, "senza compensazione la copia segue il principale");
    }
}
