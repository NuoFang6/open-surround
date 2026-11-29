//! Uscite del nodo, la parte senza PipeWire (doc 12.18, passo L2): dove deve andare l'uscita per
//! una scelta dei dispositivi, e gli argomenti di `libpipewire-module-combine-stream` per il sink
//! combinato. Il collegamento con il grafo è in `destination.rs`.

use os_profiles::outputs::{device_key, Choice, Output, Routing};

/// Dove deve suonare l'uscita del nodo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Want {
    /// Nessun dispositivo scelto: la destinazione di partenza (`--target`, o il session manager).
    Auto,
    /// Un dispositivo, con il nome che ha adesso nel grafo (per il Bluetooth il suffisso può essere
    /// diverso da quello salvato), o quello salvato se è assente.
    Device(String),
    /// Il sink combinato con questi membri.
    Combined(Members),
}

/// I membri del sink combinato e la sincronia: due sink combinati con gli stessi `Members` sono
/// lo stesso (le regole non dipendono dal suffisso del Bluetooth né dalle descrizioni).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Members {
    /// Valori di `node.name` delle regole ([`member_match`]).
    matches: Vec<String>,
    sync: bool,
}

/// Il nome di un dispositivo scelto fra i sink presenti: prima lo stesso nome, poi lo stesso
/// dispositivo ([`device_key`]); `None` se è assente.
pub fn present_name<'a>(chosen: &str, present: &'a [Output]) -> Option<&'a str> {
    present
        .iter()
        .find(|s| s.name == chosen)
        .or_else(|| present.iter().find(|s| device_key(&s.name) == device_key(chosen)))
        .map(|s| s.name.as_str())
}

/// Che cosa vuole la scelta, con i sink presenti adesso.
pub fn want(choice: &Choice, present: &[Output]) -> Want {
    match choice.routing() {
        Routing::Auto => Want::Auto,
        Routing::Single(d) => Want::Device(present_name(&d.name, present).unwrap_or(&d.name).to_string()),
        Routing::Combined { devices, sync } => Want::Combined(Members { matches: devices.iter().map(|d| member_match(&d.name)).collect(), sync }),
    }
}

/// Il `target.object` delle proprietà del flusso d'uscita all'avvio: il dispositivo fisso della
/// scelta salvata, oppure `--target`. Con la combinata `--target`, finché il sink combinato non è
/// pronto.
pub fn start_target(choice: &Choice, args_target: Option<&str>) -> Option<String> {
    match choice.routing() {
        Routing::Single(d) => Some(d.name.clone()),
        _ => args_target.map(str::to_string),
    }
}

/// Il valore di `target.object` nei metadati, sul nodo dell'uscita, per mandarla a `dest` (`None`:
/// automatica, cioè `--target` o il session manager). `None` vuol dire nessuna chiave: basta la
/// destinazione delle proprietà del flusso, ed è il caso dell'automatica per chi non usa la
/// sezione. `-1` vuol dire "nessuna destinazione" per WirePlumber anche se le proprietà ne hanno
/// una (`linking/find-defined-target`).
pub fn metadata_key(dest: Option<&str>, args_target: Option<&str>, props_target: Option<&str>) -> Option<String> {
    let dest = dest.or(args_target);
    if dest == props_target {
        None
    } else {
        Some(dest.unwrap_or("-1").to_string())
    }
}

/// Una stringa SPA-JSON tra virgolette.
pub fn spa_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// I caratteri speciali di un'espressione regolare estesa (POSIX), preceduti da `\`.
fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\^$.|?*+()[]{}".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Il valore di `node.name` nella regola di un membro. Per il Bluetooth un'espressione regolare
/// (il `~` iniziale) sull'indirizzo, così il membro entra qualunque sia il suffisso del profilo;
/// per gli altri il nome intero, confrontato tale e quale.
pub fn member_match(name: &str) -> String {
    if name.starts_with("bluez_output.") {
        format!("~^{}(\\..*)?$", regex_escape(device_key(name)))
    } else {
        name.to_string()
    }
}

