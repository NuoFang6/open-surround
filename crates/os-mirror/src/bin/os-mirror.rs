//! os-mirror: copia l'uscita del dispositivo principale su altri dispositivi, su Windows (doc
//! 12.18, passo W2).
//!
//! Cattura in loopback l'uscita del principale (con Dolby Atmos for Headphones è già elaborata da
//! Dolby Access) e la riproduce sugli altri dispositivi in modalità condivisa; Windows converte
//! formato e frequenza se servono (AUTOCONVERTPCM), il nucleo `os_mirror` corregge la deriva fra
//! gli orologi e compensa il volume del principale. È lo strumento per le prove: il processo di
//! fondo che segue la scelta della finestra è `os-mirror-serve` (W3).
//!
//! Uso:
//!   os-mirror list
//!   os-mirror run --to <dispositivo> [--to <dispositivo> …] [opzioni]
//!   os-mirror measure --to <dispositivo> [opzioni]
//!     --from <dispositivo>  il principale (default: l'uscita predefinita di Windows)
//!     --seconds <n>         durata (default: fino a Invio)
//!     --no-compensate       la copia segue il volume del principale
//!     --margin-ms <n>       riempimento della coda oltre i due periodi (default 10)
//!     --trace <prefisso>    scrive <prefisso>-cattura.csv e <prefisso>-copia<n>.csv: un pacchetto
//!                           o un periodo per riga, con gli istanti e le parti del riempimento
//!   <dispositivo>: le prime cifre dell'identificativo, come le mostra `list`, o una parte del
//!   nome. `run` stampa ogni secondo, per ogni copia, riempimento, deriva stimata, buchi, scarti,
//!   frame persi e guadagno. `measure` fa come `run` con una copia sola e in più registra in
//!   loopback anche il dispositivo che la riceve: dopo 20 s confronta le due registrazioni e dice
//!   il ritardo e il livello della copia rispetto al principale (con la musica che suona).

#[cfg(not(windows))]
fn main() {
    eprintln!("os-mirror funziona solo su Windows; il nucleo della copia si prova ovunque con cargo test -p os-mirror");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    win::main()
}

#[cfg(windows)]
mod win {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use anyhow::{anyhow, bail, Context, Result};
    use os_mirror::measure::delay_and_gain;
    use os_mirror::session::{Options, Session};
    use os_mirror::wasapi::{self, Endpoint};

    /// Inizio e durata della registrazione di `measure`, in secondi dall'avvio.
    const MEASURE_FROM: f64 = 10.0;
    const MEASURE_SECONDS: f64 = 10.0;

