//! Una copia in corso (doc 12.18, W3): la loopback del principale e una riproduzione per ogni
//! dispositivo che riceve la copia, ognuna nel suo thread. La usano `os-mirror run` e il processo
//! di fondo `os-mirror-serve`.
//!
//! Le copie sono indipendenti: un dispositivo che sparisce ferma solo la sua riproduzione (la
//! cattura continua per le altre) e la sessione lo dice in [`Session::copies`]. Un errore della
//! cattura ferma tutto ([`Session::capture_error`]). Per cambiare i dispositivi si ferma la
//! sessione e se ne fa partire un'altra: i cambi sono rari, e il principale non ne risente.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};

use crate::gain::VolumeHandle;
use crate::wasapi::{self, Format, Packet, Trace, Volume};
use crate::{link, Config, Sender, Stats};

/// Una funzione chiamata per ogni pacchetto catturato.
pub type Tap = Box<dyn FnMut(&Packet) + Send>;

/// Opzioni di una sessione.
pub struct Options {
    /// Dividere per il volume del principale (W2: la copia esce a pieno livello).
    pub compensate: bool,
    /// Riempimento della coda oltre i due periodi, in ms.
    pub margin_ms: f64,
    /// Prefisso dei file di traccia (`os-mirror --trace`).
    pub trace: Option<String>,
    /// Chiamata per ogni pacchetto catturato, dal thread della cattura (`os-mirror measure`).
    pub tap: Option<Tap>,
}

impl Default for Options {
    fn default() -> Options {
        Options { compensate: true, margin_ms: 10.0, trace: None, tap: None }
    }
}

/// Un dispositivo che riceve la copia.
pub struct Copy {
    pub id: String,
    pub name: String,
    /// Periodo del dispositivo e riempimento voluto, in frame.
    pub period: usize,
    pub target_frames: usize,
    stats: Arc<Mutex<Stats>>,
    volume: VolumeHandle,
    dropped: Arc<AtomicU64>,
    thread: Option<JoinHandle<Result<()>>>,
    error: Option<String>,
}

impl Copy {
    pub fn stats(&self) -> Stats {
        self.stats.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Frame catturati persi perché la coda di questa copia era piena.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Il guadagno che la compensazione applica adesso.
    pub fn gain(&self) -> f32 {
        self.volume.target()
    }

    /// Il motivo per cui la riproduzione si è fermata, se si è fermata.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn running(&self) -> bool {
        self.error.is_none()
    }
}

/// Una sessione: il principale e le copie.
pub struct Session {
    pub main_id: String,
    pub main_name: String,
    pub format: Arc<Format>,
    pub capture_period: usize,
    pub started: Instant,
    stop: Arc<AtomicBool>,
    capture: Option<JoinHandle<Result<()>>>,
    capture_error: Option<String>,
    copies: Vec<Copy>,
}

fn trace_file(prefix: &Option<String>, name: &str, header: &str) -> Result<Trace> {
    use std::io::Write;
    match prefix {
        None => Ok(None),
        Some(p) => {
            let path = format!("{p}-{name}.csv");
            let mut w = std::io::BufWriter::new(std::fs::File::create(&path).with_context(|| format!("traccia {path}"))?);
            writeln!(w, "{header}")?;
            Ok(Some(w))
        }
    }
}

