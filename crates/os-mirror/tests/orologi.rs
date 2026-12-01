//! Il nucleo della copia con due orologi simulati (doc 12.18, passo W1): la cattura e la
//! riproduzione vanno a frequenze vere un po' diverse, a blocchi di periodi diversi, con eventi
//! irregolari, come i thread di WASAPI. Le prove guardano la coda (mai vuota né piena dopo
//! l'avvio), la deriva stimata e la qualità del suono che esce.

use os_mirror::{link, Config, Receiver, Sender, Stats};

const RATE: u32 = 48_000;

/// Un generatore pseudo-casuale piccolo, per le irregolarità degli eventi (sempre le stesse).
struct Lcg(u64);

impl Lcg {
    /// In [-1, 1).
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
    }
}

/// Un buco o una raffica della cattura.
#[derive(Clone, Copy)]
enum Event {
    /// Dal secondo `at` la cattura si ferma per `seconds` e quei frame si perdono (per esempio
    /// un cambio di dispositivo).
    Gap { at: f64, seconds: f64 },
    /// Al secondo `at` arrivano in più, tutti insieme, `seconds` di audio.
    Burst { at: f64, seconds: f64 },
}

struct Sim {
    channels: usize,
    /// Scarti delle frequenze vere dalla nominale, in ppm.
    capture_ppm: f64,
    render_ppm: f64,
    capture_period: usize,
    render_period: usize,
    /// Irregolarità massima degli eventi, in secondi.
    jitter: f64,
    seconds: f64,
    event: Option<Event>,
    /// Seno all'ingresso (Hz); 0 = rumore deterministico.
    tone: f64,
    /// Da quale secondo registrare l'uscita (canale 0).
    record_from: Option<f64>,
    /// Spostamento degli istanti dei pacchetti di cattura dall.'istante vero, in secondi (la
    /// loopback di Windows li dà circa 20 ms dopo l.'arrivo).
    stamp_offset: f64,
    /// Passare a `push` anche l.'istante di arrivo del pacchetto.
    arrival: bool,
}

struct Run {
    stats: Stats,
    dropped: u64,
    /// Contatori al tempo `settle` (per contare solo quello che succede dopo l'avvio).
    at_settle: Stats,
    recorded: Vec<f32>,
    true_ratio: f64,
    /// Rapporto medio degli ultimi 60 s simulati.
    mean_ratio: f64,
    /// Riempimento medio più basso e più alto dopo l'avvio, in frame.
    fill_range: (f64, f64),
}

impl Sim {
    fn new(capture_ppm: f64, render_ppm: f64) -> Sim {
        Sim { channels: 1, capture_ppm, render_ppm, capture_period: 480, render_period: 144, jitter: 0.001, seconds: 600.0, event: None, tone: 1000.0, record_from: None, stamp_offset: 0.0, arrival: true }
    }

