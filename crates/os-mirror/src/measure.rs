//! Misura del ritardo e del livello della copia rispetto al principale (doc 12.18, criterio 6):
//! due registrazioni della stessa musica, una dal dispositivo principale e una da quello che
//! riceve la copia, con l'istante del loro primo campione sullo stesso orologio. Serve a W2, sulla
//! macchina Windows; qui c'è solo il calcolo, provato su Linux.

/// Il risultato di una misura.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measurement {
    /// Ritardo della copia, in secondi: la copia suona ciò che il principale ha suonato
    /// `delay` secondi prima.
    pub delay: f64,
    /// Livello della copia rispetto al principale, in dB.
    pub gain_db: f64,
    /// Correlazione normalizzata al ritardo trovato (1 = identiche a meno del guadagno).
    pub correlation: f64,
}

/// FFT complessa in place (radice 2, `re.len()` potenza di due); `inverse` senza la divisione
/// per n.
fn fft(re: &mut [f64], im: &mut [f64], inverse: bool) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = 2.0 * std::f64::consts::PI / len as f64 * if inverse { 1.0 } else { -1.0 };
        let (wr, wi) = (ang.cos(), ang.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0, 0.0);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let (xr, xi) = (re[b] * cr - im[b] * ci, re[b] * ci + im[b] * cr);
                re[b] = re[a] - xr;
                im[b] = im[a] - xi;
                re[a] += xr;
                im[a] += xi;
                let t = cr * wr - ci * wi;
                ci = cr * wi + ci * wr;
                cr = t;
            }
        }
        len <<= 1;
    }
}

/// Correlazione normalizzata fra `a[i0 + n]` e `b[n]` sui campioni dove esistono entrambi, con
/// le energie dei due tratti.
fn correlation(a: &[f32], b: &[f32], i0: isize) -> Option<(f64, f64, f64)> {
    let (mut ab, mut aa, mut bb, mut n) = (0.0, 0.0, 0.0, 0usize);
    for (j, &y) in b.iter().enumerate() {
        let i = i0 + j as isize;
        if i < 0 || i as usize >= a.len() {
            continue;
        }
        let (x, y) = (a[i as usize] as f64, y as f64);
        ab += x * y;
        aa += x * x;
        bb += y * y;
        n += 1;
    }
    if n < 100 || aa <= 0.0 || bb <= 0.0 {
        return None;
    }
    Some((ab / (aa * bb).sqrt(), aa, bb))
}

/// Cerca il ritardo fra `main` (iniziata all'istante `main_start`) e `copy` (iniziata a
/// `copy_start`), fra 0 e `max_delay` secondi, a `rate` Hz, con la correlazione incrociata
/// "PHAT" (spettro sbiancato: conta la fase di tutte le frequenze allo stesso modo, così i toni
/// lunghi non danno picchi uguali a ogni periodo). Il livello è il rapporto delle energie al
/// ritardo trovato. `None` se le registrazioni non si sovrappongono abbastanza o sono silenzio.
pub fn delay_and_gain(main: &[f32], main_start: f64, copy: &[f32], copy_start: f64, rate: u32, max_delay: f64) -> Option<Measurement> {
    let fs = rate as f64;
    // copy[j] è all'istante copy_start + j/fs e corrisponde a main all'istante meno il ritardo:
    // indice main = j + base − ritardo·fs.
    let base = ((copy_start - main_start) * fs).round() as isize;
    let max_lag = (max_delay * fs).ceil() as isize;
    // Il tratto di main che può corrispondere a copy, per ritardi fra 0 e max_delay.
    let s0 = (base - max_lag).max(0);
    let s1 = (base + copy.len() as isize).min(main.len() as isize);
    if s1 - s0 < copy.len() as isize / 2 {
        return None;
    }
    let a = &main[s0 as usize..s1 as usize];
    let n = (a.len() + copy.len()).next_power_of_two();
    let (mut ar, mut ai) = (vec![0.0; n], vec![0.0; n]);
    let (mut br, mut bi) = (vec![0.0; n], vec![0.0; n]);
    for (d, &x) in ar.iter_mut().zip(a) {
        *d = x as f64;
    }
    for (d, &x) in br.iter_mut().zip(copy) {
        *d = x as f64;
    }
    fft(&mut ar, &mut ai, false);
    fft(&mut br, &mut bi, false);
    // A · conj(B), sbiancato.
    for k in 0..n {
        let (re, im) = (ar[k] * br[k] + ai[k] * bi[k], ai[k] * br[k] - ar[k] * bi[k]);
        let mag = (re * re + im * im).sqrt();
        let (re, im) = if mag > 1e-12 { (re / mag, im / mag) } else { (0.0, 0.0) };
        ar[k] = re;
        ai[k] = im;
    }
    fft(&mut ar, &mut ai, true);
    // r[k] = Σ a[j + k]·b[j]: k = base − ritardo − s0.
    let mut best: Option<(f64, isize)> = None;
    for d in 0..=max_lag {
        let k = base - d - s0;
        if k < 0 || k as usize >= n {
            continue;
        }
        let v = ar[k as usize];
        if best.is_none_or(|(bv, _)| v > bv) {
            best = Some((v, d));
        }
    }
    let (_, d) = best?;
    let (c, aa, bb) = correlation(main, copy, base - d)?;
    Some(Measurement { delay: d as f64 / fs, gain_db: 10.0 * (bb / aa).log10(), correlation: c })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un segnale musicale finto, deterministico: due toni lunghi (che da soli darebbero picchi di
    /// correlazione uguali a ogni periodo comune, 18 ms), un rumore e un inviluppo che cambia.
    fn music(n: usize) -> Vec<f32> {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        (0..n)
            .map(|k| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let noise = (seed >> 11) as f64 / (1u64 << 53) as f64 - 0.5;
                let t = k as f64 / 48_000.0;
                let env = 0.5 + 0.5 * (2.0 * std::f64::consts::PI * 1.3 * t).sin() * (2.0 * std::f64::consts::PI * 0.37 * t).cos();
                let x = (2.0 * std::f64::consts::PI * 220.0 * t).sin() + 0.5 * (2.0 * std::f64::consts::PI * 1375.0 * t).sin() + 0.2 * noise;
                (0.3 * env * x) as f32
            })
            .collect()
    }

    #[test]
    fn ritardo_e_livello() {
        let src = music(48_000 * 6);
        // La copia: 87,3 ms di ritardo, −3 dB, registrata a partire da 1,25 s dopo il principale.
        let delay = 0.0873;
        let gain = 10f32.powf(-3.0 / 20.0);
        let (main_start, copy_start) = (100.0, 101.25);
        let main = &src[..48_000 * 5];
        let copy: Vec<f32> = (0..48_000 * 3)
            .map(|j| {
                let t = copy_start + j as f64 / 48_000.0 - delay - main_start;
                let i = (t * 48_000.0).round() as usize;
                src[i] * gain
            })
            .collect();
        let m = delay_and_gain(main, main_start, &copy, copy_start, 48_000, 0.5).unwrap();
        assert!((m.delay - delay).abs() < 1.0 / 48_000.0, "ritardo {:.5} s", m.delay);
        assert!((m.gain_db + 3.0).abs() < 0.01, "livello {:.3} dB", m.gain_db);
        assert!(m.correlation > 0.999, "correlazione {}", m.correlation);
        // Silenzio: niente misura.
        assert!(delay_and_gain(&vec![0.0; 48_000], 0.0, &vec![0.0; 48_000], 0.0, 48_000, 0.5).is_none());
    }
}

