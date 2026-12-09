//! Un solo `os-ui` per sessione.
//!
//! La finestra non è un servizio: aprirla due volte dallo stesso menu non deve dare due finestre
//! (e due icone nella barra di stato: l'oggetto D-Bus dell'icona ha il pid nel nome, quindi ogni
//! processo ne registra uno suo). Il secondo avvio non apre niente: chiede alla finestra già
//! aperta di mostrarsi e esce.
//!
//! Il "lucchetto" è un socket Unix in `$XDG_RUNTIME_DIR`: chi riesce a mettersi in ascolto è la
//! prima istanza; gli altri si collegano e mandano `show`. Un socket rimasto da un processo morto
//! (crash, kill -9) non blocca: se la connessione fallisce si toglie e si riprova.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};

use anyhow::{Context as _, Result};

/// Cosa chiede un secondo avvio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Mostra la finestra già aperta.
    Show,
}

/// Il primo `os-ui` della sessione: tiene il socket in ascolto.
pub struct Instance {
    _path: PathBuf,
    listener: UnixListener,
    /// Il file del socket si toglie all'uscita; `Drop` non basta se il processo viene ucciso, e
    /// in quel caso il prossimo avvio lo riconosce come morto e lo toglie.
    _guard: (),
}

impl Instance {
    /// Prova a diventare la prima istanza. `Ok(None)` se ce n'è già una (le si è chiesto di
    /// mostrarsi).
    pub fn acquire(path: &Path) -> Result<Option<Instance>> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).with_context(|| format!("creazione di {}", dir.display()))?;
        }
        match UnixListener::bind(path) {
            Ok(listener) => {
                listener.set_nonblocking(true)?;
                Ok(Some(Instance { _path: path.to_path_buf(), listener, _guard: () }))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                // Un'altra istanza risponde: le si chiede di mostrarsi.
                if let Ok(mut s) = UnixStream::connect(path) {
                    let _ = s.write_all(b"show\n");
                    return Ok(None);
                }
                // Nessuno risponde: il socket è rimasto da un processo morto.
                std::fs::remove_file(path).with_context(|| format!("rimozione di {}", path.display()))?;
                let listener = UnixListener::bind(path).with_context(|| format!("socket {}", path.display()))?;
                listener.set_nonblocking(true)?;
                Ok(Some(Instance { _path: path.to_path_buf(), listener, _guard: () }))
            }
            Err(e) => Err(e).with_context(|| format!("socket {}", path.display())),
        }
    }

    /// Le richieste arrivate, su un canale: la finestra le legge con un timer.
    pub fn requests(&self) -> Receiver<Request> {
        let (tx, rx) = channel();
        // Il listener è non bloccante: si guarda a intervalli invece di bloccare un thread.
        // Il `try_clone` serve perché il thread deve poter accettare mentre `self` resta in vita.
        if let Ok(listener) = self.listener.try_clone() {
            std::thread::spawn(move || loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let mut line = String::new();
                        let _ = BufReader::new(&stream).read_line(&mut line);
                        if line.trim() == "show" && tx.send(Request::Show).is_err() {
                            return;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(200));
                    }
                    Err(_) => return,
                }
            });
        }
        rx
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self._path);
    }
}

/// Il percorso del socket dell'istanza: `$XDG_RUNTIME_DIR/open-surround/ui.sock`.
pub fn default_path() -> Result<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()).context("XDG_RUNTIME_DIR non impostata")?;
    Ok(PathBuf::from(dir).join("open-surround").join("ui.sock"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_socket(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("os-ui-{name}-{}.sock", std::process::id()))
    }

    #[test]
    fn una_sola_istanza() {
        let path = temp_socket("single");
        let _ = std::fs::remove_file(&path);
        let first = Instance::acquire(&path).unwrap();
        assert!(first.is_some(), "la prima istanza prende il socket");
        // La seconda non apre niente e chiede di mostrarsi.
        assert!(Instance::acquire(&path).unwrap().is_none());
        let rx = first.unwrap().requests();
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap(), Request::Show);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn socket_rimasto_da_un_processo_morto() {
        let path = temp_socket("stale");
        let _ = std::fs::remove_file(&path);
        // Un socket senza nessuno in ascolto: come dopo un kill -9.
        {
            let _l = UnixListener::bind(&path).unwrap();
        }
        assert!(path.exists(), "il file del socket resta");
        // Nessuno risponde: si toglie e si prende il posto.
        assert!(Instance::acquire(&path).unwrap().is_some());
        let _ = std::fs::remove_file(&path);
    }
}
