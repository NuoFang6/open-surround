//! Dove suona l'uscita del nodo (doc 12.18, passo L2): la scelta dei dispositivi di
//! `os_profiles::outputs` applicata al grafo. Tutto sul thread principale.
//!
//! - **Elenco dei dispositivi**: i nodi `Audio/Sink` del registro, tolti i sink del nodo e il suo
//!   sink combinato, e i nomi che i comandi non possono portare (con spazi).
//! - **Destinazione**: `target.object` del flusso d'uscita, come per i flussi spostati a mano.
//!   All'avvio nelle proprietà del flusso (il dispositivo fisso salvato, oppure `--target`); dopo,
//!   nei metadati `default` sul nodo dell'uscita, che WirePlumber legge prima delle proprietà
//!   (`linking/find-defined-target`). Il valore `-1` vuol dire "nessuna destinazione": torna a
//!   decidere WirePlumber anche se le proprietà ne hanno una. In automatica, se le proprietà hanno
//!   già la destinazione di partenza, il nodo non scrive niente: è il caso di chi non usa la
//!   sezione, e resta tutto com'era fino alla 0.3.0 (anche il ricordo della destinazione che
//!   WirePlumber tiene per l'uscita, `node/restore-stream`).
//! - **Sink combinato**, solo con due o più dispositivi: `libpipewire-module-combine-stream`
//!   caricato nel contesto del nodo (gli argomenti in `combine.rs`). Con nessuno o un dispositivo
//!   il modulo non c'è. Il modulo nuovo si carica prima di togliere il vecchio e l'uscita ci va
//!   solo quando è pronto: se la destinazione sparisse anche per poco, WirePlumber manderebbe
//!   l'uscita su un altro dispositivo. Il vecchio e il nuovo hanno lo stesso nome, quindi la
//!   destinazione dell'uscita non cambia; tolto il vecchio, WirePlumber la collega al nuovo.
//! - **Pronto** vuol dire: il nodo del sink combinato e le sue porte d'ingresso sono nel registro
//!   da almeno [`SETTLE`], il tempo che WirePlumber lo renda collegabile. Il nodo di ogni modulo
//!   si riconosce dal suo `object.path` (`<nome>:<n>`, n crescente), perché il vecchio e il nuovo
//!   hanno lo stesso nome e i cambi possono arrivare più veloci del registro.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_void, CString};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use os_profiles::outputs::{check_name, device_key, Choice, Listing, Output, Routing};
use pipewire as pw;
use pw::registry::{GlobalObject, RegistryRc};
use pw::spa;
use pw::spa::sys as spa_sys;
use pw::sys as pw_sys;
use pw::types::ObjectType;

use crate::combine::{self, Members, Want};

/// Tempo fra la comparsa delle porte del sink combinato e il primo collegamento dell'uscita.
pub const SETTLE: Duration = Duration::from_millis(250);
/// Oltre questo tempo un sink combinato che non è pronto si segnala nel log.
const LATE: Duration = Duration::from_secs(5);
const MODULE: &std::ffi::CStr = c"libpipewire-module-combine-stream";

/// La parte di [`Module`] che il callback di PipeWire tocca: indirizzo fisso (Box).
struct Hooked {
    hook: spa_sys::spa_hook,
    alive: Cell<bool>,
}

unsafe extern "C" fn module_destroyed(data: *mut c_void) {
    // SAFETY: `data` è il Box di `Hooked` del modulo, vivo finché il modulo ha il listener.
    let h = data as *mut Hooked;
    unsafe {
        (*h).alive.set(false);
        spa_sys::spa_hook_remove(&mut (*h).hook);
    }
}

static MODULE_EVENTS: pw_sys::pw_impl_module_events = pw_sys::pw_impl_module_events {
    version: pw_sys::PW_VERSION_IMPL_MODULE_EVENTS,
    destroy: Some(module_destroyed),
    free: None,
    initialized: None,
    registered: None,
};

/// Un sink combinato caricato. Il modulo si distrugge con il valore, a meno che non si sia già
/// distrutto da solo (per esempio se qualcuno ne ha tolto il nodo).
struct Module {
    ptr: *mut pw_sys::pw_impl_module,
    hooked: Box<Hooked>,
    members: Members,
    /// `object.path` del suo sink.
    path: String,
    loaded: Instant,
    /// Il suo nodo nel registro, e da quando ha le porte d'ingresso.
    node: Option<u32>,
    ports_since: Option<Instant>,
    late_reported: bool,
}