    fn run(&self, settle: f64) -> Run {
        let cfg = Config::new(self.channels, RATE, self.capture_period, self.render_period);
        let (mut tx, mut rx, _volume): (Sender, Receiver, _) = link(cfg);
        let fc = RATE as f64 * (1.0 + self.capture_ppm * 1e-6);
        let fr = RATE as f64 * (1.0 + self.render_ppm * 1e-6);
        let (pc, pr) = (self.capture_period, self.render_period);
        let mut rng = Lcg(12345);
        let (mut kc, mut kr) = (0u64, 0u64);
        let mut sample = 0u64; // frame d'ingresso generati
        let mut cap_buf = vec![0f32; pc * self.channels];
        let mut out = vec![0f32; pr * self.channels];
        let mut recorded = Vec::new();
        let (mut ratio_sum, mut ratio_n) = (0.0, 0u64);
        let mut fill_range = (f64::MAX, f64::MIN);
        let mut at_settle = None;
        let mut event_done = false;
        // Istante di un evento: quello regolare del dispositivo più un ritardo irregolare (il
        // thread si sveglia tardi), che non supera mezzo periodo.
        let jit = |rng: &mut Lcg, period: f64| rng.next().abs() * self.jitter.min(period * 0.45);
        let mut t_c = pc as f64 / fc + jit(&mut rng, pc as f64 / fc);
        let mut t_r = pr as f64 / fr + jit(&mut rng, pr as f64 / fr);
        let gen = |buf: &mut [f32], sample: &mut u64, channels: usize| {
            for frame in buf.chunks_exact_mut(channels) {
                let k = *sample as f64;
                let x = if self.tone > 0.0 {
                    0.5 * (2.0 * std::f64::consts::PI * self.tone * k / RATE as f64).sin()
                } else {
                    0.3 * ((k * 0.618_034).fract() - 0.5)
                };
                frame.fill(x as f32);
                *sample += 1;
            }
        };
        while t_c.min(t_r) < self.seconds {
            if t_c <= t_r {
                gen(&mut cap_buf, &mut sample, self.channels);
                let mut deliver = true;
                match self.event {
                    Some(Event::Gap { at, seconds }) if t_c >= at && t_c < at + seconds => deliver = false,
                    Some(Event::Burst { at, seconds }) if t_c >= at && !event_done => {
                        event_done = true;
                        let mut extra = vec![0f32; (seconds * RATE as f64) as usize * self.channels];
                        gen(&mut extra, &mut sample, self.channels);
                        tx.push(&extra, f64::NAN, f64::NAN);
                    }
                    _ => {}
                }
                if deliver {
                    // L'istante del dispositivo in cui è stato catturato l'ultimo frame (con lo
                    // spostamento, se c'è) e quello in cui il pacchetto arriva al thread.
                    let arrived = if self.arrival { t_c } else { f64::NAN };
                    tx.push(&cap_buf, (kc + 1) as f64 * pc as f64 / fc + self.stamp_offset, arrived);
                }
                kc += 1;
                t_c = (kc + 1) as f64 * pc as f64 / fc + jit(&mut rng, pc as f64 / fc);
            } else {
                // L'istante del dispositivo che riproduce (su Windows da IAudioClock).
                rx.pull(&mut out, (kr + 1) as f64 * pr as f64 / fr);
                if self.record_from.is_some_and(|r| t_r >= r) {
                    recorded.extend(out.iter().step_by(self.channels));
                }
                if t_r >= self.seconds - 60.0 {
                    ratio_sum += rx.stats().ratio;
                    ratio_n += 1;
                }
                if t_r >= settle && !rx.stats().waiting {
                    fill_range = (fill_range.0.min(rx.stats().fill), fill_range.1.max(rx.stats().fill));
                }
                if at_settle.is_none() && t_r >= settle {
                    at_settle = Some(rx.stats().clone());
                }
                kr += 1;
                t_r = (kr + 1) as f64 * pr as f64 / fr + jit(&mut rng, pr as f64 / fr);
            }
        }
        Run { stats: rx.stats().clone(), dropped: tx.dropped(), at_settle: at_settle.unwrap_or_default(), recorded, true_ratio: fc / fr, mean_ratio: ratio_sum / ratio_n.max(1) as f64, fill_range }
    }
}

fn after_settle(r: &Run) -> (u64, u64) {
    (r.stats.underruns - r.at_settle.underruns, r.stats.skips - r.at_settle.skips)
}

/// Scarto del rapporto medio degli ultimi 60 s da quello vero, in ppm: la deriva corretta.
fn drift_error(r: &Run) -> f64 {
    (r.mean_ratio - r.true_ratio) * 1e6
}

#[test]
fn la_deriva_si_corregge() {
    let target = Config::new(1, RATE, 480, 144).target_frames as f64;
    for (c, p) in [(200.0, 0.0), (-300.0, 0.0), (0.0, 150.0), (1000.0, -1000.0)] {
        let mut sim = Sim::new(c, p);
        sim.tone = 0.0;
        let r = sim.run(120.0);
        let ppm = drift_error(&r);
        eprintln!("cattura {c:+} ppm, riproduzione {p:+} ppm: rapporto vero {:.6}, deriva stimata {:+.1} ppm (rapporto medio {ppm:+.3} ppm dal vero), riempimento {:.0}/{target:.0} frame, buchi {} scarti {} persi {}", r.true_ratio, r.stats.drift_ppm, r.stats.fill, r.stats.underruns, r.stats.skips, r.dropped);
        assert_eq!(after_settle(&r), (0, 0), "{c}/{p} ppm: nessun buco né scarto dopo l'avvio");
        assert_eq!(r.dropped, 0);
        assert!(ppm.abs() < 1.0, "{c}/{p} ppm: rapporto medio fuori di {ppm:.2} ppm");
        assert!((r.stats.fill - target).abs() < RATE as f64 * 0.001, "{c}/{p} ppm: riempimento {:.0} invece di {target:.0}", r.stats.fill);
    }
}

