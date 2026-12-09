//! Lo stato della finestra senza Slint: impostazioni, file, colloquio con il nodo (testabile
//! con un nodo finto).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use os_profiles::control::{self, Reply};
use os_profiles::outputs::{Choice, Listing};
use os_profiles::settings::Settings;
use os_profiles::Profile;

use crate::view::Throttle;

pub struct App {
    pub settings: Settings,
    pub path: PathBuf,
    pub socket: PathBuf,
    /// Ultimo stato accettato dal nodo (None: nodo mai raggiunto, o perso).
    pub sent: Option<Profile>,
    /// Ultimo stato dell'interruttore generale accettato dal nodo (doc 12.16).
    pub sent_dolby: Option<bool>,
    /// Il nodo rispondeva all'ultima interrogazione.
    pub connected: bool,
    pub throttle: Throttle,
    /// Un invio è già programmato.
    pub flush_pending: bool,
    pub error: String,
    /// Uscite (doc 12.18): l'ultima risposta del nodo a `uscite` (i dispositivi presenti), e
    /// l'ultima scelta accettata dal nodo.
    pub listing: Option<Listing>,
    pub sent_outputs: Option<Choice>,
    /// Il nodo conosce i comandi delle uscite (None: non ancora chiesto; un nodo della 0.3.0
    /// risponde `errore`).
    pub outputs_known: Option<bool>,
    /// Il nodo usa un'altra uscita, cambiata da fuori dopo il primo contatto.
    pub outputs_mismatch: bool,
    /// Il dispositivo su cui suona l'uscita adesso, secondo il nodo (`dispositivo=` di `stato`).
    pub active_device: Option<String>,
    /// Ultimo tentativo di avviare il servizio, per non ripeterlo a ogni interrogazione.
    pub start_attempt: Option<Instant>,
    /// Su Windows: le copie su più dispositivi (doc 12.18, W3).
    #[cfg(windows)]
    pub copies: crate::copies::Copies,
}

impl App {
    pub fn new(settings: Settings, path: PathBuf, socket: PathBuf, throttle: Throttle, error: String) -> App {
        #[cfg(windows)]
        let path_for_copies = path.clone();
        App {
            settings,
            path,
            socket,
            sent: None,
            sent_dolby: None,
            connected: false,
            throttle,
            flush_pending: false,
            error,
            listing: None,
            sent_outputs: None,
            outputs_known: None,
            outputs_mismatch: false,
            active_device: None,
            start_attempt: None,
            #[cfg(windows)]
            copies: crate::copies::Copies::new(path_for_copies),
        }
    }

    /// Salva il file e manda al nodo lo stato attivo, se è cambiato.
    pub fn flush(&mut self) {
        self.error.clear();
        if let Err(e) = self.settings.save(&self.path) {
            self.error = format!("设置未保存：{e:#}");
        }
        #[cfg(windows)]
        self.copies.apply(self.settings.outputs());
        if !self.connected {
            return;
        }
        let active = self.settings.active();
        if self.sent != Some(active) {
            self.send(active);
        }
        let dolby = self.settings.dolby();
        if self.connected && self.sent_dolby != Some(dolby) {
            self.send_dolby(dolby);
        }
        if self.connected {
            self.send_outputs();
        }
    }

    /// Manda al nodo la parte della scelta delle uscite che è cambiata rispetto all'ultima
    /// accettata: un comando per cambio. Prima la sincronia, così un sink combinato nuovo nasce
    /// già con quella giusta. Niente se il nodo non conosce le uscite o non è ancora allineato.
    pub fn send_outputs(&mut self) {
        if self.outputs_known != Some(true) {
            return;
        }
        let Some(sent) = self.sent_outputs.clone() else { return };
        let saved = self.settings.outputs().clone();
        if sent.sync() != saved.sync() {
            if !self.command(&control::sync_command(saved.sync())) {
                return;
            }
            if let Some(s) = self.sent_outputs.as_mut() {
                s.set_sync(saved.sync());
            }
        }
        if !sent.same_devices(&saved) && self.command(&control::outputs_command(&saved)) {
            if let Some(s) = self.sent_outputs.as_mut() {
                // Stessi nomi e descrizioni della scelta salvata: validi per costruzione.
                let _ = s.set_devices(saved.devices().to_vec());
            }
        }
    }

