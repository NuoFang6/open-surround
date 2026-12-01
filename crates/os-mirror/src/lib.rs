//! Copia di un flusso audio fra due dispositivi con orologi diversi (doc 12.18, passo W1).
//!
//! Su Windows open-surround non elabora l'audio (lo fa Dolby Access): per sentirlo su più
//! dispositivi cattura in loopback l'uscita del dispositivo principale, già elaborata da Dolby, e
//! la riproduce sugli altri. Cattura e riproduzione hanno due orologi: anche alla stessa frequenza
//! nominale differiscono di qualche decina o centinaia di ppm, e senza correzione la coda in
//! mezzo prima o poi si svuota o trabocca.
//!
//! Questo crate è il nucleo, senza codice di Windows (lo strato WASAPI è il passo W2):
//! - [`ring`]: la coda fra il thread della cattura e quello della riproduzione;
//! - [`control`]: la stima della deriva dal riempimento della coda;
//! - [`resample`]: il ricampionatore con rapporto vicino a 1 che la corregge;
//! - [`gain`]: la compensazione del volume del principale;
//! - [`measure`]: il ritardo e il livello della copia, misurati da due registrazioni (W2).
//!
//! [`link`] li mette insieme: un [`Sender`] per la cattura e un [`Receiver`] per ogni dispositivo
//! che riceve la copia. Il `Receiver` dà sempre il numero di frame chiesto: silenzio finché la
//! coda non ha il riempimento voluto, e dopo un buco della cattura.
//!
//! **Istanti.** La cattura arriva a pacchetti: contato solo quello che c'è in coda, il
//! riempimento visto dalla riproduzione è un dente di sega, che si confonde con la deriva quando
//! i periodi dei due dispositivi sono vicini (i due treni di eventi scorrono lentamente l'uno
//! sull'altro). Per questo `push` riceve l'istante in cui è stato catturato l'ultimo frame del
//! pacchetto e `pull` l'istante del dispositivo che riproduce, sullo stesso orologio monotono (su
//! Windows il QPC: la posizione dei pacchetti di `IAudioCaptureClient::GetBuffer` e
//! `IAudioClock::GetPosition`). Il riempimento si stima allora come se la cattura arrivasse un
//! frame alla volta. Con `f64::NAN` si usa solo quello che c'è in coda. Gli istanti della
//! loopback sono spostati rispetto all'arrivo dei pacchetti: `push` riceve anche l'arrivo e
//! toglie lo spostamento (W2).

#[cfg(windows)]
pub mod autostart;
pub mod control;
pub mod gain;
pub mod measure;
pub mod plan;
pub mod resample;
pub mod ring;
pub mod status;
#[cfg(windows)]
pub mod session;
#[cfg(windows)]
pub mod wasapi;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use control::Drift;
use gain::{Gain, VolumeHandle};
use resample::Resampler;
use ring::{Consumer, Producer};

/// Parametri di una copia.
#[derive(Clone, Debug)]
pub struct Config {
    pub channels: usize,
    /// Frequenza nominale di cattura e riproduzione (la stessa: conversioni di frequenza e di
    /// formato le fa Windows sul flusso di riproduzione).
    pub rate: u32,
    /// Riempimento voluto della coda, in frame: il ritardo della copia oltre i periodi dei due
    /// dispositivi.
    pub target_frames: usize,
    /// Sopra questo riempimento la coda scarta l'eccesso e torna al valore voluto.
    pub skip_above_frames: usize,
    /// Capacità della coda, in frame.
    pub capacity_frames: usize,
    /// Il periodo di riproduzione più lungo (per preallocare).
    pub max_render_frames: usize,
    /// Il periodo della cattura: la stima del riempimento non va oltre un periodo da quello che
    /// c'è in coda.
    pub capture_period_frames: usize,
    /// Dividere per il volume del principale ([`gain`]).
    pub compensate_volume: bool,
}

impl Config {
    /// Valori per due dispositivi con questi periodi (frame): riempimento voluto pari ai due
    /// periodi più 10 ms di margine per le irregolarità degli eventi.
    pub fn new(channels: usize, rate: u32, capture_period: usize, render_period: usize) -> Config {
        let margin = rate as usize / 100;
        let target = capture_period + render_period + margin;
        Config {
            channels,
            rate,
            target_frames: target,
            skip_above_frames: 2 * target + capture_period,
            capacity_frames: 4 * target + 2 * capture_period + rate as usize / 2,
            max_render_frames: render_period.max(1),
            capture_period_frames: capture_period,
            compensate_volume: true,
        }
    }
}