#[test]
fn periodi_diversi_e_irregolari() {
    for (pc, pr, jitter) in [(480, 480, 0.002), (144, 1024, 0.002), (1056, 96, 0.003)] {
        let mut sim = Sim::new(150.0, -50.0);
        sim.capture_period = pc;
        sim.render_period = pr;
        sim.jitter = jitter;
        sim.seconds = 300.0;
        sim.tone = 0.0;
        let r = sim.run(120.0);
        let target = Config::new(1, RATE, pc, pr).target_frames as f64;
        eprintln!("periodi {pc}/{pr}, irregolarità {:.0} ms: buchi {} scarti {} (dopo l'avvio {:?}), rapporto medio {:+.3} ppm dal vero, riempimento medio fra {:.0} e {:.0} (voluto {target:.0})", jitter * 1e3, r.stats.underruns, r.stats.skips, after_settle(&r), drift_error(&r), r.fill_range.0, r.fill_range.1);
        assert_eq!(after_settle(&r), (0, 0), "periodi {pc}/{pr}");
        // Con periodi uguali i due treni di eventi scorrono l'uno sull'altro in circa un minuto
        // (200 ppm di 10 ms), e il riempimento medio ondeggia di qualche frame con loro: il
        // rapporto medio di un minuto non è esatto, ma il riempimento resta a meno di 1 ms.
        assert!(drift_error(&r).abs() < 3.0, "periodi {pc}/{pr}: rapporto medio {:+.3} ppm dal vero", drift_error(&r));
        assert!(r.fill_range.0 > target - 48.0 && r.fill_range.1 < target + 48.0, "periodi {pc}/{pr}: riempimento fra {:.0} e {:.0}", r.fill_range.0, r.fill_range.1);
    }
}

/// Il caso trovato sulla macchina Windows in W2 (doc 12.18, "Causa degli episodi della stima
/// della deriva"): periodi uguali di 10 ms, due treni di eventi che scorrono di 23 ppm l'uno
/// sull'altro, istanti della loopback spostati di +19,6 ms rispetto all'arrivo dei pacchetti.
/// Senza l'istante di arrivo la stima dagli istanti resta sempre sotto la coda e non serve: ogni
/// volta che i due treni si incrociano (ogni ~435 s) il riempimento ondeggia di qualche ms. Con
/// l'arrivo lo spostamento si toglie e il riempimento resta fermo.
#[test]
fn istanti_della_loopback_spostati() {
    let target = Config::new(1, RATE, 480, 480).target_frames as f64;
    let mut sim = Sim::new(23.0, 0.0);
    sim.capture_period = 480;
    sim.render_period = 480;
    sim.jitter = 0.002;
    sim.seconds = 1000.0;
    sim.tone = 0.0;
    sim.stamp_offset = 0.0196;
    let mut ranges = Vec::new();
    for arrival in [false, true] {
        sim.arrival = arrival;
        let r = sim.run(120.0);
        let range = (r.fill_range.0 - target, r.fill_range.1 - target);
        eprintln!("istanti spostati, arrivo {arrival}: riempimento medio fra {:+.0} e {:+.0} frame dal voluto, buchi {} scarti {} dopo l'avvio {:?}, rapporto medio {:+.3} ppm dal vero", range.0, range.1, r.stats.underruns, r.stats.skips, after_settle(&r), drift_error(&r));
        assert_eq!(after_settle(&r), (0, 0), "arrivo {arrival}");
        ranges.push(range);
    }
    let (without, with) = (ranges[0], ranges[1]);
    assert!(with.0 > -48.0 && with.1 < 48.0, "con l'arrivo il riempimento resta entro 1 ms: {with:?}");
    assert!(without.1 - without.0 > 2.0 * (with.1 - with.0), "senza l'arrivo ondeggia di più (è il difetto visto in W2): {without:?} contro {with:?}");
}

