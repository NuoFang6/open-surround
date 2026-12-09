//! Nodo PipeWire di open-surround (fase 4, doc sez. 12.13): due sink virtuali davanti al modulo
//! Dolby originale e un'uscita stereo binaurale, con la stessa catena di Windows.
//!
//! Uso:
//!   os-pipewire [opzioni] (--capture <dir> | --profile <stato>) --dll <DolbyAudioProcessing.dll>
//!   Sink creati (il prefisso cambia con --name):
//!     open-surround-7.1      giochi: bed 7.1 (7.1.4 con --channels 12), −3 dB prima del modulo
//!     open-surround-stereo   applicazioni normali: oggetti bypass 17-18, 0 dB
//!     open-surround-output   uscita binaurale verso il dispositivo (o --target)
//!   Il volume dei due sink (uno solo: cambiarne uno cambia l'altro) è applicato dopo il
//!   modulo, come il volume dell'endpoint di Windows; prima del modulo il segnale non cambia.
//!
//!   Opzioni del modulo, come os-dap-linux:
//!     --capture <dir>    cartella di cattura con i blob Dolby; ripetibile
//!     --profile <stato>  blob generati dal modello dei profili al posto delle catture
//!                        (film:warm, custom1:virt=off, …: vedi os-dap-linux --help)
//!     --endpoint <hex8>  endpoint da usare nelle catture (default: il primo con ,5)
//!     --mode <m>         cuffie (default) oppure speaker
//!     --init <file>      sostituisce il blob init-time della modalità scelta
//!     --runtime <file>   sostituisce il blob runtime della modalità scelta
//!     --dll <file>       DolbyAudioProcessing.dll
//!     --blob-skip <n>    byte di header del valore di registro da scartare (default 8)
//!     --hp-render <n>    modalità di rendering cuffie OAMD dei bed, 0-3 (default 1)
//!     --block <n>        frame per chiamata al modulo, multiplo di 256 (default 256)
//!     -v                 log del modulo e statistiche del nodo ogni secondo
//!   Opzioni del nodo:
//!     --channels <n>     canali del sink dei giochi: 8 (7.1, default) o 12 (7.1.4)
//!     --gain-db <x>      guadagno dei giochi prima del modulo (default −3, come Windows)
//!     --volume-db <x>    guadagno fisso dopo il modulo, oltre al volume dei sink (default 0)
//!     --name <prefisso>  prefisso dei nomi dei nodi (default open-surround)
//!     --target <nodo>    nodo su cui suonare l'uscita in automatica, cioè senza dispositivi
//!                        scelti (default: scelta del session manager)
//!     --latency <n>      quantum richiesto al grafo, in frame a 48 kHz (node.latency)
//!     --control <fifo>   legge comandi dal FIFO (creato se manca), una riga ciascuno:
//!                        profilo <cartella|stato> [frame <n>]  cambio di profilo a caldo con i
//!                        blob della cartella o dello stato del modello, sulla stessa istanza
//!                        del modulo, come Dolby Access
//!                        dolby <on|off>                interruttore generale: con off il modulo
//!                                                      è fermo e l'uscita è il downmix stereo
//!                        uscita auto | uscita <node.name> [<node.name> …]  dispositivi su cui
//!                                                      suona l'uscita (doc 12.18): nessuno =
//!                                                      automatica, uno = quel dispositivo, due o
//!                                                      più = sink combinato <prefisso>-combinata
//!                        sincronia <on|off>            in combinata, ritarda i dispositivi più
//!                                                      veloci fino al più lento (default on)
//!                        uscite                        dispositivi presenti e scelti (sul socket,
//!                                                      una riga JSON)
//!                        stato                         profilo attivo e stato del modulo
//!     --socket <path>    gli stessi comandi su un socket Unix, con una riga di risposta
//!                        (`ok …` o `errore …`) per ogni connessione: è il canale
//!                        dell'interfaccia (os-ctl, doc 12.15). Di solito
//!                        $XDG_RUNTIME_DIR/open-surround/control.sock
//!     --settings <file>  parte dal profilo attivo del file delle impostazioni
//!                        dell'interfaccia (al posto di --profile/--capture; se il file manca,
//!                        i default: film:off), con l'interruttore generale e i dispositivi di
//!                        uscita salvati. Di solito ~/.config/open-surround/settings.json
//!     --bypass           parte con l'elaborazione Dolby spenta: downmix stereo dei sink, senza
//!                        modulo (L = FL + 0,707·(FC + SL + BL + alti sinistri), R simmetrico,
//!                        LFE escluso); si riaccende con `dolby on`
//!     --idle-ms <n>      riconfigura il modulo anche dopo n ms senza audio con i flussi ancora
//!                        collegati (default 0 = mai). La fine della sessione, come su Windows,
//!                        è la chiusura dell'ultimo flusso collegato ai sink: lì il modulo viene
//!                        sempre riconfigurato e il flusso successivo riparte da uno stato pulito
//!     --always-on        uscita non passiva: il dispositivo resta attivo anche senza flussi
//!     --no-fallback      uscita con node.dont-fallback: se la sua destinazione manca, il session
//!                        manager non la manda su un altro dispositivo (la toglie). Per le
//!                        verifiche: l'uscita non finisce mai su un dispositivo vero
//!     --no-route         niente instradamento automatico. Di default, quando il sink di default
//!                        è uno dei due del nodo, un flusso che non ha scelto il sink va in quello
//!                        dei giochi se ha più di 2 canali, in quello delle applicazioni se no