    /// Un comando al nodo: true se accettato. Un rifiuto diventa l'errore da mostrare, un nodo
    /// non raggiungibile lo stato "non collegato".
    fn command(&mut self, line: &str) -> bool {
        match control::send(&self.socket, line) {
            Ok(Reply::Ok(_)) => true,
            Ok(Reply::Error(e)) => {
                self.error = format!("节点拒绝了「{line}」：{e}");
                false
            }
            Err(_) => {
                self.lost();
                false
            }
        }
    }

    /// Il nodo non risponde più: al prossimo contatto si riallinea tutto.
    fn lost(&mut self) {
        self.connected = false;
        self.sent = None;
        self.sent_dolby = None;
        self.sent_outputs = None;
        self.outputs_known = None;
        self.listing = None;
        self.outputs_mismatch = false;
        self.active_device = None;
    }

    /// Chiede al nodo le uscite. Al primo contatto vale la scelta salvata; dopo, un cambio fatto
    /// da fuori (`os-ctl`) si mostra senza imporre la nostra, come per il profilo.
    fn poll_outputs(&mut self, first: bool) {
        if self.outputs_known == Some(false) {
            return;
        }
        match control::send(&self.socket, control::OUTPUTS_QUERY) {
            Ok(Reply::Ok(text)) => {
                let Ok(listing) = Listing::parse(&text) else {
                    self.error = "无法识别节点对「uscite」的回复".to_string();
                    return;
                };
                self.outputs_known = Some(true);
                let node = listing.choice().ok();
                self.listing = Some(listing);
                let Some(node) = node else { return };
                let saved = self.settings.outputs().clone();
                let same = node.same_devices(&saved) && node.sync() == saved.sync();
                if same {
                    self.sent_outputs = Some(saved);
                    self.outputs_mismatch = false;
                } else if first || self.sent_outputs.is_none() {
                    self.sent_outputs = Some(node);
                    self.send_outputs();
                    self.outputs_mismatch = false;
                } else {
                    // La sincronia conta solo in combinata.
                    self.outputs_mismatch = !node.same_devices(&saved) || (saved.devices().len() >= 2 && node.sync() != saved.sync());
                }
            }
            Ok(Reply::Error(_)) => {
                self.outputs_known = Some(false);
                self.listing = None;
            }
            Err(_) => self.lost(),
        }
    }

    /// Chiede al nodo di ricaricare la calibrazione del dispositivo su cui suona l'uscita. La
    /// finestra ha già scritto il file delle impostazioni: il nodo lo rilegge.
    pub fn send_eq(&mut self) {
        if !self.connected {
            return;
        }
        match control::send(&self.socket, control::EQ_COMMAND) {
            Ok(Reply::Ok(_)) => {}
            Ok(Reply::Error(e)) => self.error = format!("节点拒绝重新加载 EQ：{e}"),
            Err(_) => self.lost(),
        }
    }

    /// Manda al nodo l'interruttore generale.
    pub fn send_dolby(&mut self, on: bool) {        match control::send(&self.socket, &control::dolby_command(on)) {
            Ok(Reply::Ok(_)) => self.sent_dolby = Some(on),
            Ok(Reply::Error(e)) => self.error = format!("节点拒绝了「{}」：{e}", control::dolby_command(on)),
            Err(_) => self.lost(),
        }
    }

    pub fn send(&mut self, profile: Profile) {
        match control::send(&self.socket, &control::profile_command(&profile)) {
            Ok(Reply::Ok(_)) => self.sent = Some(profile),
            Ok(Reply::Error(e)) => self.error = format!("节点拒绝了 {profile}：{e}"),
            Err(_) => self.lost(),
        }
        self.throttle.sent(Instant::now());
    }

