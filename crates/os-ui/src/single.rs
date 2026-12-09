//! Un solo `os-ui` per sessione.
//!
//! La finestra non è un servizio: aprirla due volte dallo stesso menu non deve dare due finestre
//! sugli stessi controlli, dove una modifica fatta in una non si vede nell'altra e le due copie
//! si sovrascrivono il file delle impostazioni. Il secondo avvio non apre niente: chiede alla
//! finestra già aperta di mostrarsi e esce.
//!
//! Il "lucchetto" è un socket Unix in `$XDG_RUNTIME_DIR`: chi riesce a mettersi in ascolto è la
//! prima istanza; gli altri si collegano e mandano `show`. Un socket rimasto da un processo morto
//! (crash, kill -9) non blocca: se la connessione fallisce si toglie e si riprova.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::mpsc::{channel, Receiver};

use anyhow::{Context as _, Result};
use slint::ComponentHandle as _;

/// Cosa chiede un secondo avvio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Mostra la finestra già aperta.
    Show,
}

/// Il primo `os-ui` della sessione: tiene il socket in ascolto.
pub struct Instance {
    path: PathBuf,
    listener: UnixListener,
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
                Ok(Some(Instance { path: path.to_path_buf(), listener }))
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
                Ok(Some(Instance { path: path.to_path_buf(), listener }))
            }
            Err(e) => Err(e).with_context(|| format!("socket {}", path.display())),
        }
    }

    /// Porta davanti la finestra a ogni richiesta di un secondo avvio.
    ///
    /// L'ascolto sta in un thread suo; il lavoro sulla finestra arriva sul thread
    /// dell'interfaccia, che è l'unico che può toccarla.
    pub fn show_on_request(&self, ui: &crate::AppWindow) {
        // Il `try_clone` serve perché il thread deve poter accettare mentre `self` resta in vita.
        let Ok(listener) = self.listener.try_clone() else { return };
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            while next_request(&listener).is_some() {
                let weak = weak.clone();
                // `show()` da sola non porta davanti una finestra già visibile: la si nasconde e
                // rimostra, che il window manager tratta come una mappa nuova, e toglie la
                // riduzione a icona.
                let shown = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        let _ = ui.hide();
                        let _ = ui.show();
                        ui.window().set_minimized(false);
                        ui.window().request_redraw();
                    }
                });
                if shown.is_err() {
                    return;
                }
            }
        });
    }
}

/// La prossima richiesta sul socket; `None` se il socket non è più utilizzabile.
///
/// Il listener è non bloccante: si guarda a intervalli invece di bloccare il thread su `accept`.
fn next_request(listener: &UnixListener) -> Option<Request> {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let mut line = String::new();
                let _ = BufReader::new(&stream).read_line(&mut line);
                if line.trim() == "show" {
                    return Some(Request::Show);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(_) => return None,
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Il percorso del socket dell'istanza: `$XDG_RUNTIME_DIR/open-surround/ui.sock`.
pub fn default_path() -> Result<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()).context("XDG_RUNTIME_DIR non impostata")?;
    Ok(PathBuf::from(dir).join("open-surround").join("ui.sock"))
}

/// Le richieste arrivate, su un canale: lo usa il test.
#[cfg(test)]
fn requests(listener: &UnixListener) -> Receiver<Request> {
    let (tx, rx) = channel();
    let Ok(listener) = listener.try_clone() else { return rx };
    std::thread::spawn(move || {
        while let Some(r) = next_request(&listener) {
            if tx.send(r).is_err() {
                return;
            }
        }
    });
    rx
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
        let rx = requests(&first.as_ref().unwrap().listener);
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