#[cfg_attr(not(all(target_os = "linux", target_arch = "x86_64")), allow(dead_code))]
mod combine;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod destination;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod eq;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod node;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod physical;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod route;

use anyhow::{bail, Context, Result};
use os_dap_core::options::ModuleOptions;

pub struct Args {
    pub module: ModuleOptions,
    pub channels: usize,
    pub gain_db: Option<f32>,
    pub volume_db: f32,
    pub name: String,
    pub target: Option<String>,
    pub latency: Option<u32>,
    pub idle_ms: u32,
    pub always_on: bool,
    pub control: Option<std::path::PathBuf>,
    pub socket: Option<std::path::PathBuf>,
    pub route: bool,
    pub bypass: bool,
    /// Dispositivi di uscita di partenza (dal file delle impostazioni) e il file.
    pub outputs: os_profiles::Choice,
    pub settings: Option<std::path::PathBuf>,
    pub no_fallback: bool,
}

fn usage() -> String {
    include_str!("main.rs")
        .lines()
        .take_while(|l| l.starts_with("//!"))
        .map(|l| l.trim_start_matches("//!"))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Args {
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Self> {
        let mut module = ModuleOptions::default();
        module.blobs.resolver = Some(os_profiles::resolve);
        let mut a = Args {
            module,
            channels: 8,
            gain_db: None,
            volume_db: 0.0,
            name: "open-surround".into(),
            target: None,
            latency: None,
            idle_ms: 0,
            always_on: false,
            control: None,
            socket: None,
            route: true,
            bypass: false,
            outputs: os_profiles::Choice::default(),
            settings: None,
            no_fallback: false,
        };
        let mut settings: Option<std::path::PathBuf> = None;
        let mut it = args.into_iter();
        while let Some(flag) = it.next() {
            let mut val = || it.next().with_context(|| format!("manca il valore di {flag}"));
            if a.module.parse_flag(&flag, &mut val)? {
                continue;
            }
            match flag.as_str() {
                "--channels" => {
                    a.channels = val()?.parse()?;
                    if a.channels != 8 && a.channels != 12 {
                        bail!("--channels: 8 (7.1) o 12 (7.1.4)");
                    }
                }
                "--gain-db" => a.gain_db = Some(val()?.parse()?),
                "--volume-db" => a.volume_db = val()?.parse()?,
                "--name" => a.name = val()?,
                "--target" => a.target = Some(val()?),
                "--latency" => a.latency = Some(val()?.parse()?),
                "--idle-ms" => a.idle_ms = val()?.parse()?,
                "--always-on" => a.always_on = true,
                "--control" => a.control = Some(val()?.into()),
                "--socket" => a.socket = Some(val()?.into()),
                "--settings" => settings = Some(val()?.into()),
                "--no-route" => a.route = false,
                "--no-fallback" => a.no_fallback = true,
                "--bypass" => a.bypass = true,
                "-h" | "--help" => {
                    eprintln!("{}", usage());
                    std::process::exit(0);
                }
                _ => bail!("opzione sconosciuta: {flag} (vedi --help)"),
            }
        }
        if let Some(path) = settings {
            let b = &a.module.blobs;
            if !b.captures.is_empty() || b.profile.is_some() {
                bail!("--settings è alternativo a --profile e --capture");
            }
            let settings = os_profiles::Settings::load(&path)?;
            let active = settings.active();
            eprintln!("impostazioni {}: profilo attivo {active}{}", path.display(), if settings.dolby() { "" } else { ", elaborazione Dolby spenta" });
            a.module.blobs.profile = Some(active.to_string());
            a.bypass |= !settings.dolby();
            a.outputs = settings.outputs().clone();
            a.settings = Some(path);
        }
        let b = &a.module.blobs;
        if b.captures.is_empty() && b.profile.is_none() && (b.init.is_none() || b.runtime.is_none()) {
            bail!("servono i blob Dolby: --capture <dir>, --profile <stato> o --settings <file> (vedi --help)");
        }
        Ok(a)
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn main() -> Result<()> {
    node::run(Args::parse(std::env::args().skip(1))?)
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn main() {
    let _ = Args::parse(std::env::args().skip(1));
    eprintln!("os-pipewire è il nodo PipeWire per Linux x86-64");
    std::process::exit(1);
}