#[test]
fn buco_e_raffica_della_cattura() {
    // Buco di 300 ms: un periodo (o pochi) di silenzio, poi si riparte e basta.
    let mut sim = Sim::new(100.0, 0.0);
    sim.seconds = 300.0;
    sim.tone = 0.0;
    sim.event = Some(Event::Gap { at: 150.0, seconds: 0.3 });
    let r = sim.run(120.0);
    eprintln!("buco: buchi {} scarti {} dopo l'avvio {:?}", r.stats.underruns, r.stats.skips, after_settle(&r));
    assert_eq!(after_settle(&r), (1, 0), "un buco solo, poi niente");
    assert!(drift_error(&r).abs() < 1.0, "la stima della deriva resta: {:+.2} ppm", drift_error(&r));
    // Raffica di 400 ms: un solo scarto, nessun buco.
    sim.event = Some(Event::Burst { at: 150.0, seconds: 0.4 });
    let r = sim.run(120.0);
    eprintln!("raffica: buchi {} scarti {} ({} frame) dopo l'avvio {:?}, persi {}", r.stats.underruns, r.stats.skips, r.stats.skipped_frames, after_settle(&r), r.dropped);
    assert_eq!(after_settle(&r), (0, 1), "uno scarto solo");
    assert_eq!(r.dropped, 0, "la coda ha posto per la raffica");
}

/// Rapporto segnale/(rumore + distorsione) di un seno registrato, in dB. A finestre di 1024
/// campioni, in ognuna il seno che ci sta meglio alla frequenza attesa con ampiezza e fase libere e
/// lentamente variabili (termini lineari): così non conta la lenta deriva di fase che viene dalle
/// piccole oscillazioni del ritardo (pochi frame in decine di secondi, inudibili), conta tutto il
/// resto.
#[allow(clippy::needless_range_loop)] // eliminazione di Gauss-Jordan: gli indici sono più chiari
fn sine_snr(x: &[f32], freq_per_sample: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq_per_sample;
    let (mut sig, mut err) = (0.0, 0.0);
    for (k, win) in x.as_chunks::<1024>().0.iter().enumerate() {
        let start = (k * 1024) as f64;
        let basis = |n: usize| {
            let t = start + n as f64;
            let (s, c) = (w * t).sin_cos();
            let u = (n as f64 - 512.0) / 512.0;
            [s, c, u * s, u * c]
        };
        // Equazioni normali 4×4, risolte con Gauss-Jordan.
        let mut m = [[0f64; 5]; 4];
        for (n, &v) in win.iter().enumerate() {
            let b = basis(n);
            for i in 0..4 {
                for j in 0..4 {
                    m[i][j] += b[i] * b[j];
                }
                m[i][4] += b[i] * v as f64;
            }
        }
        for i in 0..4 {
            let p = m[i][i];
            for j in i..5 {
                m[i][j] /= p;
            }
            for r in 0..4 {
                if r != i {
                    let f = m[r][i];
                    for j in i..5 {
                        m[r][j] -= f * m[i][j];
                    }
                }
            }
        }
        for (n, &v) in win.iter().enumerate() {
            let b = basis(n);
            let y: f64 = (0..4).map(|i| m[i][4] * b[i]).sum();
            sig += y * y;
            err += (v as f64 - y) * (v as f64 - y);
        }
    }
    10.0 * (sig / err).log10()
}

#[test]
fn qualita_con_la_deriva() {
    for tone in [1000.0, 10_000.0] {
        let mut sim = Sim::new(250.0, -40.0);
        sim.seconds = 150.0;
        sim.tone = tone;
        sim.channels = 2;
        sim.record_from = Some(148.0);
        let r = sim.run(120.0);
        // Nel tempo dell'uscita il seno ha la frequenza dell'ingresso per il rapporto vero.
        let snr = sine_snr(&r.recorded, tone / RATE as f64 * r.true_ratio);
        eprintln!("seno a {tone} Hz con deriva +250/−40 ppm: {snr:.1} dB su {} frame", r.recorded.len());
        assert_eq!(after_settle(&r), (0, 0));
        assert!(snr > 90.0, "{tone} Hz: {snr:.1} dB");
    }
}
