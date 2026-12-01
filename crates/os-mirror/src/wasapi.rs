//! Lo strato WASAPI della copia (doc 12.18, passi W2 e W3): elenco dei dispositivi di uscita,
//! cattura in loopback del principale e riproduzione della copia sugli altri, in modalità
//! condivisa. Lo usano lo strumento `os-mirror`, il processo di fondo `os-mirror-serve` e la
//! finestra (`os-ui`, per l'elenco dei dispositivi).
//!
//! Gli oggetti COM nascono nel thread che li usa: fra i thread passano solo gli identificativi
//! dei dispositivi.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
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

use crate::{Receiver, Stats};

/// Prepara COM nel thread che chiama (multithread). Da chiamare una volta per thread prima di
/// ogni altra funzione di questo modulo. Un thread dove COM è già pronto in un altro modo (il
/// thread della finestra, che winit prepara a thread singolo) va bene lo stesso: l'elenco dei
/// dispositivi funziona in tutti e due.
pub fn com_init() -> Result<()> {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_err() && hr != windows::Win32::Foundation::RPC_E_CHANGED_MODE {
        hr.ok()?;
    }
    Ok(())
}

/// Prepara COM a thread singolo: per il thread della finestra, dove winit chiama poi
/// `OleInitialize` (a thread singolo) e fallirebbe se COM fosse già multithread. Va chiamata
/// prima di creare la finestra; l'elenco dei dispositivi funziona anche così.
pub fn com_init_ui() -> Result<()> {
    let hr = unsafe { CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
    if hr.is_err() && hr != windows::Win32::Foundation::RPC_E_CHANGED_MODE {
        hr.ok()?;
    }
    Ok(())
}

/// L'istante attuale sull'orologio QPC, in secondi (lo stesso degli istanti di WASAPI).
pub fn qpc_now() -> f64 {
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    c as f64 / f as f64
}

/// Un file di traccia (`os-mirror --trace`): righe CSV, scritte con un buffer.
pub type Trace = Option<std::io::BufWriter<std::fs::File>>;

/// Un dispositivo di uscita attivo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// L'identificativo dell'endpoint (`{0.0.0.00000000}.{guid}`): stabile, è quello che si
    /// salva nelle impostazioni.
    pub id: String,
    /// Il nome che mostra Windows.
    pub name: String,
}

impl Endpoint {
    /// Le prime 8 cifre del GUID nell'identificativo.
    pub fn short(&self) -> String {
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

/// I dispositivi di uscita attivi.
pub fn endpoints() -> Result<Vec<Endpoint>> {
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

/// L'uscita predefinita di Windows (ruolo console): il principale.
pub fn default_endpoint_id() -> Result<String> {
    unsafe { Ok(pwstr(enumerator()?.GetDefaultAudioEndpoint(eRender, eConsole)?.GetId()?)) }
}

fn device(id: &str) -> Result<IMMDevice> {
    Ok(unsafe { enumerator()?.GetDevice(&HSTRING::from(id))? })
}

/// Il formato di mix di un dispositivo: i byte del WAVEFORMATEX(TENSIBLE), canali, frequenza.
pub struct Format {
    bytes: Vec<u8>,
    pub channels: usize,
    pub rate: u32,
}

impl Format {
    fn ptr(&self) -> *const WAVEFORMATEX {
        self.bytes.as_ptr() as *const WAVEFORMATEX
    }
}

fn client(id: &str) -> Result<IAudioClient> {
    Ok(unsafe { device(id)?.Activate(CLSCTX_ALL, None)? })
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
        bail!("il formato di mix non è float a 32 bit");
    }
    Ok(Format { bytes, channels, rate })
}

unsafe fn period_frames(client: &IAudioClient, rate: u32) -> Result<usize> {
    let mut period = 0i64;
    client.GetDevicePeriod(Some(&raw mut period), None)?;
    Ok((period as f64 * 1e-7 * rate as f64).round().max(1.0) as usize)
}

/// Il formato di mix di un dispositivo.
pub fn format_of(id: &str) -> Result<Format> {
    unsafe { mix_format(&client(id)?) }
}

/// Il periodo predefinito di un dispositivo, in frame a `rate`.
pub fn period_of(id: &str, rate: u32) -> Result<usize> {
    unsafe { period_frames(&client(id)?, rate) }
}

/// Il volume (scalare, 0-1) e il muto di un dispositivo.
pub struct Volume(IAudioEndpointVolume);

impl Volume {
    pub fn of(id: &str) -> Result<Volume> {
        Ok(Volume(unsafe { device(id)?.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)? }))
    }

    pub fn read(&self) -> (f32, bool) {
        unsafe { (self.0.GetMasterVolumeLevelScalar().unwrap_or(1.0), self.0.GetMute().map(|m| m.as_bool()).unwrap_or(false)) }
    }
}

fn realtime_thread() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    }
}

