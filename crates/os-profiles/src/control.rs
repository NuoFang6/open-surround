//! Canale di controllo del nodo `os-pipewire` (fase 6, doc 12.15, passo L2), lato client.
//!
//! Un socket Unix a righe, una connessione per comando: il client scrive una riga, il nodo
//! risponde con una riga e chiude. La risposta comincia con `ok` o con `errore`:
//!
//! ```text
//! profilo <cartella|stato> [frame <n>]   →  ok profilo <stato>
//! dolby <on|off>                         →  ok dolby <on|off>   (interruttore generale, doc 12.16)
//! uscite                                 →  ok <JSON su una riga>   (dispositivi di uscita, doc 12.18)
//! uscita auto                            →  ok uscita auto
//! uscita <node.name> [<node.name> …]     →  ok uscita <node.name> …
//! sincronia <on|off>                     →  ok sincronia <on|off>
//! stato                                  →  ok profilo=<stato> dolby=<on|off> modulo=<fermo|in-moto> …
//!                                           … cambi=<n> uscita=<auto|n> versione=<x.y.z> commit=<12 caratteri>
//! ```
//!
//! Le uscite (dalla 0.4.0, [`crate::outputs`]): `uscita` sceglie dove suona l'uscita del nodo,
//! `auto` nessun dispositivo (decide il sistema), un nome un dispositivo fisso, due o più nomi un
//! sink combinato; `sincronia` ritarda i dispositivi più veloci fino al più lento, solo in
//! combinata. `uscite` risponde con una [`crate::outputs::Listing`]; `uscita=` di `stato` è `auto`
//! oppure il numero dei dispositivi scelti.
//!
//! Gli stessi comandi del FIFO (`--control`), che resta per gli script di verifica.

use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(unix)]
use anyhow::Context as _;
use anyhow::{bail, Result};

/// Socket di default: `$XDG_RUNTIME_DIR/open-surround/control.sock`.
#[cfg(unix)]
pub fn default_socket_path() -> Result<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()).context("XDG_RUNTIME_DIR non impostata")?;
    Ok(PathBuf::from(dir).join("open-surround").join("control.sock"))
}

/// Fuori da Unix il nodo non c'è (`send` fallisce sempre): un percorso qualsiasi, solo da
/// mostrare, così la finestra parte senza `XDG_RUNTIME_DIR` (fase 6, W1 su Windows).
#[cfg(not(unix))]
pub fn default_socket_path() -> Result<PathBuf> {
    Ok(std::env::temp_dir().join("open-surround").join("control.sock"))
}

/// Tempo massimo per la risposta del nodo.
pub const TIMEOUT: Duration = Duration::from_secs(2);

/// Risposta del nodo a un comando.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// Comando accettato, con il testo che segue `ok`.
    Ok(String),
    /// Comando rifiutato, con il motivo.
    Error(String),
}

impl Reply {
    pub fn parse(line: &str) -> Result<Reply> {
        let line = line.trim_end_matches(['\r', '\n']);
        let (head, rest) = line.split_once(' ').unwrap_or((line, ""));
        match head {
            "ok" => Ok(Reply::Ok(rest.to_string())),
            "errore" => Ok(Reply::Error(rest.to_string())),
            _ => bail!("risposta del nodo non riconosciuta: {line:?}"),
        }
    }

    /// `Ok` con il testo, oppure l'errore del nodo come errore.
    pub fn into_result(self) -> Result<String> {
        match self {
            Reply::Ok(s) => Ok(s),
            Reply::Error(e) => bail!("il nodo ha rifiutato il comando: {e}"),
        }
    }
}

