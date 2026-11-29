//! Coda di campioni fra due thread: un produttore (la cattura) e un consumatore (la
//! riproduzione), anche su thread diversi, senza lock e senza allocazioni dopo la creazione.
//! I campioni sono interleaved e si scrivono e leggono sempre a frame interi.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct Shared {
    buf: Box<[UnsafeCell<f32>]>,
    /// Campioni scritti e letti dall'inizio (contatori, modulo `buf.len()`).
    written: AtomicUsize,
    read: AtomicUsize,
}

// SAFETY: ogni cella è scritta solo dal produttore quando è libera e letta solo dal consumatore
// quando è piena; i contatori atomici (Release/Acquire) ordinano i due accessi.
unsafe impl Sync for Shared {}
unsafe impl Send for Shared {}

/// Il lato che scrive.
pub struct Producer {
    shared: Arc<Shared>,
    channels: usize,
}

/// Il lato che legge.
pub struct Consumer {
    shared: Arc<Shared>,
    channels: usize,
}

/// Una coda da `frames` frame di `channels` canali.
pub fn ring(frames: usize, channels: usize) -> (Producer, Consumer) {
    assert!(channels > 0 && frames > 0);
    let buf = (0..frames * channels).map(|_| UnsafeCell::new(0.0)).collect();
    let shared = Arc::new(Shared { buf, written: AtomicUsize::new(0), read: AtomicUsize::new(0) });
    (Producer { shared: shared.clone(), channels }, Consumer { shared, channels })
}

impl Producer {
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Frame liberi.
    pub fn free(&self) -> usize {
        let s = &self.shared;
        let used = s.written.load(Ordering::Relaxed).wrapping_sub(s.read.load(Ordering::Acquire));
        (s.buf.len() - used) / self.channels
    }

    /// Scrive i frame di `data` che ci stanno e dice quanti; gli altri restano fuori.
    pub fn push(&mut self, data: &[f32]) -> usize {
        let frames = (data.len() / self.channels).min(self.free());
        let n = frames * self.channels;
        let s = &self.shared;
        let start = s.written.load(Ordering::Relaxed);
        let len = s.buf.len();
        for (i, &x) in data[..n].iter().enumerate() {
            // SAFETY: celle libere, vedi `Shared`.
            unsafe { *s.buf[(start + i) % len].get() = x };
        }
        s.written.store(start.wrapping_add(n), Ordering::Release);
        frames
    }
}

impl Consumer {
    /// Frame da leggere.
    pub fn available(&self) -> usize {
        let s = &self.shared;
        s.written.load(Ordering::Acquire).wrapping_sub(s.read.load(Ordering::Relaxed)) / self.channels
    }

    pub fn capacity(&self) -> usize {
        self.shared.buf.len() / self.channels
    }

    /// Legge i frame che entrano in `out` (al più quelli disponibili) e dice quanti.
    pub fn read(&mut self, out: &mut [f32]) -> usize {
        let frames = (out.len() / self.channels).min(self.available());
        let n = frames * self.channels;
        let s = &self.shared;
        let start = s.read.load(Ordering::Relaxed);
        let len = s.buf.len();
        for (i, y) in out[..n].iter_mut().enumerate() {
            // SAFETY: celle piene, vedi `Shared`.
            *y = unsafe { *s.buf[(start + i) % len].get() };
        }
        s.read.store(start.wrapping_add(n), Ordering::Release);
        frames
    }

    /// Scarta fino a `frames` frame e dice quanti.
    pub fn skip(&mut self, frames: usize) -> usize {
        let frames = frames.min(self.available());
        let s = &self.shared;
        let start = s.read.load(Ordering::Relaxed);
        s.read.store(start.wrapping_add(frames * self.channels), Ordering::Release);
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_interi_e_giro_della_coda() {
        let (mut p, mut c) = ring(4, 2);
        assert_eq!(p.free(), 4);
        assert_eq!(p.push(&[1.0, 2.0, 3.0, 4.0, 5.0]), 2, "il campione spaiato resta fuori");
        assert_eq!(c.available(), 2);
        let mut out = [0.0; 2];
        assert_eq!(c.read(&mut out), 1);
        assert_eq!(out, [1.0, 2.0]);
        // Piena: entra solo quello che c'è posto, e la scrittura passa dalla fine all'inizio.
        assert_eq!(p.push(&[5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0]), 3);
        assert_eq!(p.free(), 0);
        assert_eq!(c.skip(1), 1);
        let mut out = [0.0; 8];
        assert_eq!(c.read(&mut out), 3);
        assert_eq!(out[..6], [5.0, 6.0, 7.0, 8.0, 9.0, 10.0]);
        assert_eq!(c.available(), 0);
    }

    #[test]
    fn due_thread() {
        let (mut p, mut c) = ring(256, 2);
        let n = 200_000usize;
        let writer = std::thread::spawn(move || {
            let mut k = 0usize;
            while k < n {
                let chunk: Vec<f32> = (k..(k + 37).min(n)).flat_map(|i| [i as f32, -(i as f32)]).collect();
                let w = p.push(&chunk);
                k += w;
                if w == 0 {
                    std::thread::yield_now();
                }
            }
        });
        let mut next = 0usize;
        let mut buf = [0.0f32; 2 * 53];
        while next < n {
            let r = c.read(&mut buf);
            for f in 0..r {
                assert_eq!(buf[2 * f], next as f32);
                assert_eq!(buf[2 * f + 1], -(next as f32));
                next += 1;
            }
            if r == 0 {
                std::thread::yield_now();
            }
        }
        writer.join().unwrap();
    }
}