/// Contatori di una copia.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    /// Periodi di riproduzione senza abbastanza audio (silenzio, poi si riparte dal riempimento
    /// voluto).
    pub underruns: u64,
    /// Volte che la coda è stata riportata al riempimento voluto scartando l'eccesso, e frame
    /// scartati.
    pub skips: u64,
    pub skipped_frames: u64,
    /// Rapporto del ricampionatore e deriva stimata (ppm).
    pub ratio: f64,
    pub drift_ppm: f64,
    /// Riempimento medio, in frame.
    pub fill: f64,
    /// In attesa del riempimento voluto.
    pub waiting: bool,
}

/// Risalita dello spostamento stimato fra gli istanti dei pacchetti e il loro arrivo, in secondi
/// al secondo: lo lascia seguire uno spostamento che cresce, mentre fra un pacchetto e l'altro
/// (pochi ms) resta praticamente fermo sul minimo.
const OFFSET_LEAK: f64 = 1e-4;

/// Il lato della cattura.
pub struct Sender {
    producer: Producer,
    rate: f64,
    written: u64,
    dropped: u64,
    /// Istante in cui il conteggio dei frame scritti sarebbe stato zero, al ritmo nominale:
    /// riassume in un solo valore atomico quanti frame c'erano e quando (vedi `Receiver::fill`).
    origin: Arc<AtomicU64>,
    /// Spostamento fra l'istante dichiarato dei pacchetti e il loro arrivo (vedi `push`), con
    /// l'istante dell'ultimo aggiornamento.
    offset: Option<(f64, f64)>,
}

impl Sender {
    /// Accoda i frame catturati (interleaved); quelli che non ci stanno si perdono.
    /// `end_time`: l'istante dell'ultimo frame secondo il dispositivo, in secondi, sullo stesso
    /// orologio di [`Receiver::pull`]; `f64::NAN` se non c'è. `arrived`: l'istante in cui il
    /// pacchetto è arrivato qui (`f64::NAN` se non c'è).
    ///
    /// Su Windows l'istante della loopback è spostato di circa 20 ms dopo l'arrivo del pacchetto
    /// (doc 12.18, "Causa degli episodi della stima della deriva"): preso così, il riempimento
    /// stimato dagli istanti sarebbe sempre sotto quello in coda e non servirebbe. Con `arrived`
    /// lo spostamento si stima come il minimo di `arrived − end_time` (l'arrivo è in ritardo,
    /// mai in anticipo, sull'istante in cui il pacchetto è disponibile) e si toglie: restano la
    /// regolarità degli istanti del dispositivo e la scala dell'arrivo.
    pub fn push(&mut self, data: &[f32], end_time: f64, arrived: f64) {
        let frames = data.len() / self.producer.channels();
        let written = self.producer.push(data);
        self.dropped += (frames - written) as u64;
        self.written += written as u64;
        let end = self.calibrate(end_time, arrived);
        let origin = end - self.written as f64 / self.rate;
        self.origin.store(origin.to_bits(), Ordering::Release);
    }

    /// L'istante del pacchetto riportato sulla scala dell'arrivo.
    fn calibrate(&mut self, end_time: f64, arrived: f64) -> f64 {
        if !end_time.is_finite() || !arrived.is_finite() {
            return end_time;
        }
        let lag = arrived - end_time;
        let offset = match self.offset {
            Some((offset, at)) => (offset + OFFSET_LEAK * (arrived - at).max(0.0)).min(lag),
            None => lag,
        };
        self.offset = Some((offset, arrived));
        end_time + offset
    }

    /// Frame catturati persi perché la coda era piena.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

/// Il lato della riproduzione, uno per dispositivo che riceve la copia.
pub struct Receiver {
    cfg: Config,
    consumer: Consumer,
    origin: Arc<AtomicU64>,
    /// Frame tolti dalla coda (letti e scartati).
    taken: u64,
    resampler: Resampler,
    drift: Drift,
    gain: Gain,
    volume: VolumeHandle,
    waiting: bool,
    stats: Stats,
    detail: FillDetail,
}

/// Le parti dell'ultima stima del riempimento, in frame (per la diagnosi, `os-mirror --trace`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FillDetail {
    /// In coda e nel ricampionatore.
    pub queued: f64,
    /// Dagli istanti, prima del limite (NAN senza istanti).
    pub estimate: f64,
    /// Quella usata: la stima limitata fra `queued` e `queued` più due periodi di cattura.
    pub fill: f64,
}