/// Manda una riga al nodo e ne legge la risposta. Un errore di connessione vuol dire, di
/// solito, che il nodo non è in esecuzione.
#[cfg(unix)]
pub fn send(socket: &Path, command: &str) -> Result<Reply> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    if command.contains('\n') {
        bail!("comando su più righe");
    }
    let mut stream = UnixStream::connect(socket).with_context(|| format!("nodo non raggiungibile su {}", socket.display()))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.write_all(format!("{command}\n").as_bytes())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).context("risposta del nodo")?;
    if line.is_empty() {
        bail!("il nodo ha chiuso senza rispondere");
    }
    Reply::parse(&line)
}

#[cfg(not(unix))]
pub fn send(_socket: &Path, _command: &str) -> Result<Reply> {
    bail!("il nodo esiste solo su Linux")
}

/// Il valore di un campo `chiave=valore` della risposta a `stato`.
pub fn field<'a>(reply: &'a str, key: &str) -> Option<&'a str> {
    reply.split(' ').find_map(|w| w.strip_prefix(key)?.strip_prefix('='))
}

/// Il comando dell'interruttore generale.
pub fn dolby_command(on: bool) -> String {
    format!("dolby {}", on_off(on))
}

/// `on`/`off`, come nel comando `dolby` e nel campo `dolby=` di `stato`.
pub fn on_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

/// Legge `on`/`off`.
pub fn parse_on_off(s: &str) -> Result<bool> {
    match s {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => bail!("atteso on oppure off, non {s:?}"),
    }
}

/// Il comando che rende attivo uno stato del modello.
pub fn profile_command(profile: &crate::Profile) -> String {
    format!("profilo {profile}")
}

/// Il comando che chiede i dispositivi di uscita; la risposta si legge con
/// [`crate::outputs::Listing::parse`].
pub const OUTPUTS_QUERY: &str = "uscite";

/// Il comando che manda al nodo i dispositivi scelti: `uscita auto` oppure `uscita <nome> …`. La
/// risposta del nodo ripete il comando.
pub fn outputs_command(choice: &crate::Choice) -> String {
    format!("uscita {}", choice.command_args())
}

/// Il comando della sincronia.
pub fn sync_command(on: bool) -> String {
    format!("sincronia {}", on_off(on))
}

/// Il comando che fa rileggere al nodo la calibrazione del dispositivo su cui suona l'uscita.
pub const EQ_COMMAND: &str = "eq";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risposte() {
        assert_eq!(Reply::parse("ok profilo film:warm\n").unwrap(), Reply::Ok("profilo film:warm".into()));
        assert_eq!(Reply::parse("ok").unwrap(), Reply::Ok(String::new()));
        assert_eq!(Reply::parse("errore profilo x: sconosciuto").unwrap(), Reply::Error("profilo x: sconosciuto".into()));
        assert!(Reply::parse("boh").is_err());
        assert!(Reply::Error("x".into()).into_result().is_err());
    }

    #[test]
    fn interruttore() {
        assert_eq!(dolby_command(false), "dolby off");
        assert_eq!(dolby_command(true), "dolby on");
        assert!(parse_on_off("on").unwrap());
        assert!(!parse_on_off("off").unwrap());
        assert!(parse_on_off("spento").is_err());
    }

    #[test]
    fn campi_di_stato() {
        let r = "profilo=film:warm modulo=fermo cambi=0 versione=0.2.0 commit=0123456789ab";
        assert_eq!(field(r, "versione"), Some("0.2.0"));
        assert_eq!(field(r, "profilo"), Some("film:warm"));
        assert_eq!(field(r, "prof"), None);
        assert_eq!(field("profilo=x", "versione"), None);
    }

    #[cfg(unix)]
    #[test]
    fn andata_e_ritorno_su_socket() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        let path = std::env::temp_dir().join(format!("os-ctl-test-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&s).read_line(&mut line).unwrap();
            (&s).write_all(format!("ok eco {}", line.trim()).as_bytes()).unwrap();
        });
        assert_eq!(send(&path, "stato").unwrap(), Reply::Ok("eco stato".into()));
        server.join().unwrap();
        assert!(send(&path, "a\nb").is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(send(&path, "stato").is_err(), "nodo assente");
    }
}