    /// Chiede lo stato al nodo; restituisce il testo da mostrare.
    pub fn poll(&mut self) -> String {
        #[cfg(windows)]
        self.copies.poll();
        match control::send(&self.socket, "stato") {
            Ok(Reply::Ok(text)) => {
                let field = |k: &str| control::field(&text, k).unwrap_or("?").to_string();
                let node_profile = field("profilo");
                let first = !self.connected;
                self.connected = true;
                let active = self.settings.active();
                let same = node_profile.parse::<Profile>().ok() == Some(active);
                if same {
                    self.sent = Some(active);
                } else if first {
                    // Il nodo è partito con un altro profilo: vale quello delle impostazioni.
                    self.send(active);
                }
                // Interruttore generale: un nodo senza il campo (prima della 12.16) è sempre acceso.
                let mut node_dolby = control::parse_on_off(&field("dolby")).unwrap_or(true);
                let dolby = self.settings.dolby();
                if node_dolby == dolby {
                    self.sent_dolby = Some(dolby);
                } else if first {
                    self.send_dolby(dolby);
                    if self.sent_dolby == Some(dolby) {
                        node_dolby = dolby;
                    }
                }
                let modulo = if !node_dolby {
                    "Dolby 处理已关闭（立体声）"
                } else if field("modulo") == "fermo" {
                    "等待音频"
                } else {
                    "正在处理"
                };
                if self.connected {
                    self.poll_outputs(first);
                }
                // Il dispositivo su cui suona l'uscita adesso: lo dice il nodo. `-` è "nessuno".
                self.active_device = match control::field(&text, "dispositivo") {
                    Some(d) if d != "-" => Some(d.to_string()),
                    _ => None,
                };
                if !self.connected {
                    return format!("节点未运行（{}）", self.socket.display());
                }
                let mut mismatch = String::new();
                if !same && !first {
                    mismatch += &format!(" · 节点正在使用 {node_profile}");
                }
                if node_dolby != dolby && !first {
                    mismatch += if node_dolby { " · 节点中 Dolby 已开启" } else { " · 节点中 Dolby 已关闭" };
                }
                if self.outputs_mismatch {
                    mismatch += " · 节点中的输出不同";
                }
                format!("节点已连接 · {modulo}{mismatch}")
            }
            Ok(Reply::Error(e)) => {
                self.connected = true;
                format!("节点返回错误：{e}")
            }
            Err(_) => {
                self.lost();
                // Il servizio è fermo (per esempio dopo "完全退出"): lo si riavvia da qui, così
                // riaprire la finestra basta a riavere l'audio. Un tentativo ogni tanto, non a
                // ogni interrogazione: un fallimento non deve martellare systemd.
                self.ensure_service();
                format!("节点未运行（{}）", self.socket.display())
            }
        }
    }

    /// Avvia il servizio se è fermo e non lo si è già provato da poco. Sul thread della finestra
    /// è un `systemctl start` che torna subito (il servizio parte in background); il primo
    /// contatto utile arriva all'interrogazione successiva.
    fn ensure_service(&mut self) {
        const RETRY: Duration = Duration::from_secs(10);
        let now = Instant::now();
        if self.start_attempt.is_some_and(|t| now.duration_since(t) < RETRY) {
            return;
        }
        // Solo se il servizio esiste: senza unità (avvio a mano di os-pipewire) non si tocca
        // niente.
        if !os_profiles::vsm::service_known() {
            return;
        }
        self.start_attempt = Some(now);
        if let Err(e) = os_profiles::vsm::start_service() {
            self.error = format!("无法启动服务：{e:#}");
        }
    }
}