    fn find<'a>(all: &'a [Endpoint], what: &str) -> Result<&'a Endpoint> {
        let w = what.to_lowercase();
        let hits: Vec<&Endpoint> = all.iter().filter(|e| e.short().starts_with(&w) || e.name.to_lowercase().contains(&w)).collect();
        match hits.as_slice() {
            [one] => Ok(one),
            [] => bail!("nessun dispositivo di uscita corrisponde a {what:?} (vedi os-mirror list)"),
            _ => bail!("{what:?} corrisponde a più dispositivi: {}", hits.iter().map(|e| e.name.as_str()).collect::<Vec<_>>().join(", ")),
        }
    }

    /// Una registrazione mono (media dei canali) con l'istante del primo campione.
    #[derive(Default)]
    struct Recording {
        start: Option<f64>,
        samples: Vec<f32>,
    }

    impl Recording {
        /// Aggiunge un pacchetto che comincia all'istante `t0` se cade nella finestra di misura.
        fn add(&mut self, data: &[f32], channels: usize, t0: f64, since_start: f64) {
            if !(MEASURE_FROM..=MEASURE_FROM + MEASURE_SECONDS).contains(&since_start) || !t0.is_finite() {
                return;
            }
            if self.start.is_none() {
                self.start = Some(t0);
            }
            self.samples.extend(data.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32));
        }
    }

    struct Args {
        command: String,
        from: Option<String>,
        to: Vec<String>,
        seconds: Option<f64>,
        compensate: bool,
        margin_ms: f64,
        trace: Option<String>,
    }

    fn usage() -> String {
        include_str!("os-mirror.rs").lines().take_while(|l| l.starts_with("//!")).map(|l| l.trim_start_matches("//!")).collect::<Vec<_>>().join("\n")
    }

    fn parse() -> Result<Args> {
        let mut it = std::env::args().skip(1);
        let command = it.next().ok_or_else(|| anyhow!("{}", usage()))?;
        let mut a = Args { command, from: None, to: Vec::new(), seconds: None, compensate: true, margin_ms: 10.0, trace: None };
        while let Some(flag) = it.next() {
            let mut val = || it.next().with_context(|| format!("manca il valore di {flag}"));
            match flag.as_str() {
                "--from" => a.from = Some(val()?),
                "--to" => a.to.push(val()?),
                "--seconds" => a.seconds = Some(val()?.parse()?),
                "--no-compensate" => a.compensate = false,
                "--margin-ms" => a.margin_ms = val()?.parse()?,
                "--trace" => a.trace = Some(val()?),
                "-h" | "--help" => {
                    eprintln!("{}", usage());
                    std::process::exit(0);
                }
                _ => bail!("opzione sconosciuta: {flag} (vedi --help)"),
            }
        }
        Ok(a)
    }

    pub fn main() -> Result<()> {
        let args = parse()?;
        wasapi::com_init()?;
        let all = wasapi::endpoints()?;
        let default = wasapi::default_endpoint_id().unwrap_or_default();
        match args.command.as_str() {
            "list" => {
                for e in &all {
                    let mark = if e.id == default { " (predefinito)" } else { "" };
                    let detail = match wasapi::format_of(&e.id) {
                        Ok(f) => {
                            let p = wasapi::period_of(&e.id, 48_000).unwrap_or(0);
                            format!("{} canali, {} Hz, periodo {:.1} ms", f.channels, f.rate, p as f64 / 48.0)
                        }
                        Err(err) => format!("{err:#}"),
                    };
                    println!("{}  {}{mark}\n          {detail}", e.short(), e.name);
                }
                Ok(())
            }
            "run" | "measure" => run(&args, &all, &default),
            _ => bail!("comando sconosciuto: {} (list, run, measure)", args.command),
        }
    }

    fn run(args: &Args, all: &[Endpoint], default: &str) -> Result<()> {
        let measure = args.command == "measure";
        let main_ep = match &args.from {
            Some(w) => find(all, w)?,
            None => all.iter().find(|e| e.id == default).ok_or_else(|| anyhow!("nessuna uscita predefinita"))?,
        };
        if args.to.is_empty() || (measure && args.to.len() != 1) {
            bail!("serve --to <dispositivo>{}", if measure { " (uno solo con measure)" } else { "" });
        }
        let targets: Vec<&Endpoint> = args.to.iter().map(|w| find(all, w)).collect::<Result<_>>()?;
        if targets.iter().any(|t| t.id == main_ep.id) {
            bail!("il principale non può ricevere la copia");
        }
        let main_rec = Arc::new(Mutex::new(Recording::default()));
        let mut opts = Options { compensate: args.compensate, margin_ms: args.margin_ms, trace: args.trace.clone(), tap: None };
        let channels = wasapi::format_of(&main_ep.id)?.channels;
        let started = Instant::now();
        if measure {
            let rec = main_rec.clone();
            opts.tap = Some(Box::new(move |p| {
                if let Ok(mut r) = rec.try_lock() {
                    r.add(p.data, channels, p.start, started.elapsed().as_secs_f64());
                }
            }));
        }
        let copies: Vec<(String, String)> = targets.iter().map(|t| (t.id.clone(), t.name.clone())).collect();
        let mut session = Session::start((&main_ep.id, &main_ep.name), &copies, opts)?;
        let format = session.format.clone();
        println!("principale: {} ({} canali, {} Hz, periodo {} frame)", main_ep.name, format.channels, format.rate, session.capture_period);
        for c in session.copies() {
            println!("copia su: {} (periodo {} frame, riempimento voluto {:.1} ms)", c.name, c.period, c.target_frames as f64 * 1e3 / format.rate as f64);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let copy_rec = Arc::new(Mutex::new(Recording::default()));
        let mut copy_capture = None;
        if measure {
            let (id, format, stop, rec) = (targets[0].id.clone(), format.clone(), stop.clone(), copy_rec.clone());
            copy_capture = Some(std::thread::spawn(move || {
                wasapi::loopback(&id, &format, &stop, None, |p| {
                    if let Ok(mut r) = rec.try_lock() {
                        r.add(p.data, format.channels, p.start, started.elapsed().as_secs_f64());
                    }
                })
                .map_err(|e| anyhow!("cattura dalla copia: {e:#}"))
            }));
            println!("misura: dal secondo {MEASURE_FROM} per {MEASURE_SECONDS} s, con la musica che suona; il volume del dispositivo della copia conta nel livello");
        }
        {
            let stop = stop.clone();
            std::thread::spawn(move || {
                // Solo un Invio vero ferma: con lo stdin chiuso o vuoto (EOF, processo
                // lanciato senza console) `read_line` torna subito con 0 e non deve fermare.
                let mut line = String::new();
                if matches!(std::io::stdin().read_line(&mut line), Ok(n) if n > 0) {
                    stop.store(true, Ordering::Relaxed);
                }
            });
        }
        println!("Invio per fermare");
        let mut measured = false;
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(1));
            session.update();
            let elapsed = started.elapsed().as_secs_f64();
            for c in session.copies() {
                let s = c.stats();
                println!(
                    "{elapsed:6.0} s  {}: riempimento {:.1} ms{}, deriva {:+.1} ppm, rapporto {:.6}, buchi {}, scarti {}, persi {}, guadagno {:.2}",
                    c.name,
                    s.fill * 1e3 / format.rate as f64,
                    if s.waiting { " (in attesa)" } else { "" },
                    s.drift_ppm,
                    s.ratio,
                    s.underruns,
                    s.skips,
                    c.dropped(),
                    c.gain(),
                );
            }
            if measure && !measured && elapsed > MEASURE_FROM + MEASURE_SECONDS + 1.0 {
                measured = true;
                let (m, c) = (main_rec.lock().unwrap(), copy_rec.lock().unwrap());
                // L'ultimo terzo della registrazione della copia, contro tutta quella del principale.
                let tail = c.samples.len() / 3;
                let excerpt = &c.samples[c.samples.len() - tail..];
                let copy_start = c.start.unwrap_or(f64::NAN) + (c.samples.len() - tail) as f64 / format.rate as f64;
                match (m.start, delay_and_gain(&m.samples, m.start.unwrap_or(f64::NAN), excerpt, copy_start, format.rate, 1.0)) {
                    (Some(_), Some(r)) => println!(
                        "MISURA: ritardo della copia {:.1} ms, livello {:+.2} dB rispetto al principale, correlazione {:.4}",
                        r.delay * 1e3,
                        r.gain_db,
                        r.correlation
                    ),
                    _ => println!("MISURA non riuscita: serve musica che suona sul principale durante la registrazione"),
                }
            }
            if args.seconds.is_some_and(|s| elapsed >= s) {
                stop.store(true, Ordering::Relaxed);
            }
            // Come in W2: un thread che si ferma (dispositivo sparito) ferma lo strumento.
            if session.capture_error().is_some() || session.copies().iter().any(|c| !c.running()) || copy_capture.as_ref().is_some_and(|t| t.is_finished()) {
                stop.store(true, Ordering::Relaxed);
            }
        }
        let copy_result = copy_capture.map(|t| t.join().unwrap_or_else(|_| Err(anyhow!("cattura dalla copia: panic"))));
        let result = session.stop();
        if let Err(e) = &result {
            eprintln!("{e:#}");
        }
        result.and(copy_result.unwrap_or(Ok(())))
    }
}
