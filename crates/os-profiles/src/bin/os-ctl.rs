//! os-ctl: manda un comando al nodo `os-pipewire` sul socket di controllo (doc 12.15, L2) e ne
//! stampa la risposta; esce con errore se il nodo rifiuta o non risponde.
//!
//! Uso:
//!   os-ctl [--socket <path>] <comando…>
//!     stato                                profilo attivo, stato del modulo, versione del nodo
//!     profilo <cartella|stato> [frame <n>]  cambio di profilo a caldo
//!     dolby <on|off>                       interruttore generale (off: downmix stereo, doc 12.16)
//!     uscite                               dispositivi di uscita presenti e scelti, JSON su una riga
//!                                          (doc 12.18)
//!     uscita auto | uscita <node.name>…    dove suona l'uscita del nodo: auto = decide il sistema,
//!                                          un dispositivo = fisso, due o più = sink combinato
//!     sincronia <on|off>                   in combinata ritarda i dispositivi più veloci fino al
//!                                          più lento
//!     eq                                   ricarica la calibrazione e ne stampa lo stato
//!     eq <node.name> <file>                curva Equalizer APO per quel dispositivo, e ricarica
//!     eq <node.name> off                   toglie la curva di quel dispositivo
//!     versione                             versione e commit di os-ctl e, se risponde, del nodo
//!   --socket   default $XDG_RUNTIME_DIR/open-surround/control.sock
//!   --settings default $XDG_CONFIG_HOME/open-surround/settings.json (per `eq`)

use anyhow::{bail, Context as _, Result};
use os_profiles::control::{default_socket_path, field, send, Reply};
use os_profiles::settings::Settings;
use os_profiles::version;

const USAGE: &str = "uso: os-ctl [--socket <path>] [--settings <file>] stato | profilo <cartella|stato> [frame <n>] | dolby <on|off> | uscite | uscita auto | uscita <node.name>… | sincronia <on|off> | eq [<node.name> <file>|off] | versione";

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut socket = None;
    let mut settings = None;
    loop {
        match args.first().map(String::as_str) {
            Some("--socket") if args.len() >= 2 => {
                socket = Some(args.remove(1).into());
                args.remove(0);
            }
            Some("--settings") if args.len() >= 2 => {
                settings = Some(std::path::PathBuf::from(args.remove(1)));
                args.remove(0);
            }
            Some("-h" | "--help") => {
                eprintln!("{USAGE}");
                std::process::exit(0);
            }
            Some(_) => break,
            None => {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
        }
    }
    if args == ["versione"] {
        // Non serve il nodo: la versione di os-ctl c'è sempre, quella del nodo se risponde.
        println!("os-ctl {}", version::describe());
        let node = socket.map(Ok).unwrap_or_else(default_socket_path).and_then(|s| send(&s, "stato"));
        match node {
            Ok(Reply::Ok(s)) => println!("nodo {} (commit {})", field(&s, "versione").unwrap_or("senza versione (build precedente)"), field(&s, "commit").unwrap_or("?")),
            Ok(Reply::Error(e)) => println!("nodo: errore {e}"),
            Err(_) => println!("nodo: non in esecuzione"),
        }
        return Ok(());
    }
    let socket = match socket {
        Some(s) => s,
        None => default_socket_path()?,
    };
    // `eq` tocca prima il file delle impostazioni (la scelta della curva), poi chiede al nodo di
    // ricaricarla. Il resto è un comando solo, inoltrato così com'è.
    if args.first().map(String::as_str) == Some("eq") {
        return eq(&args[1..], &socket, settings);
    }
    match send(&socket, &args.join(" "))? {
        Reply::Ok(s) => {
            println!("ok {s}");
            Ok(())
        }
        Reply::Error(e) => bail!("{e}"),
    }
}

/// `eq`: senza argomenti chiede al nodo di ricaricare e ne stampa lo stato; con
/// `<node.name> <file>` sceglie la curva di quel dispositivo; con `<node.name> off` la toglie.
/// Il file si controlla prima di salvarlo: una curva sbagliata non deve arrivare al nodo.
fn eq(args: &[String], socket: &std::path::Path, settings: Option<std::path::PathBuf>) -> Result<()> {
    match args {
        [] => {}
        [device, file] => {
            let path = settings.map(Ok).unwrap_or_else(os_profiles::settings::default_path)?;
            let mut s = Settings::load(&path).with_context(|| format!("lettura di {}", path.display()))?;
            if file == "off" {
                s.set_eq(device, false, "");
            } else {
                let curve = os_profiles::OutputEqCurve::load(std::path::Path::new(file)).with_context(|| format!("curva {file}"))?;
                s.set_eq(device, true, file);
                println!("curva {file}: {} filtri, guadagno {:+.2} dB", curve.filters.len(), curve.gain_db);
            }
            s.save(&path).with_context(|| format!("scrittura di {}", path.display()))?;
        }
        _ => bail!("eq [<node.name> <file>|off]"),
    }
    match send(socket, os_profiles::control::EQ_COMMAND)? {
        Reply::Ok(s) => {
            println!("ok {s}");
            Ok(())
        }
        Reply::Error(e) => bail!("{e}"),
    }
}
