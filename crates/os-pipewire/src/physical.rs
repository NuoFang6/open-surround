//! Il dispositivo fisico su cui suona l'uscita.
//!
//! Serve alla calibrazione per dispositivo: l'EQ da applicare è quello del dispositivo vero, non
//! della scelta salvata (in automatica la scelta non c'è; con la combinata l'uscita va a un sink
//! creato dal nodo). Tutto sul thread principale, dal registro di PipeWire.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use pipewire as pw;
use pw::registry::{GlobalObject, RegistryRc};
use pw::spa;
use pw::types::ObjectType;

/// Un sink del grafo: il nome.
struct Sink {
    name: String,
}

pub struct Physical {
    /// `node.name` del flusso d'uscita del nodo. Il suo id non si conosce all'avvio (lo assegna
    /// il server dopo `connect`), quindi si risolve dal registro quando compare.
    output_name: String,
    /// Id del nodo d'uscita, una volta visto nel registro.
    output: Option<u32>,
    sinks: HashMap<u32, Sink>,
    /// Collegamenti dall'uscita, per id: nodo d'ingresso.
    links: HashMap<u32, u32>,
    /// Nome del sink raggiunto dall'uscita.
    current: Option<String>,
}

impl Physical {
    /// Si registra sul registro: segue nodi e collegamenti.
    pub fn start(registry: &RegistryRc, output_name: String, verbose: bool) -> (Rc<RefCell<Physical>>, pw::registry::Listener) {
        let physical = Rc::new(RefCell::new(Physical { output_name, output: None, sinks: HashMap::new(), links: HashMap::new(), current: None }));
        let (p_add, p_rm, reg) = (Rc::downgrade(&physical), Rc::downgrade(&physical), registry.clone());
        let listener = registry
            .add_listener_local()
            .global(move |g| Physical::global(&p_add, &reg, g, verbose))
            .global_remove(move |id| {
                if let Some(p) = p_rm.upgrade() {
                    p.borrow_mut().remove(id, verbose);
                }
            })
            .register();
        (physical, listener)
    }

    /// Il `node.name` del sink su cui suona l'uscita, se c'è.
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    fn global(this: &Weak<RefCell<Physical>>, _registry: &RegistryRc, g: &GlobalObject<&spa::utils::dict::DictRef>, verbose: bool) {
        let Some(rc) = this.upgrade() else { return };
        let get = |k: &str| g.props.and_then(|p| p.get(k));
        match g.type_ {
            ObjectType::Node => {
                let Some(name) = get("node.name") else { return };
                // Il nostro flusso d'uscita: se ne ricorda l'id, che all'avvio non si conosceva.
                if name == rc.borrow().output_name {
                    rc.borrow_mut().output = Some(g.id);
                    rc.borrow_mut().update(verbose);
                    return;
                }
                if get("media.class") != Some("Audio/Sink") {
                    return;
                }
                rc.borrow_mut().sinks.insert(g.id, Sink { name: name.to_string() });
                rc.borrow_mut().update(verbose);
            }
            ObjectType::Link => {
                let node = |k: &str| get(k).and_then(|v| v.parse::<u32>().ok());
                let (Some(from), Some(to)) = (node("link.output.node"), node("link.input.node")) else { return };
                let output = rc.borrow().output;
                if Some(from) != output {
                    return;
                }
                rc.borrow_mut().links.insert(g.id, to);
                rc.borrow_mut().update(verbose);
            }
            _ => {}
        }
    }

    fn remove(&mut self, id: u32, verbose: bool) {
        let had_sink = self.sinks.remove(&id).is_some();
        let had_link = self.links.remove(&id).is_some();
        if had_sink || had_link {
            self.update(verbose);
        }
    }

    /// Ricalcola il sink raggiunto.
    fn update(&mut self, verbose: bool) {
        // Il collegamento dell'uscita è uno solo: se ce ne fossero due (cambio in corso) vale
        // quello con il nome più piccolo, che è il più vecchio.
        let mut sinks: Vec<u32> = self.links.values().copied().collect();
        sinks.sort_unstable();
        let name = sinks.iter().find_map(|s| self.sinks.get(s).map(|sink| sink.name.clone()));
        if name != self.current {
            if verbose {
                eprintln!("[dispositivo] l'uscita suona su {}", name.as_deref().unwrap_or("-"));
            }
            self.current = name;
        }
    }
}