/// Gli argomenti del modulo per il sink combinato. I membri entrano ed escono da soli quando i
/// dispositivi compaiono e spariscono; cambiare i membri o la sincronia vuol dire caricare un
/// modulo nuovo. Priorità bassa: il sink combinato non diventa mai il default da solo. I flussi
/// verso i dispositivi non rimescolano i canali (`node.dont-remix`), come l'uscita del nodo quando
/// va a un dispositivo direttamente.
///
/// `path` va in `object.path` del sink, che il registro mostra: il nodo riconosce così il sink di
/// ogni modulo caricato, anche quando due hanno lo stesso `node_name` (il nuovo e il vecchio).
pub fn module_args(members: &Members, node_name: &str, description: &str, path: &str) -> String {
    let matches: Vec<String> = members.matches.iter().map(|m| format!("{{ media.class = \"Audio/Sink\" node.name = {} }}", spa_string(m))).collect();
    format!(
        "{{ combine.mode = sink node.name = {} node.description = {} combine.latency-compensate = {} \
         combine.props = {{ object.path = {} audio.position = [ FL FR ] priority.session = 1 priority.driver = 1 }} \
         stream.props = {{ node.dont-remix = true }} \
         stream.rules = [ {{ matches = [ {} ] actions = {{ create-stream = {{ }} }} }} ] }}",
        spa_string(node_name),
        spa_string(description),
        members.sync,
        spa_string(path),
        matches.join(" ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const HDMI: &str = "alsa_output.pci-0000_01_00.1.hdmi-stereo";
    const BUDS: &str = "bluez_output.AA_BB_CC_DD_EE_FF.1";

    fn out(name: &str) -> Output {
        Output::new(name, name)
    }

    #[test]
    fn destinazioni() {
        let one = Choice::new(vec![out(HDMI)], true).unwrap();
        let two = Choice::new(vec![out(HDMI), out(BUDS)], true).unwrap();
        assert_eq!(start_target(&Choice::default(), None), None);
        assert_eq!(start_target(&Choice::default(), Some("x")), Some("x".into()));
        assert_eq!(start_target(&one, Some("x")), Some(HDMI.into()), "il dispositivo salvato prima di --target");
        assert_eq!(start_target(&two, Some("x")), Some("x".into()), "la combinata arriva dopo");
        // Automatica: nessuna chiave se le proprietà hanno già la destinazione di partenza.
        assert_eq!(metadata_key(None, None, None), None);
        assert_eq!(metadata_key(None, Some("x"), Some("x")), None);
        // Partiti con un dispositivo fisso nelle proprietà: per l'automatica va tolto.
        assert_eq!(metadata_key(None, None, Some(HDMI)), Some("-1".into()));
        assert_eq!(metadata_key(None, Some("x"), Some(HDMI)), Some("x".into()));
        // Un dispositivo: la chiave, salvo che sia già nelle proprietà.
        assert_eq!(metadata_key(Some(HDMI), None, None), Some(HDMI.into()));
        assert_eq!(metadata_key(Some(HDMI), None, Some(HDMI)), None);
        assert_eq!(metadata_key(Some("x"), Some("x"), Some("x")), None);
    }

    #[test]
    fn stringhe() {
        assert_eq!(spa_string("a"), r#""a""#);
        assert_eq!(spa_string(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(member_match(HDMI), HDMI);
        assert_eq!(member_match(BUDS), r"~^bluez_output\.AA_BB_CC_DD_EE_FF(\..*)?$");
        assert_eq!(member_match("bluez_output.AA_BB_CC_DD_EE_FF"), r"~^bluez_output\.AA_BB_CC_DD_EE_FF(\..*)?$");
        assert_eq!(member_match("a.b"), "a.b", "fuori dal Bluetooth il nome è confrontato tale e quale");
    }

    #[test]
    fn scelte() {
        let present = [out(HDMI), out("bluez_output.AA_BB_CC_DD_EE_FF.2")];
        let mut c = Choice::default();
        assert_eq!(want(&c, &present), Want::Auto);
        c.set_devices(vec![out(BUDS)]).unwrap();
        assert_eq!(want(&c, &present), Want::Device("bluez_output.AA_BB_CC_DD_EE_FF.2".into()), "il nome di adesso");
        assert_eq!(want(&c, &[]), Want::Device(BUDS.into()), "assente: quello salvato");
        c.set_devices(vec![out(BUDS), out(HDMI)]).unwrap();
        let Want::Combined(on) = want(&c, &present) else { panic!() };
        let args = module_args(&on, "x-combinata", "d", "x-combinata:1");
        assert!(args.contains(r#"node.name = "x-combinata""#), "{args}");
        assert!(args.contains(r#"object.path = "x-combinata:1""#), "{args}");
        assert!(args.contains("combine.latency-compensate = true"), "{args}");
        assert!(args.contains(&format!(r#"node.name = "{HDMI}""#)), "{args}");
        assert!(args.contains(r#"node.name = "~^bluez_output\\.AA_BB_CC_DD_EE_FF(\\..*)?$""#), "{args}");
        c.set_sync(false);
        let Want::Combined(off) = want(&c, &present) else { panic!() };
        assert_ne!(on, off);
        assert!(module_args(&off, "x-combinata", "d", "p").contains("combine.latency-compensate = false"));
        // I membri non dipendono dal suffisso del Bluetooth né dalle descrizioni: un modulo
        // caricato resta buono quando il dispositivo si ricollega con un altro profilo.
        c.set_devices(vec![Output::new("bluez_output.AA_BB_CC_DD_EE_FF.2", "altra"), out(HDMI)]).unwrap();
        assert_eq!(want(&c, &present), Want::Combined(off));
    }
}