// Il nodo finto usa un socket Unix: su Windows il nodo non c'è e i test non si compilano.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use os_profiles::model::Ieq;
    use os_profiles::outputs::Output;
    use os_profiles::settings::Kind;

    /// Lo stato del nodo finto.
    struct State {
        profile: String,
        /// Comandi ricevuti.
        cmds: Vec<String>,
        dolby: bool,
        /// Uscite: la scelta del nodo e i sink presenti; `outputs` falso = nodo della 0.3.0, che
        /// non conosce i comandi.
        choice: Choice,
        present: Vec<Output>,
        outputs: bool,
    }

    /// Nodo finto: risponde come os-pipewire (`profilo`, `dolby`, `stato`, `uscite`, `uscita`,
    /// `sincronia`) e registra i comandi; rifiuta gli stati che contengono "custom3".
    struct FakeNode {
        socket: PathBuf,
        state: Arc<Mutex<State>>,
    }

    impl FakeNode {
        fn start(name: &str, profile: &str) -> FakeNode {
            Self::with_outputs(name, profile, Vec::new())
        }

        fn with_outputs(name: &str, profile: &str, present: Vec<Output>) -> FakeNode {
            let socket = std::env::temp_dir().join(format!("os-ui-{name}-{}.sock", std::process::id()));
            let _ = std::fs::remove_file(&socket);
            let listener = UnixListener::bind(&socket).unwrap();
            let state = Arc::new(Mutex::new(State { profile: profile.to_string(), cmds: Vec::new(), dolby: true, choice: Choice::default(), present, outputs: true }));
            let st = state.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(s) = stream else { return };
                    let mut line = String::new();
                    BufReader::new(&s).read_line(&mut line).unwrap();
                    let line = line.trim().to_string();
                    let mut g = st.lock().unwrap();
                    let words: Vec<&str> = line.split_whitespace().collect();
                    let reply = match words.as_slice() {
                        ["profilo", p] if p.contains("custom3") => "errore no".to_string(),
                        ["profilo", p] => {
                            g.profile = p.to_string();
                            format!("ok profilo {p}")
                        }
                        ["dolby", v @ ("on" | "off")] => {
                            g.dolby = *v == "on";
                            format!("ok dolby {v}")
                        }
                        ["stato"] => format!("ok profilo={} dolby={} modulo=fermo cambi=0 uscita={}", g.profile, control::on_off(g.dolby), g.choice.state_field()),
                        ["uscite"] if g.outputs => format!("ok {}", Listing::new(&g.choice, &g.present).to_line()),
                        ["uscita", rest @ ..] if g.outputs => {
                            let names = os_profiles::outputs::parse_command(rest).unwrap();
                            let devices = names
                                .iter()
                                .map(|n| Output::new(n.as_str(), g.present.iter().find(|p| p.name == *n).map_or(n.as_str(), |p| p.description.as_str())))
                                .collect();
                            g.choice.set_devices(devices).unwrap();
                            format!("ok uscita {}", g.choice.command_args())
                        }
                        ["sincronia", v @ ("on" | "off")] if g.outputs => {
                            g.choice.set_sync(*v == "on");
                            format!("ok sincronia {v}")
                        }
                        _ => "errore comando sconosciuto".to_string(),
                    };
                    g.cmds.push(line);
                    (&s).write_all(format!("{reply}\n").as_bytes()).unwrap();
                }
            });
            FakeNode { socket, state }
        }

        fn profile(&self) -> String {
            self.state.lock().unwrap().profile.clone()
        }

        /// Comandi ricevuti che cominciano con una di queste parole.
        fn commands(&self, words: &[&str]) -> Vec<String> {
            self.state.lock().unwrap().cmds.iter().filter(|c| words.iter().any(|w| c.split(' ').next() == Some(*w))).cloned().collect()
        }

        /// Comandi `profilo` ricevuti.
        fn changes(&self) -> Vec<String> {
            self.commands(&["profilo"])
        }

        /// Comandi delle uscite ricevuti (non le domande `uscite`).
        fn output_changes(&self) -> Vec<String> {
            self.commands(&["uscita", "sincronia"])
        }
    }

    impl Drop for FakeNode {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.socket);
        }
    }

    fn app(name: &str, socket: PathBuf) -> App {
        let path = std::env::temp_dir().join(format!("os-ui-{name}-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        App::new(Settings::default(), path, socket, Throttle::new(Duration::from_millis(100)), String::new())
    }

    #[test]
    fn nodo_assente() {
        let mut a = app("assente", std::env::temp_dir().join("os-ui-nessun-nodo.sock"));
        assert!(a.poll().starts_with("节点未运行"));
        assert!(!a.connected);
        a.settings.select(Kind::Music);
        a.flush();
        assert_eq!(Settings::load(&a.path).unwrap().active_kind(), Kind::Music, "salvato anche senza nodo");
        assert!(a.error.is_empty());
        std::fs::remove_file(&a.path).unwrap();
    }

    #[test]
    fn allineamento_e_cambi() {
        let node = FakeNode::start("cambi", "voice");
        let mut a = app("cambi", node.socket.clone());
        // Primo contatto: il nodo usa voice, le impostazioni film:off → gli si manda film:off.
        assert!(a.poll().starts_with("节点已连接"));
        assert_eq!(node.profile(), "film:off");
        assert_eq!(a.sent, Some(Profile::Film { ieq: Ieq::Off }));
        // Un cambio dall'interfaccia arriva al nodo ed è salvato; ripetere lo stesso stato no.
        a.settings.set_ieq(Ieq::Warm).unwrap();
        a.flush();
        a.flush();
        assert_eq!(node.changes(), ["profilo film:off", "profilo film:warm"]);
        assert_eq!(Settings::load(&a.path).unwrap().active(), Profile::Film { ieq: Ieq::Warm });
        // Cambiato da fuori (os-ctl) dopo il primo contatto: lo si mostra, senza imporre il nostro.
        node.state.lock().unwrap().profile = "music:warm".into();
        let status = a.poll();
        assert!(status.contains("节点正在使用 music:warm"), "{status}");
        assert_eq!(node.profile(), "music:warm");
        // Un rifiuto del nodo diventa un errore da mostrare.
        a.settings.select(Kind::Custom3);
        a.flush();
        assert!(a.error.contains("拒绝"), "{}", a.error);
        std::fs::remove_file(&a.path).unwrap();
    }

    #[test]
    fn interruttore_generale() {
        let node = FakeNode::start("dolby", "film:off");
        let mut a = app("dolby", node.socket.clone());
        // Salvato spento: al primo contatto il nodo (acceso) viene spento.
        a.settings.set_dolby(false);
        assert!(a.poll().contains("Dolby 处理已关闭"));
        assert!(!node.state.lock().unwrap().dolby);
        assert_eq!(a.sent_dolby, Some(false));
        // Riacceso dalla finestra: un solo comando, salvato nel file.
        a.settings.set_dolby(true);
        a.flush();
        a.flush();
        assert!(node.state.lock().unwrap().dolby);
        assert_eq!(node.commands(&["dolby"]), ["dolby off", "dolby on"]);
        assert!(Settings::load(&a.path).unwrap().dolby());
        // Spento da fuori (os-ctl): lo si mostra senza imporre il nostro.
        node.state.lock().unwrap().dolby = false;
        let status = a.poll();
        assert!(status.contains("节点中 Dolby 已关闭"), "{status}");
        assert!(!node.state.lock().unwrap().dolby);
        std::fs::remove_file(&a.path).unwrap();
    }

    const HDMI: &str = "alsa_output.pci-0000_01_00.1.hdmi-stereo";
    const SPDIF: &str = "alsa_output.pci-0000_00_1f.3.iec958-stereo";
    const BUDS: &str = "bluez_output.AA_BB_CC_DD_EE_FF.1";

    fn present() -> Vec<Output> {
        vec![Output::new(HDMI, "Monitor"), Output::new(SPDIF, "S/PDIF"), Output::new(BUDS, "Auricolari")]
    }

    #[test]
    fn uscite_primo_contatto_e_un_comando_per_cambio() {
        let node = FakeNode::with_outputs("uscite", "film:off", present());
        let mut a = app("uscite", node.socket.clone());
        a.settings.outputs_mut().set_devices(vec![Output::new(HDMI, "Monitor"), Output::new(BUDS, "Auricolari")]).unwrap();
        a.settings.outputs_mut().set_sync(false);
        // Primo contatto: il nodo è in automatica, vale la scelta salvata. Prima la sincronia.
        assert!(a.poll().starts_with("节点已连接"));
        assert_eq!(node.output_changes(), ["sincronia off".to_string(), format!("uscita {HDMI} {BUDS}")]);
        assert!(node.state.lock().unwrap().choice.same_devices(a.settings.outputs()));
        // Le righe: i tre sink del nodo, con le spunte salvate.
        let lines = crate::view::output_lines(a.settings.outputs(), a.listing.as_ref());
        let show: Vec<(&str, bool)> = lines.iter().map(|l| (l.description.as_str(), l.chosen)).collect();
        assert_eq!(show, [("Auricolari", true), ("Monitor", true), ("S/PDIF", false)]);
        // Una spunta in più: un comando; ripetere l'invio non manda niente.
        a.settings.outputs_mut().set_chosen(Output::new(SPDIF, "S/PDIF"), true).unwrap();
        a.flush();
        a.flush();
        a.poll();
        assert_eq!(node.output_changes()[2..], [format!("uscita {SPDIF} {HDMI} {BUDS}")]);
        // La sincronia: un comando.
        a.settings.outputs_mut().set_sync(true);
        a.flush();
        assert_eq!(node.output_changes()[3..], ["sincronia on"]);
        // Via tutte le spunte: automatica.
        a.settings.outputs_mut().set_devices(Vec::new()).unwrap();
        a.flush();
        assert_eq!(node.output_changes()[4..], ["uscita auto"]);
        assert!(node.state.lock().unwrap().choice.is_auto());
        assert!(a.error.is_empty(), "{}", a.error);
        assert!(Settings::load(&a.path).unwrap().outputs().is_auto());
        std::fs::remove_file(&a.path).unwrap();
    }

    #[test]
    fn uscite_cambiate_da_fuori_e_dispositivo_assente() {
        let node = FakeNode::with_outputs("uscite-fuori", "film:off", present());
        let mut a = app("uscite-fuori", node.socket.clone());
        // Scelti gli auricolari, che poi il nodo non vede più (Bluetooth spento).
        a.settings.outputs_mut().set_chosen(Output::new(BUDS, "Auricolari"), true).unwrap();
        a.poll();
        assert_eq!(node.output_changes(), [format!("uscita {BUDS}")]);
        node.state.lock().unwrap().present.retain(|p| p.name != BUDS);
        a.poll();
        let lines = crate::view::output_lines(a.settings.outputs(), a.listing.as_ref());
        let buds = lines.iter().find(|l| l.name == BUDS).unwrap();
        assert!(buds.chosen && buds.note == "未连接", "{buds:?}");
        // Cambiata da fuori (os-ctl uscita auto): la si mostra, senza rimandare la nostra.
        node.state.lock().unwrap().choice.set_devices(Vec::new()).unwrap();
        let status = a.poll();
        assert!(status.contains("节点中的输出不同"), "{status}");
        assert!(a.outputs_mismatch);
        assert_eq!(node.output_changes().len(), 1, "nessun comando in più");
        // Una modifica dalla finestra la sostituisce.
        a.settings.outputs_mut().set_chosen(Output::new(HDMI, "Monitor"), true).unwrap();
        a.flush();
        assert_eq!(node.output_changes()[1..], [format!("uscita {HDMI} {BUDS}")]);
        assert!(!a.poll().contains("diversa"));
        std::fs::remove_file(&a.path).unwrap();
    }

    #[test]
    fn nodo_senza_uscite() {
        // Un nodo della 0.3.0: niente comandi delle uscite, nessun errore, il resto funziona.
        let node = FakeNode::start("vecchio", "film:off");
        node.state.lock().unwrap().outputs = false;
        let mut a = app("vecchio", node.socket.clone());
        a.settings.outputs_mut().set_chosen(Output::new(HDMI, "Monitor"), true).unwrap();
        assert!(a.poll().starts_with("节点已连接"));
        assert_eq!(a.outputs_known, Some(false));
        a.settings.select(Kind::Music);
        a.flush();
        assert!(node.output_changes().is_empty());
        assert_eq!(node.changes().last().map(String::as_str), Some("profilo music:balanced"));
        assert!(a.error.is_empty(), "{}", a.error);
        assert!(Settings::load(&a.path).unwrap().outputs().is_chosen(HDMI), "la scelta si salva comunque");
        std::fs::remove_file(&a.path).unwrap();
    }
}
