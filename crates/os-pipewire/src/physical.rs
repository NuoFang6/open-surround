//! Il dispositivo fisico su cui suona l'uscita, e il suo stato di mute.
//!
//! Serve a due cose:
//! - **calibrazione per dispositivo**: l'EQ da applicare è quello del dispositivo vero, non
//!   della scelta salvata (in automatica la scelta non c'è; con la combinata l'uscita va a un
//!   sink creato dal nodo);
//! - **mute a seguire**: quando il dispositivo fisico viene messo in muto (tasto delle cuffie,
//!   cursore del mixer), i sink del nodo mostrano lo stesso stato, così l'interfaccia non
//!   racconta una cosa diversa da quella che si sente. Un mute messo dall'utente sui nostri
//!   sink non viene toccato: il nodo ricorda quali mute ha messo lui.
//!
//! Tutto sul thread principale, dal registro di PipeWire.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use pipewire as pw;
use pw::registry::{GlobalObject, RegistryRc};
use pw::spa;
use pw::spa::param::ParamType;
use pw::spa::sys as spa_sys;
use pw::types::ObjectType;

/// Un sink del grafo: nome e stato di mute (None finché non si conosce).
struct Sink {
    name: String,
    muted: Option<bool>,
    /// Il nodo è legato per leggere `SPA_PARAM_Props`: tiene vivo il proxy e il listener.
    _node: pw::node::Node,
    _listener: pw::node::NodeListener,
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
    /// Stato di mute del sink raggiunto.
    current_muted: Option<bool>,
    /// Cambi di mute da consegnare al thread principale: (muted).
    pub mute_changed: Option<bool>,
}

impl Physical {
    /// Si registra sul registro: segue nodi e collegamenti.
    pub fn start(registry: &RegistryRc, output_name: String, verbose: bool) -> (Rc<RefCell<Physical>>, pw::registry::Listener) {
        let physical = Rc::new(RefCell::new(Physical {
            output_name,
            output: None,
            sinks: HashMap::new(),
            links: HashMap::new(),
            current: None,
            current_muted: None,
            mute_changed: None,
        }));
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

    /// Prende il cambio di mute del dispositivo raggiunto, se c'è stato.
    pub fn take_mute_change(&mut self) -> Option<bool> {
        self.mute_changed.take()
    }

    fn global(this: &Weak<RefCell<Physical>>, registry: &RegistryRc, g: &GlobalObject<&spa::utils::dict::DictRef>, verbose: bool) {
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
                let Ok(node) = registry.bind::<pw::node::Node, _>(g) else { return };
                let weak = this.clone();
                let id = g.id;
                let listener = node
                    .add_listener_local()
                    .param(move |_seq, kind, _index, _next, pod| {
                        if kind != ParamType::Props {
                            return;
                        }
                        let Some(pod) = pod else { return };
                        let Some(muted) = parse_mute(pod) else { return };
                        if let Some(p) = weak.upgrade() {
                            p.borrow_mut().set_muted(id, muted, verbose);
                        }
                    })
                    .register();
                node.subscribe_params(&[ParamType::Props]);
                rc.borrow_mut().sinks.insert(g.id, Sink { name: name.to_string(), muted: None, _node: node, _listener: listener });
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

    fn set_muted(&mut self, id: u32, muted: bool, verbose: bool) {
        let Some(sink) = self.sinks.get_mut(&id) else { return };
        if sink.muted == Some(muted) {
            return;
        }
        sink.muted = Some(muted);
        if verbose {
            eprintln!("[dispositivo] {}: mute {}", sink.name, muted);
        }
        self.update(verbose);
    }

    fn remove(&mut self, id: u32, verbose: bool) {
        let had_sink = self.sinks.remove(&id).is_some();
        let had_link = self.links.remove(&id).is_some();
        if had_sink || had_link {
            self.update(verbose);
        }
    }

    /// Ricalcola il sink raggiunto e il suo mute; segnala il cambiamento di mute.
    fn update(&mut self, verbose: bool) {
        // Il collegamento dell'uscita è uno solo: se ce ne fossero due (cambio in corso) vale
        // quello con il nome più piccolo, che è il più vecchio.
        let mut sinks: Vec<u32> = self.links.values().copied().collect();
        sinks.sort_unstable();
        let hit = sinks.iter().find_map(|s| self.sinks.get(s).map(|sink| (*s, sink.name.clone(), sink.muted)));
        let (name, muted) = match hit {
            Some((_, name, muted)) => (Some(name), muted),
            None => (None, None),
        };
        if name != self.current {
            if verbose {
                eprintln!("[dispositivo] l'uscita suona su {}", name.as_deref().unwrap_or("-"));
            }
            self.current = name;
        }
        if muted != self.current_muted {
            if self.current_muted.is_some() || muted.is_some() {
                self.mute_changed = Some(muted.unwrap_or(false));
            }
            self.current_muted = muted;
        }
    }
}

/// Il `mute` da un oggetto `SPA_TYPE_OBJECT_Props`, se c'è.
fn parse_mute(pod: &spa::pod::Pod) -> Option<bool> {
    let Ok((_, spa::pod::Value::Object(obj))) = spa::pod::deserialize::PodDeserializer::deserialize_any_from(pod.as_bytes()) else {
        return None;
    };
    obj.properties.into_iter().find_map(|p| match (p.key, p.value) {
        (spa_sys::SPA_PROP_mute, spa::pod::Value::Bool(b)) => Some(b),
        _ => None,
    })
}
