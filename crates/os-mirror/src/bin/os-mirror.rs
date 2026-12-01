//! os-mirror: copia l'uscita del dispositivo principale su altri dispositivi, su Windows (doc
//! 12.18, passo W2).
//!
//! Cattura in loopback l'uscita del principale (con Dolby Atmos for Headphones è già elaborata da
//! Dolby Access) e la riproduce sugli altri dispositivi in modalità condivisa; Windows converte
//! formato e frequenza se servono (AUTOCONVERTPCM), il nucleo `os_mirror` corregge la deriva fra
//! gli orologi e compensa il volume del principale.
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
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use anyhow::{anyhow, bail, Context, Result};
    use os_mirror::gain::VolumeHandle;
    use os_mirror::measure::delay_and_gain;
    use os_mirror::{link, Config, Receiver, Sender, Stats};
    use windows::core::{HSTRING, PWSTR};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::*;
    use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
    use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ};
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::System::Threading::{CreateEventW, GetCurrentThread, SetThreadPriority, WaitForSingleObject, THREAD_PRIORITY_TIME_CRITICAL};

    /// L'istante attuale sull'orologio QPC, in secondi (lo stesso degli istanti di WASAPI).
    fn qpc_now() -> f64 {
        let (mut c, mut f) = (0i64, 0i64);
        unsafe {
            let _ = QueryPerformanceCounter(&mut c);
            let _ = QueryPerformanceFrequency(&mut f);
        }
        c as f64 / f as f64
    }

    /// Un file di traccia (`--trace`): righe CSV, scritte con un buffer.
    type Trace = Option<std::io::BufWriter<std::fs::File>>;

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

    /// Inizio e durata della registrazione di `measure`, in secondi dall'avvio.
    const MEASURE_FROM: f64 = 10.0;
    const MEASURE_SECONDS: f64 = 10.0;

    struct Endpoint {
        id: String,
        name: String,
    }

    impl Endpoint {
        /// Le prime 8 cifre del GUID nell'identificativo (`{0.0.0.00000000}.{guid}`).
        fn short(&self) -> String {
            let guid = self.id.rsplit('.').next().unwrap_or(&self.id);
            guid.trim_start_matches('{').chars().take(8).collect::<String>().to_lowercase()
        }
    }

    unsafe fn pwstr(p: PWSTR) -> String {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }

    fn enumerator() -> Result<IMMDeviceEnumerator> {
        Ok(unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? })
    }

    fn endpoints() -> Result<Vec<Endpoint>> {
        unsafe {
            let coll = enumerator()?.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            let mut out = Vec::new();
            for i in 0..coll.GetCount()? {
                let device = coll.Item(i)?;
                let id = pwstr(device.GetId()?);
                let store = device.OpenPropertyStore(STGM_READ)?;
                let pv = store.GetValue(&PKEY_Device_FriendlyName)?;
                let name = PropVariantToStringAlloc(&pv).map(|p| pwstr(p)).unwrap_or_default();
                out.push(Endpoint { id, name });
            }
            Ok(out)
        }
    }

    fn default_endpoint_id() -> Result<String> {
        unsafe { Ok(pwstr(enumerator()?.GetDefaultAudioEndpoint(eRender, eConsole)?.GetId()?)) }
    }

    fn device(id: &str) -> Result<IMMDevice> {
        Ok(unsafe { enumerator()?.GetDevice(&HSTRING::from(id))? })
    }

    fn find<'a>(all: &'a [Endpoint], what: &str) -> Result<&'a Endpoint> {
        let w = what.to_lowercase();
        let hits: Vec<&Endpoint> = all.iter().filter(|e| e.short().starts_with(&w) || e.name.to_lowercase().contains(&w)).collect();
        match hits.as_slice() {
            [one] => Ok(one),
            [] => bail!("nessun dispositivo di uscita corrisponde a {what:?} (vedi os-mirror list)"),
            _ => bail!("{what:?} corrisponde a più dispositivi: {}", hits.iter().map(|e| e.name.as_str()).collect::<Vec<_>>().join(", ")),
        }
    }

    /// Il formato di mix di un dispositivo: i byte del WAVEFORMATEX(TENSIBLE), canali, frequenza.
    struct Format {
        bytes: Vec<u8>,
        channels: usize,
        rate: u32,
    }

    impl Format {
        fn ptr(&self) -> *const WAVEFORMATEX {
            self.bytes.as_ptr() as *const WAVEFORMATEX
        }
    }

    unsafe fn mix_format(client: &IAudioClient) -> Result<Format> {
        let mix = client.GetMixFormat()?;
        let m = &*mix;
        let is_float = match m.wFormatTag as u32 {
            WAVE_FORMAT_IEEE_FLOAT => true,
            WAVE_FORMAT_EXTENSIBLE => {
                // Struttura packed: il campo si copia prima di confrontarlo.
                let sub = (*(mix as *const WAVEFORMATEXTENSIBLE)).SubFormat;
                sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
            }
            _ => false,
        } && m.wBitsPerSample == 32;
        let size = std::mem::size_of::<WAVEFORMATEX>() + m.cbSize as usize;
        let bytes = std::slice::from_raw_parts(mix as *const u8, size).to_vec();
        let (channels, rate) = (m.nChannels as usize, m.nSamplesPerSec);
        CoTaskMemFree(Some(mix as *const _));
        if !is_float {
            bail!("il formato di mix del principale non è float a 32 bit");
        }
        Ok(Format { bytes, channels, rate })
    }

    /// Periodo predefinito del dispositivo, in frame a `rate`.
    unsafe fn period_frames(client: &IAudioClient, rate: u32) -> Result<usize> {
        let mut period = 0i64;
        client.GetDevicePeriod(Some(&raw mut period), None)?;
        Ok((period as f64 * 1e-7 * rate as f64).round().max(1.0) as usize)
    }

    unsafe fn main_volume(device: &IMMDevice) -> Option<IAudioEndpointVolume> {
        device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok()
    }

    fn realtime_thread() {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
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
            if since_start < MEASURE_FROM || since_start > MEASURE_FROM + MEASURE_SECONDS || !t0.is_finite() {
                return;
            }
            if self.start.is_none() {
                self.start = Some(t0);
            }
            self.samples.extend(data.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32));
        }
    }

    /// Cattura in loopback di `id` finché `stop`: ogni pacchetto va a `on_packet` con l'istante
    /// del suo primo frame (QPC, secondi) e quello in cui è stato catturato l'ultimo.
    fn loopback(id: &str, format: &Format, stop: &AtomicBool, mut trace: Trace, mut on_packet: impl FnMut(&[f32], f64, f64, &IMMDevice)) -> Result<()> {
        use std::io::Write;
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            realtime_thread();
            let dev = device(id)?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, format.ptr(), None).context("loopback: Initialize")?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            let ch = format.channels;
            let mut silence = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(2));
                while capture.GetNextPacketSize()? > 0 {
                    let (mut data, mut frames, mut flags, mut devpos, mut qpc) = (std::ptr::null_mut(), 0u32, 0u32, 0u64, 0u64);
                    capture.GetBuffer(&mut data, &mut frames, &mut flags, Some(&raw mut devpos), Some(&raw mut qpc))?;
                    let n = frames as usize * ch;
                    let slice: &[f32] = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                        silence.resize(n, 0.0);
                        &silence[..n]
                    } else {
                        std::slice::from_raw_parts(data as *const f32, n)
                    };
                    let t0 = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 { f64::NAN } else { qpc as f64 * 1e-7 };
                    let end = t0 + frames as f64 / format.rate as f64;
                    if let Some(w) = &mut trace {
                        let _ = writeln!(w, "{:.7},{:.7},{frames},{devpos},{flags}", qpc_now(), qpc as f64 * 1e-7);
                    }
                    on_packet(slice, t0, end, &dev);
                    capture.ReleaseBuffer(frames)?;
                }
            }
            client.Stop()?;
            Ok(())
        }
    }

    /// Riproduce la copia su `id` finché `stop`, nel formato del principale (Windows converte).
    fn render(id: &str, format: &Format, mut rx: Receiver, stop: &AtomicBool, stats: &Mutex<Stats>, mut trace: Trace) -> Result<()> {
        use std::io::Write;
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            realtime_thread();
            let dev = device(id)?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, format.ptr(), None).context("riproduzione: Initialize")?;
            let event = CreateEventW(None, false, false, None)?;
            client.SetEventHandle(event)?;
            let out: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            let size = client.GetBufferSize()?;
            let ch = format.channels;
            client.Start()?;
            let result = (|| -> Result<()> {
                while !stop.load(Ordering::Relaxed) {
                    if WaitForSingleObject(event, 200) != WAIT_OBJECT_0 {
                        continue;
                    }
                    let padding = client.GetCurrentPadding()?;
                    let frames = size - padding;
                    if frames == 0 {
                        continue;
                    }
                    let (mut pos, mut qpc) = (0u64, 0u64);
                    let now = if clock.GetPosition(&mut pos, Some(&raw mut qpc)).is_ok() { qpc as f64 * 1e-7 } else { f64::NAN };
                    let buf = out.GetBuffer(frames)?;
                    let slice = std::slice::from_raw_parts_mut(buf as *mut f32, frames as usize * ch);
                    rx.pull(slice, now);
                    if let Some(w) = &mut trace {
                        let (d, s) = (rx.fill_detail(), rx.stats());
                        let _ = writeln!(
                            w,
                            "{:.7},{now:.7},{pos},{padding},{frames},{:.2},{:.2},{:.2},{:.8},{}",
                            qpc_now(),
                            d.queued,
                            d.estimate,
                            d.fill,
                            s.ratio,
                            s.underruns
                        );
                    }
                    out.ReleaseBuffer(frames, 0)?;
                    if let Ok(mut s) = stats.try_lock() {
                        *s = rx.stats().clone();
                    }
                }
                Ok(())
            })();
            let _ = client.Stop();
            let _ = CloseHandle(event);
            result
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
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        let all = endpoints()?;
        let default = default_endpoint_id().unwrap_or_default();
        match args.command.as_str() {
            "list" => {
                for e in &all {
                    let mark = if e.id == default { " (predefinito)" } else { "" };
                    let detail = unsafe {
                        device(&e.id)
                            .and_then(|d| Ok(d.Activate::<IAudioClient>(CLSCTX_ALL, None)?))
                            .and_then(|c| {
                                let f = mix_format(&c);
                                let p = period_frames(&c, 48_000).unwrap_or(0);
                                Ok(match f {
                                    Ok(f) => format!("{} canali, {} Hz, periodo {:.1} ms", f.channels, f.rate, p as f64 / 48.0),
                                    Err(e) => format!("{e:#}"),
                                })
                            })
                            .unwrap_or_else(|e| format!("{e:#}"))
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
        let (format, capture_period) = unsafe {
            let c: IAudioClient = device(&main_ep.id)?.Activate(CLSCTX_ALL, None)?;
            let f = mix_format(&c)?;
            let p = period_frames(&c, f.rate)?;
            (f, p)
        };
        println!("principale: {} ({} canali, {} Hz, periodo {capture_period} frame)", main_ep.name, format.channels, format.rate);
        let format = Arc::new(format);
        let stop = Arc::new(AtomicBool::new(false));
        let mut senders: Vec<Sender> = Vec::new();
        let mut volumes: Vec<VolumeHandle> = Vec::new();
        let mut threads = Vec::new();
        let mut shown = Vec::new();
        for t in &targets {
            let render_period = unsafe { period_frames(&device(&t.id)?.Activate::<IAudioClient>(CLSCTX_ALL, None)?, format.rate)? };
            let mut cfg = Config::new(format.channels, format.rate, capture_period, render_period);
            let margin = (args.margin_ms * 1e-3 * format.rate as f64) as usize;
            cfg.target_frames = capture_period + render_period + margin;
            cfg.skip_above_frames = 2 * cfg.target_frames + capture_period;
            cfg.max_render_frames = 4 * render_period.max(capture_period);
            cfg.compensate_volume = args.compensate;
            println!("copia su: {} (periodo {render_period} frame, riempimento voluto {:.1} ms)", t.name, cfg.target_frames as f64 * 1e3 / format.rate as f64);
            let (tx, rx, vol) = link(cfg);
            senders.push(tx);
            volumes.push(vol.clone());
            let stats = Arc::new(Mutex::new(Stats::default()));
            shown.push((t.name.clone(), stats.clone(), vol));
            let trace = trace_file(&args.trace, &format!("copia{}", shown.len()), "qpc_ora,qpc_posizione,posizione,padding,frame,in_coda,stima,riempimento,rapporto,buchi")?;
            let (id, format, stop) = (t.id.clone(), format.clone(), stop.clone());
            threads.push(std::thread::spawn(move || render(&id, &format, rx, &stop, &stats, trace).map_err(|e| anyhow!("riproduzione su {id}: {e:#}"))));
        }
        let dropped: Arc<Vec<AtomicU64>> = Arc::new(senders.iter().map(|_| AtomicU64::new(0)).collect());
        let started = Instant::now();
        let main_rec = Arc::new(Mutex::new(Recording::default()));
        {
            let trace = trace_file(&args.trace, "cattura", "qpc_poll,qpc_pacchetto,frame,posizione,flag")?;
            let (id, format, stop, dropped, rec) = (main_ep.id.clone(), format.clone(), stop.clone(), dropped.clone(), main_rec.clone());
            threads.push(std::thread::spawn(move || {
                let mut volume_at = Instant::now() - Duration::from_secs(1);
                let mut volume: Option<IAudioEndpointVolume> = None;
                loopback(&id, &format, &stop, trace, |data, t0, end, dev| {
                    let arrived = qpc_now();
                    for (i, tx) in senders.iter_mut().enumerate() {
                        tx.push(data, end, arrived);
                        dropped[i].store(tx.dropped(), Ordering::Relaxed);
                    }
                    if volume_at.elapsed() >= Duration::from_millis(100) {
                        volume_at = Instant::now();
                        if volume.is_none() {
                            volume = unsafe { main_volume(dev) };
                        }
                        if let Some(v) = &volume {
                            let (level, muted) = unsafe { (v.GetMasterVolumeLevelScalar().unwrap_or(1.0), v.GetMute().map(|m| m.as_bool()).unwrap_or(false)) };
                            for h in &volumes {
                                h.set_main_volume(level, muted);
                            }
                        }
                    }
                    if measure {
                        if let Ok(mut r) = rec.try_lock() {
                            r.add(data, format.channels, t0, started.elapsed().as_secs_f64());
                        }
                    }
                })
                .map_err(|e| anyhow!("cattura dal principale: {e:#}"))
            }));
        }
        let copy_rec = Arc::new(Mutex::new(Recording::default()));
        if measure {
            let (id, format, stop, rec) = (targets[0].id.clone(), format.clone(), stop.clone(), copy_rec.clone());
            threads.push(std::thread::spawn(move || {
                loopback(&id, &format, &stop, None, |data, t0, _end, _dev| {
                    if let Ok(mut r) = rec.try_lock() {
                        r.add(data, format.channels, t0, started.elapsed().as_secs_f64());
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
            let elapsed = started.elapsed().as_secs_f64();
            for (i, (name, stats, vol)) in shown.iter().enumerate() {
                let s = stats.lock().map(|s| s.clone()).unwrap_or_default();
                println!(
                    "{elapsed:6.0} s  {name}: riempimento {:.1} ms{}, deriva {:+.1} ppm, rapporto {:.6}, buchi {}, scarti {}, persi {}, guadagno {:.2}",
                    s.fill * 1e3 / format.rate as f64,
                    if s.waiting { " (in attesa)" } else { "" },
                    s.drift_ppm,
                    s.ratio,
                    s.underruns,
                    s.skips,
                    dropped[i].load(Ordering::Relaxed),
                    vol.target(),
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
            if threads.iter().any(|t| t.is_finished()) {
                stop.store(true, Ordering::Relaxed);
            }
        }
        let mut first_error = None;
        for t in threads {
            match t.join() {
                Ok(Err(e)) => {
                    eprintln!("{e:#}");
                    first_error.get_or_insert(e);
                }
                Err(_) => {
                    first_error.get_or_insert(anyhow!("un thread è terminato con un panic"));
                }
                Ok(Ok(())) => {}
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}