/// Una copia: il lato della cattura, quello della riproduzione e il volume del principale.
pub fn link(cfg: Config) -> (Sender, Receiver, VolumeHandle) {
    let (producer, consumer) = ring::ring(cfg.capacity_frames, cfg.channels);
    let cfg_rate = cfg.rate as f64;
    let volume = VolumeHandle::new(cfg.compensate_volume);
    let origin = Arc::new(AtomicU64::new(f64::NAN.to_bits()));
    let receiver = Receiver {
        origin: origin.clone(),
        taken: 0,
        resampler: Resampler::new(cfg.channels, cfg.max_render_frames),
        drift: Drift::new(cfg.rate, cfg.target_frames),
        gain: Gain::new(cfg.rate),
        volume: volume.clone(),
        consumer,
        waiting: true,
        stats: Stats { ratio: 1.0, waiting: true, ..Stats::default() },
        detail: FillDetail::default(),
        cfg,
    };
    (Sender { producer, rate: cfg_rate, written: 0, dropped: 0, origin, offset: None }, receiver, volume)
}

impl Receiver {
    /// Il riempimento in frame: quello che c'è in coda e nel ricampionatore, più i frame che la
    /// cattura ha già preso e non sono ancora arrivati (al più due periodi: quelli dopo l'ultimo
    /// pacchetto e un pacchetto in ritardo), stimati dagli istanti.
    fn fill(&self, now: f64) -> FillDetail {
        let queued = self.consumer.available() as f64 + self.resampler.buffered();
        let origin = f64::from_bits(self.origin.load(Ordering::Acquire));
        if !now.is_finite() || !origin.is_finite() {
            return FillDetail { queued, estimate: f64::NAN, fill: queued };
        }
        let estimate = (now - origin) * self.cfg.rate as f64 - self.taken as f64 + self.resampler.buffered();
        let fill = estimate.clamp(queued, queued + 2.0 * self.cfg.capture_period_frames as f64);
        FillDetail { queued, estimate, fill }
    }

    /// Le parti dell'ultima stima del riempimento.
    pub fn fill_detail(&self) -> FillDetail {
        self.detail
    }

    /// Riempie `out` (interleaved, `channels` canali) con la copia: il numero di frame chiesto dal
    /// dispositivo, sempre. Silenzio mentre la coda si riempie e dopo un buco della cattura.
    /// `now`: l'istante del dispositivo che riproduce, sullo stesso orologio di
    /// [`Sender::push`]; `f64::NAN` se non c'è.
    pub fn pull(&mut self, out: &mut [f32], now: f64) {
        let ch = self.cfg.channels;
        let frames = out.len() / ch;
        self.detail = self.fill(now);
        let mut fill = self.detail.fill;
        if self.waiting {
            if fill < self.cfg.target_frames as f64 {
                out.fill(0.0);
                return self.update_stats();
            }
            self.waiting = false;
            self.drift.restart();
        }
        if fill > self.cfg.skip_above_frames as f64 {
            // Troppo audio in coda (una raffica della cattura): via l'eccesso, una volta sola.
            let excess = fill as usize - self.cfg.target_frames;
            let skipped = self.consumer.skip(excess);
            self.taken += skipped as u64;
            self.stats.skips += 1;
            self.stats.skipped_frames += skipped as u64;
            self.drift.restart();
            fill -= skipped as f64;
        }
        let ratio = self.drift.update(fill, frames as f64 / self.cfg.rate as f64);
        let need = self.resampler.needed(frames, ratio);
        if self.consumer.available() < need {
            // La cattura si è fermata: silenzio e si riparte dal riempimento voluto, con la
            // stima della deriva che resta.
            out.fill(0.0);
            self.stats.underruns += 1;
            self.waiting = true;
            self.resampler.reset();
            self.drift.restart();
            return self.update_stats();
        }
        let dst = self.resampler.append(need);
        let read = self.consumer.read(dst);
        debug_assert_eq!(read, need);
        self.taken += read as u64;
        self.resampler.process(out, ratio);
        self.gain.apply(out, ch, self.volume.target());
        self.update_stats();
    }

    fn update_stats(&mut self) {
        self.stats.ratio = self.drift.ratio();
        self.stats.drift_ppm = self.drift.drift_ppm();
        self.stats.fill = self.drift.average().unwrap_or(0.0);
        self.stats.waiting = self.waiting;
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }
}