impl Module {
    fn load(context: *mut pw_sys::pw_context, members: &Members, path: String, args: &str) -> Result<Module> {
        let c_args = CString::new(args)?;
        // SAFETY: contesto valido per tutta la vita del nodo; il modulo è distrutto prima di esso.
        let ptr = unsafe { pw_sys::pw_context_load_module(context, MODULE.as_ptr(), c_args.as_ptr(), std::ptr::null_mut()) };
        if ptr.is_null() {
            bail!("caricamento di {} fallito: {}", MODULE.to_string_lossy(), std::io::Error::last_os_error());
        }
        let mut hooked = Box::new(Hooked { hook: unsafe { std::mem::zeroed() }, alive: Cell::new(true) });
        let data = &mut *hooked as *mut Hooked as *mut c_void;
        unsafe { pw_sys::pw_impl_module_add_listener(ptr, &mut hooked.hook, &MODULE_EVENTS, data) };
        Ok(Module { ptr, hooked, members: members.clone(), path, loaded: Instant::now(), node: None, ports_since: None, late_reported: false })
    }

    fn alive(&self) -> bool {
        self.hooked.alive.get()
    }

    fn ready(&self) -> bool {
        self.alive() && self.ports_since.is_some_and(|t| t.elapsed() >= SETTLE)
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        if self.alive() {
            // Il callback di distruzione toglie il listener.
            unsafe { pw_sys::pw_impl_module_destroy(self.ptr) };
        }
    }
}

/// I nomi dei nodi di questo nodo.
pub struct Names {
    /// I due sink (giochi, applicazioni).
    pub sinks: [String; 2],
    pub output: String,
    pub combined: String,
    pub combined_description: String,
}

pub struct Destination {
    context: *mut pw_sys::pw_context,
    output: *mut pw_sys::pw_stream,
    names: Names,
    /// `--target`: la destinazione dell'automatica.
    args_target: Option<String>,
    /// `target.object` nelle proprietà del flusso d'uscita, messo all'avvio.
    props_target: Option<String>,
    /// File delle impostazioni, per le descrizioni dei dispositivi assenti.
    settings: Option<PathBuf>,
    choice: Choice,
    present: HashMap<u32, Output>,
    /// Moduli caricati finora, per `object.path`.
    loads: u32,
    metadata: Option<pw::metadata::Metadata>,
    /// Valore di `target.object` nei metadati per l'uscita: voluto e scritto (None: nessuna chiave).
    wanted: Option<String>,
    written: Option<String>,
    /// Il sink combinato su cui va l'uscita, e quello nuovo che aspetta di essere pronto.
    active: Option<Module>,
    pending: Option<Module>,
    /// Membri con cui il caricamento è fallito, e l'errore: non si riprova finché la scelta non
    /// cambia.
    failed: Option<(Members, String)>,
    verbose: bool,
}