/// Un pacchetto della loopback.
pub struct Packet<'a> {
    /// I frame, interleaved (zeri per un pacchetto silenzioso).
    pub data: &'a [f32],
    /// L'istante del primo frame secondo il dispositivo (QPC, secondi; NAN se non c'è).
    pub start: f64,
    /// L'istante dopo l'ultimo frame secondo il dispositivo.
    pub end: f64,
    /// L'istante in cui il pacchetto è arrivato qui (QPC, secondi).
    pub arrived: f64,
}

/// Cattura in loopback di `id` finché `stop`, chiamando `on_packet` per ogni pacchetto.
/// Fa da sé `com_init` e alza la priorità del thread.
pub fn loopback(id: &str, format: &Format, stop: &AtomicBool, mut trace: Trace, mut on_packet: impl FnMut(Packet)) -> Result<()> {
    use std::io::Write;
    com_init()?;
    realtime_thread();
    unsafe {
        let client = client(id)?;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, format.ptr(), None).context("loopback: Initialize")?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        let ch = format.channels;
        let mut silence = Vec::new();
        let result = (|| -> Result<()> {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(2));
                while capture.GetNextPacketSize()? > 0 {
                    let (mut data, mut frames, mut flags, mut devpos, mut qpc) = (std::ptr::null_mut(), 0u32, 0u32, 0u64, 0u64);
                    capture.GetBuffer(&mut data, &mut frames, &mut flags, Some(&raw mut devpos), Some(&raw mut qpc))?;
                    let arrived = qpc_now();
                    let n = frames as usize * ch;
                    let slice: &[f32] = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                        silence.resize(n, 0.0);
                        &silence[..n]
                    } else {
                        std::slice::from_raw_parts(data as *const f32, n)
                    };
                    let start = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 { f64::NAN } else { qpc as f64 * 1e-7 };
                    let end = start + frames as f64 / format.rate as f64;
                    if let Some(w) = &mut trace {
                        let _ = writeln!(w, "{arrived:.7},{:.7},{frames},{devpos},{flags}", qpc as f64 * 1e-7);
                    }
                    on_packet(Packet { data: slice, start, end, arrived });
                    capture.ReleaseBuffer(frames)?;
                }
            }
            Ok(())
        })();
        let _ = client.Stop();
        result
    }
}

/// Riproduce la copia su `id` finché `stop`, nel formato del principale (Windows converte
/// formato e frequenza). Copia le statistiche in `stats` dopo ogni periodo. Fa da sé
/// `com_init` e alza la priorità del thread.
pub fn render(id: &str, format: &Format, mut rx: Receiver, stop: &AtomicBool, stats: &Mutex<Stats>, mut trace: Trace) -> Result<()> {
    use std::io::Write;
    com_init()?;
    realtime_thread();
    unsafe {
        let client = client(id)?;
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
                    let _ = writeln!(w, "{:.7},{now:.7},{pos},{padding},{frames},{:.2},{:.2},{:.2},{:.8},{}", qpc_now(), d.queued, d.estimate, d.fill, s.ratio, s.underruns);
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

/// Un messaggio d'errore leggibile per gli HRESULT che contano qui.
pub fn describe(e: &anyhow::Error) -> String {
    let text = format!("{e:#}");
    if let Some(w) = e.chain().find_map(|c| c.downcast_ref::<windows::core::Error>()) {
        if w.code() == AUDCLNT_E_DEVICE_INVALIDATED {
            return "il dispositivo non è più disponibile (scollegato, spento o disattivato)".into();
        }
    }
    text
}