impl Session {
    /// Fa partire la copia del principale `main` sui dispositivi `copies` (identificativo e nome).
    /// Il thread che chiama deve avere fatto [`wasapi::com_init`].
    pub fn start(main: (&str, &str), copies: &[(String, String)], mut opts: Options) -> Result<Session> {
        let format = Arc::new(wasapi::format_of(main.0).context("formato del principale")?);
        let capture_period = wasapi::period_of(main.0, format.rate)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut senders: Vec<(Sender, Arc<AtomicU64>)> = Vec::new();
        let mut volumes = Vec::new();
        let mut list = Vec::new();
        for (n, (id, name)) in copies.iter().enumerate() {
            let period = wasapi::period_of(id, format.rate).with_context(|| format!("periodo di {name}"))?;
            let mut cfg = Config::new(format.channels, format.rate, capture_period, period);
            let margin = (opts.margin_ms * 1e-3 * format.rate as f64) as usize;
            cfg.target_frames = capture_period + period + margin;
            cfg.skip_above_frames = 2 * cfg.target_frames + capture_period;
            cfg.max_render_frames = 4 * period.max(capture_period);
            cfg.compensate_volume = opts.compensate;
            let target_frames = cfg.target_frames;
            let (tx, rx, vol) = link(cfg);
            let dropped = Arc::new(AtomicU64::new(0));
            senders.push((tx, dropped.clone()));
            volumes.push(vol.clone());
            let stats = Arc::new(Mutex::new(Stats::default()));
            let trace = trace_file(&opts.trace, &format!("copia{}", n + 1), "qpc_ora,qpc_posizione,posizione,padding,frame,in_coda,stima,riempimento,rapporto,buchi")?;
            let thread = {
                let (id, format, stop, stats) = (id.clone(), format.clone(), stop.clone(), stats.clone());
                std::thread::Builder::new().name(format!("copia {name}")).spawn(move || wasapi::render(&id, &format, rx, &stop, &stats, trace))?
            };
            list.push(Copy { id: id.clone(), name: name.clone(), period, target_frames, stats, volume: vol, dropped, thread: Some(thread), error: None });
        }
        let capture = {
            let trace = trace_file(&opts.trace, "cattura", "qpc_poll,qpc_pacchetto,frame,posizione,flag")?;
            let (id, format, stop) = (main.0.to_string(), format.clone(), stop.clone());
            let mut tap = opts.tap.take();
            std::thread::Builder::new().name("cattura".into()).spawn(move || {
                let mut volume_at = Instant::now() - Duration::from_secs(1);
                let mut volume: Option<Volume> = None;
                wasapi::loopback(&id, &format, &stop, trace, |p| {
                    for (tx, dropped) in senders.iter_mut() {
                        tx.push(p.data, p.end, p.arrived);
                        dropped.store(tx.dropped(), Ordering::Relaxed);
                    }
                    if volume_at.elapsed() >= Duration::from_millis(100) {
                        volume_at = Instant::now();
                        if volume.is_none() {
                            volume = Volume::of(&id).ok();
                        }
                        if let Some(v) = &volume {
                            let (level, muted) = v.read();
                            for h in &volumes {
                                h.set_main_volume(level, muted);
                            }
                        }
                    }
                    if let Some(t) = tap.as_mut() {
                        t(&p);
                    }
                })
            })?
        };
        Ok(Session {
            main_id: main.0.to_string(),
            main_name: main.1.to_string(),
            format,
            capture_period,
            started: Instant::now(),
            stop,
            capture: Some(capture),
            capture_error: None,
            copies: list,
        })
    }

    /// Raccoglie i thread finiti: una copia finita ha il suo errore, la cattura finita ferma tutto.
    pub fn update(&mut self) {
        for c in &mut self.copies {
            if c.thread.as_ref().is_some_and(|t| t.is_finished()) {
                let r = c.thread.take().unwrap().join();
                c.error = Some(match r {
                    Ok(Ok(())) => "fermata".into(),
                    Ok(Err(e)) => wasapi::describe(&e),
                    Err(_) => "la riproduzione è terminata con un panic".into(),
                });
            }
        }
        if self.capture.as_ref().is_some_and(|t| t.is_finished()) {
            let r = self.capture.take().unwrap().join();
            self.capture_error = Some(match r {
                Ok(Ok(())) => "fermata".into(),
                Ok(Err(e)) => wasapi::describe(&e),
                Err(_) => "la cattura è terminata con un panic".into(),
            });
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    pub fn copies(&self) -> &[Copy] {
        &self.copies
    }

    /// Il motivo per cui la cattura del principale si è fermata, se si è fermata.
    pub fn capture_error(&self) -> Option<&str> {
        self.capture_error.as_deref()
    }

    /// Ferma tutto e aspetta i thread. Restituisce il primo errore (per `os-mirror run`).
    pub fn stop(mut self) -> Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        let mut first = None;
        let threads = self.capture.take().into_iter().chain(self.copies.iter_mut().filter_map(|c| c.thread.take()));
        for t in threads {
            match t.join() {
                Ok(Err(e)) => {
                    first.get_or_insert(e);
                }
                Err(_) => {
                    first.get_or_insert(anyhow!("un thread è terminato con un panic"));
                }
                Ok(Ok(())) => {}
            }
        }
        // Errori già raccolti da `update`.
        if first.is_none() {
            if let Some(e) = self.capture_error.as_ref().filter(|e| *e != "fermata") {
                return Err(anyhow!("cattura dal principale: {e}"));
            }
            if let Some(c) = self.copies.iter().find(|c| c.error.as_ref().is_some_and(|e| e != "fermata")) {
                return Err(anyhow!("riproduzione su {}: {}", c.name, c.error.as_deref().unwrap_or_default()));
            }
        }
        first.map_or(Ok(()), Err)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.capture.take() {
            let _ = t.join();
        }
        for c in &mut self.copies {
            if let Some(t) = c.thread.take() {
                let _ = t.join();
            }
        }
    }
}