impl Destination {
    /// Segue il registro e applica la scelta di partenza (con la combinata carica subito il modulo).
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        registry: &RegistryRc,
        context: *mut pw_sys::pw_context,
        output: *mut pw_sys::pw_stream,
        names: Names,
        choice: Choice,
        args_target: Option<String>,
        settings: Option<PathBuf>,
        verbose: bool,
    ) -> (Rc<RefCell<Destination>>, pw::registry::Listener) {
        let props_target = combine::start_target(&choice, args_target.as_deref());
        let dest = Destination {
            context,
            output,
            names,
            args_target,
            props_target,
            settings,
            choice,
            present: HashMap::new(),
            loads: 0,
            metadata: None,
            wanted: None,
            written: None,
            active: None,
            pending: None,
            failed: None,
            verbose,
        };
        let rc = Rc::new(RefCell::new(dest));
        let (d_add, d_rm, reg) = (Rc::downgrade(&rc), Rc::downgrade(&rc), registry.clone());
        let listener = registry
            .add_listener_local()
            .global(move |g| Destination::global(&d_add, &reg, g))
            .global_remove(move |id| {
                if let Some(d) = d_rm.upgrade() {
                    d.borrow_mut().remove(id);
                }
            })
            .register();
        {
            let mut d = rc.borrow_mut();
            d.describe_choice("uscita di partenza");
            d.reconcile();
            if let Some((_, e)) = &d.failed {
                eprintln!("[uscita] {e}");
            }
        }
        (rc, listener)
    }

    pub fn choice(&self) -> &Choice {
        &self.choice
    }

    /// La risposta al comando `uscite`.
    pub fn listing(&self) -> Listing {
        Listing::new(&self.choice, &self.present_sorted())
    }

    /// Il comando `uscita`: i nomi già letti da `os_profiles::outputs::parse_command`, nessuno per
    /// l'automatica. Con un errore la scelta non cambia.
    pub fn set_devices(&mut self, names: &[String]) -> Result<()> {
        for n in names {
            if self.is_own(n) {
                bail!("{n}: è un sink di open-surround");
            }
        }
        let devices = names.iter().map(|n| Output::new(n.as_str(), self.description_of(n))).collect();
        let mut choice = self.choice.clone();
        choice.set_devices(devices)?;
        self.apply(choice)
    }

    /// Il comando `sincronia`. Cambia qualcosa solo in combinata (ricarica il modulo).
    pub fn set_sync(&mut self, on: bool) -> Result<()> {
        let mut choice = self.choice.clone();
        choice.set_sync(on);
        self.apply(choice)
    }

    /// Chiamata ogni tanto dal timer del nodo: un sink combinato nuovo diventa pronto con il tempo,
    /// e uno che si è distrutto da solo va ricaricato.
    pub fn tick(&mut self) {
        if self.active.as_ref().is_some_and(|m| !m.alive()) {
            eprintln!("[uscita] il sink combinato {} non c'è più: lo ricarico", self.names.combined);
        }
        if self.pending.is_some() || self.active.as_ref().is_some_and(|m| !m.alive()) {
            self.reconcile();
        }
        if let Some(m) = self.pending.as_mut() {
            if !m.late_reported && m.loaded.elapsed() > LATE {
                m.late_reported = true;
                eprintln!("[uscita] il sink combinato non è pronto dopo {} s: l'uscita resta dov'è", LATE.as_secs());
            }
        }
    }

    /// Alla fine: via il sink combinato. Da chiamare dopo aver scollegato l'uscita, così
    /// WirePlumber non ha niente da spostare. La chiave nei metadati sparisce da sola con il nodo
    /// dell'uscita (provato il 29/11/2026).
    pub fn shutdown(&mut self) {
        self.pending = None;
        self.active = None;
        self.metadata = None;
    }

    fn apply(&mut self, choice: Choice) -> Result<()> {
        let old = std::mem::replace(&mut self.choice, choice);
        self.failed = None;
        self.reconcile();
        if let Some((_, e)) = self.failed.take() {
            self.choice = old;
            self.reconcile();
            bail!(e);
        }
        self.describe_choice("uscita");
        Ok(())
    }

    fn describe_choice(&self, what: &str) {
        let how = match self.choice.routing() {
            Routing::Auto => match &self.args_target {
                Some(t) => format!("automatica (--target {t})"),
                None => "automatica (decide il sistema)".to_string(),
            },
            Routing::Single(d) => format!("{} ({})", d.name, d.description),
            Routing::Combined { devices, sync } => format!(
                "combinata {} su {}, sincronia {}",
                self.names.combined,
                devices.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(" "),
                os_profiles::control::on_off(sync)
            ),
        };
        eprintln!("[uscita] {what}: {how}");
    }

    fn is_own(&self, name: &str) -> bool {
        self.names.sinks.iter().any(|s| s == name) || name == self.names.output || name == self.names.combined
    }

    fn present_sorted(&self) -> Vec<Output> {
        let mut v: Vec<Output> = self.present.values().cloned().collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    /// La descrizione di un dispositivo dato per nome: quella del sink presente, poi quella della
    /// scelta, poi quella del file delle impostazioni (la finestra lo salva prima di mandare il
    /// comando), altrimenti il nome.
    fn description_of(&self, name: &str) -> String {
        let key = device_key(name);
        let present = self.present_sorted();
        let found = present
            .iter()
            .find(|s| s.name == name)
            .or_else(|| present.iter().find(|s| device_key(&s.name) == key))
            .or_else(|| self.choice.devices().iter().find(|d| device_key(&d.name) == key))
            .map(|o| o.description.clone());
        found
            .or_else(|| {
                let s = os_profiles::Settings::load(self.settings.as_ref()?).ok()?;
                s.outputs().devices().iter().find(|d| device_key(&d.name) == key).map(|d| d.description.clone())
            })
            .unwrap_or_else(|| name.to_string())
    }

    fn key_for(&self, dest: Option<&str>) -> Option<String> {
        combine::metadata_key(dest, self.args_target.as_deref(), self.props_target.as_deref())
    }

    /// Porta il grafo alla scelta: modulo e destinazione.
    fn reconcile(&mut self) {
        match combine::want(&self.choice, &self.present_sorted()) {
            Want::Auto => {
                self.wanted = self.key_for(None);
                self.flush();
                self.drop_modules();
            }
            Want::Device(name) => {
                self.wanted = self.key_for(Some(&name));
                self.flush();
                self.drop_modules();
            }
            Want::Combined(members) => self.reconcile_combined(members),
        }
    }

    fn reconcile_combined(&mut self, members: Members) {
        if self.active.as_ref().is_some_and(|m| m.alive() && m.members == members) {
            self.pending = None;
            self.wanted = Some(self.names.combined.clone());
            self.flush();
            return;
        }
        if !self.pending.as_ref().is_some_and(|m| m.alive() && m.members == members) {
            self.pending = None;
            if self.failed.as_ref().is_some_and(|(m, _)| *m == members) {
                return;
            }
            self.loads += 1;
            let path = format!("{}:{}", self.names.combined, self.loads);
            let args = combine::module_args(&members, &self.names.combined, &self.names.combined_description, &path);
            match Module::load(self.context, &members, path, &args) {
                Ok(m) => {
                    if self.verbose {
                        eprintln!("[uscita] modulo combinato caricato: {args}");
                    }
                    self.pending = Some(m);
                }
                Err(e) => {
                    self.failed = Some((members, format!("{e:#}")));
                    return;
                }
            }
        }
        if self.pending.as_ref().is_some_and(Module::ready) {
            // Prima la destinazione, poi via il vecchio: lo stesso nome resta sempre nel grafo.
            self.wanted = Some(self.names.combined.clone());
            self.flush();
            let new = self.pending.take();
            let node = new.as_ref().and_then(|m| m.node);
            let old = std::mem::replace(&mut self.active, new);
            drop(old);
            eprintln!("[uscita] sink combinato {} pronto (nodo {}): l'uscita va lì", self.names.combined, node.map_or("?".into(), |n| n.to_string()));
        }
    }

    fn drop_modules(&mut self) {
        if self.active.is_some() || self.pending.is_some() {
            self.pending = None;
            self.active = None;
            eprintln!("[uscita] sink combinato {} tolto", self.names.combined);
        }
    }

    /// Scrive nei metadati la chiave voluta, se serve e se si può (metadati trovati e uscita
    /// collegata); altrimenti ci riprova al prossimo evento del registro.
    fn flush(&mut self) {
        if self.wanted == self.written {
            return;
        }
        let Some(md) = &self.metadata else { return };
        // SAFETY: il flusso d'uscita vive quanto il nodo.
        let id = unsafe { pw_sys::pw_stream_get_node_id(self.output) };
        if id == spa_sys::SPA_ID_INVALID {
            return;
        }
        md.set_property(id, "target.object", self.wanted.as_ref().map(|_| "Spa:String"), self.wanted.as_deref());
        if self.verbose {
            eprintln!("[uscita] target.object dell'uscita (nodo {id}) nei metadati: {}", self.wanted.as_deref().unwrap_or("tolto"));
        }
        self.written = self.wanted.clone();
    }

    fn global(this: &Weak<RefCell<Destination>>, registry: &RegistryRc, g: &GlobalObject<&spa::utils::dict::DictRef>) {
        let Some(rc) = this.upgrade() else { return };
        let mut guard = rc.borrow_mut();
        let d = &mut *guard;
        let get = |k: &str| g.props.and_then(|p| p.get(k));
        match g.type_ {
            ObjectType::Metadata if get("metadata.name") == Some("default") => {
                if let Ok(md) = registry.bind::<pw::metadata::Metadata, _>(g) {
                    d.metadata = Some(md);
                    d.flush();
                }
            }
            ObjectType::Node => {
                let Some(name) = get("node.name") else { return };
                if name == d.names.output {
                    d.flush();
                    return;
                }
                if get("media.class") != Some("Audio/Sink") {
                    return;
                }
                if name == d.names.combined {
                    let path = get("object.path");
                    for m in d.pending.iter_mut().chain(d.active.iter_mut()) {
                        if Some(m.path.as_str()) == path {
                            m.node = Some(g.id);
                        }
                    }
                    return;
                }
                if d.is_own(name) || check_name(name).is_err() {
                    return;
                }
                let description = get("node.description").or_else(|| get("node.nick")).unwrap_or(name);
                d.present.insert(g.id, Output::new(name, description));
                d.reconcile();
            }
            ObjectType::Port if get("port.direction") == Some("in") => {
                let Some(node) = get("node.id").and_then(|v| v.parse::<u32>().ok()) else { return };
                if let Some(m) = d.pending.as_mut().filter(|m| m.node == Some(node) && m.ports_since.is_none()) {
                    m.ports_since = Some(Instant::now());
                }
            }
            _ => {}
        }
    }

    fn remove(&mut self, id: u32) {
        if self.present.remove(&id).is_some() {
            self.reconcile();
        }
    }
}
