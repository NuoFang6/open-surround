//! Uscite del nodo (doc 12.18, passo L1): su quali dispositivi suona l'uscita di open-surround.
//!
//! La scelta ([`Choice`]) è un insieme di dispositivi di uscita di PipeWire, ognuno con il suo
//! `node.name` e la descrizione (per mostrarlo quando non è connesso), più l'interruttore della
//! sincronia. Il significato è quello della decisione D2 ([`Routing`]):
//! - nessun dispositivo: decide il sistema, come fino alla 0.3.0;
//! - uno: l'uscita del nodo va a quel dispositivo, direttamente;
//! - due o più: il nodo crea un sink combinato con quei membri e ci manda la sua uscita.
//!
//! La sincronia (accesa di default, D3) vale solo con due o più dispositivi: fuori dalla
//! combinata l'uscita non deve cambiare in niente (requisito vincolante della 12.18), e
//! [`Routing`] la porta solo nel caso combinato.
//!
//! Qui ci sono anche gli argomenti del comando `uscita` ([`parse_command`]) e la risposta al
//! comando `uscite` ([`Listing`]): i dispositivi presenti e quelli scelti, in una riga JSON.

use std::collections::HashSet;

use anyhow::{bail, Context as _, Result};
use serde::{Deserialize, Serialize};

/// La parola del comando `uscita` che vuol dire "nessuna scelta": decide il sistema.
pub const AUTO: &str = "auto";

/// Un dispositivo di uscita: il sink di PipeWire, per nome. Nel file delle impostazioni i campi
/// sconosciuti si ignorano, come nel resto del file (dalla 0.4.0).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    /// `node.name` del sink.
    pub name: String,
    /// `node.description`, per mostrarlo anche quando non è connesso.
    pub description: String,
}

impl Output {
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Output {
        Output { name: name.into(), description: description.into() }
    }
}

/// La parte del `node.name` che identifica il dispositivo: due nomi con la stessa chiave sono lo
/// stesso dispositivo.
///
/// - Bluetooth: `bluez_output.<indirizzo>`. Il suffisso che segue (`.1`, `.a2dp-sink`, …) cambia
///   con il profilo e con la versione di PipeWire, l'indirizzo no.
/// - Tutti gli altri, ALSA compreso: il nome intero. In un nome ALSA la parte dopo la scheda è la
///   mappatura, e sulla stessa scheda mappature diverse sono uscite fisiche diverse, presenti
///   insieme: l'analogica e l'S/PDIF, oppure `hdmi-stereo` e `hdmi-stereo-extra1`, che sono due
///   monitor. Confrontare solo la scheda le confonderebbe. Il profilo della scheda lo cambia
///   l'utente, non cambia da solo come quello del Bluetooth: dopo un cambio il dispositivo scelto
///   risulta non connesso e quello nuovo si può spuntare, invece di mandare l'audio a un'uscita
///   che l'utente non ha scelto.
pub fn device_key(name: &str) -> &str {
    const BLUEZ: &str = "bluez_output.";
    match name.strip_prefix(BLUEZ).and_then(|rest| rest.find('.')) {
        Some(i) if i > 0 => &name[..BLUEZ.len() + i],
        _ => name,
    }
}

/// Un `node.name` che si può scegliere: non vuoto, senza spazi né caratteri di controllo (i
/// comandi sono parole separate da spazi) e diverso da [`AUTO`].
pub fn check_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("nome del dispositivo vuoto");
    }
    if name == AUTO {
        bail!("«{AUTO}» non è il nome di un dispositivo");
    }
    if name.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("{name:?}: il nome di un dispositivo non può contenere spazi");
    }
    Ok(())
}

/// Nomi validi ([`check_name`]) e ognuno di un dispositivo diverso ([`device_key`]).
fn check_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let mut keys = HashSet::new();
    for name in names {
        check_name(name)?;
        if !keys.insert(device_key(name)) {
            bail!("{name}: dispositivo ripetuto");
        }
    }
    Ok(())
}

/// Dove suona l'uscita del nodo: i dispositivi scelti e la sincronia.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// In ordine di nome, al più uno per dispositivo.
    devices: Vec<Output>,
    sync: bool,
}

impl Default for Choice {
    /// Nessun dispositivo (decide il sistema), sincronia accesa (D3).
    fn default() -> Choice {
        Choice { devices: Vec::new(), sync: true }
    }
}

/// Che cosa fa il nodo con una scelta (D2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Routing<'a> {
    /// Nessun dispositivo scelto: il nodo non indica una destinazione e decide il sistema
    /// (WirePlumber), come fino alla 0.3.0.
    Auto,
    /// Un dispositivo: l'uscita del nodo va lì direttamente, senza sink combinato e senza ritardi.
    Single(&'a Output),
    /// Due o più: sink combinato con questi membri. Con `sync` i dispositivi più veloci sono
    /// ritardati fino al più lento (`combine.latency-compensate`).
    Combined { devices: &'a [Output], sync: bool },
}

impl Choice {
    /// Una scelta; errore se un nome non è valido o se due nomi sono lo stesso dispositivo.
    pub fn new(devices: Vec<Output>, sync: bool) -> Result<Choice> {
        let mut c = Choice { devices: Vec::new(), sync };
        c.set_devices(devices)?;
        Ok(c)
    }

    /// I dispositivi scelti, in ordine di nome.
    pub fn devices(&self) -> &[Output] {
        &self.devices
    }

    /// Nessun dispositivo scelto.
    pub fn is_auto(&self) -> bool {
        self.devices.is_empty()
    }

    /// L'interruttore della sincronia, come è stato messo. Il nodo lo usa solo in combinata:
    /// vedi [`Choice::routing`].
    pub fn sync(&self) -> bool {
        self.sync
    }

    pub fn set_sync(&mut self, on: bool) {
        self.sync = on;
    }

    /// Sostituisce i dispositivi scelti. Con un errore (nome non valido, dispositivo ripetuto) la
    /// scelta non cambia.
    pub fn set_devices(&mut self, mut devices: Vec<Output>) -> Result<()> {
        check_names(devices.iter().map(|d| d.name.as_str()))?;
        devices.sort_by(|a, b| a.name.cmp(&b.name));
        self.devices = devices;
        Ok(())
    }

    /// Spunta o toglie un dispositivo, come la casella della finestra. Spuntare un dispositivo già
    /// scelto ne aggiorna nome e descrizione (per il Bluetooth il suffisso può essere cambiato).
    pub fn set_chosen(&mut self, device: Output, chosen: bool) -> Result<()> {
        check_name(&device.name)?;
        let key = device_key(&device.name);
        let mut devices: Vec<Output> = self.devices.iter().filter(|d| device_key(&d.name) != key).cloned().collect();
        if chosen {
            devices.push(device);
        }
        self.set_devices(devices)
    }

    /// Il dispositivo è fra quelli scelti ([`device_key`]).
    pub fn is_chosen(&self, name: &str) -> bool {
        self.devices.iter().any(|d| device_key(&d.name) == device_key(name))
    }

    /// Stessi dispositivi ([`device_key`]), qualunque siano descrizioni e sincronia: per
    /// confrontare la scelta salvata con quella del nodo.
    pub fn same_devices(&self, other: &Choice) -> bool {
        let keys = |c: &Choice| {
            let mut k: Vec<String> = c.devices.iter().map(|d| device_key(&d.name).to_string()).collect();
            k.sort();
            k
        };
        keys(self) == keys(other)
    }

    /// Che cosa fa il nodo con questa scelta (D2). La sincronia c'è solo nel caso combinato.
    pub fn routing(&self) -> Routing<'_> {
        match self.devices.as_slice() {
            [] => Routing::Auto,
            [one] => Routing::Single(one),
            many => Routing::Combined { devices: many, sync: self.sync },
        }
    }

    /// Gli argomenti del comando `uscita`: [`AUTO`] oppure i nomi, separati da spazi.
    pub fn command_args(&self) -> String {
        if self.devices.is_empty() {
            AUTO.to_string()
        } else {
            self.devices.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(" ")
        }
    }

    /// Il valore del campo `uscita=` della risposta a `stato`: [`AUTO`] oppure il numero dei
    /// dispositivi scelti.
    pub fn state_field(&self) -> String {
        if self.devices.is_empty() {
            AUTO.to_string()
        } else {
            self.devices.len().to_string()
        }
    }
}

/// Gli argomenti del comando `uscita` (le parole dopo `uscita`): [`AUTO`] da solo, oppure uno o
/// più nomi validi, ognuno di un dispositivo diverso. Restituisce i nomi, nessuno per [`AUTO`].
pub fn parse_command(args: &[&str]) -> Result<Vec<String>> {
    const USAGE: &str = "uso: uscita auto | uscita <node.name> [<node.name> …]";
    match args {
        [] => bail!("{USAGE}"),
        [AUTO] => Ok(Vec::new()),
        names => {
            check_names(names.iter().copied()).context(USAGE)?;
            Ok(names.iter().map(|n| n.to_string()).collect())
        }
    }
}

/// La risposta al comando `uscite`: i dispositivi di uscita presenti, quelli scelti anche se
/// assenti, e la sincronia. Sta in una riga (`ok <JSON>`). Chi la legge ignora i campi che non
/// conosce, così una versione successiva del nodo può aggiungerne.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    /// L'interruttore della sincronia ([`Choice::sync`]).
    pub sync: bool,
    pub devices: Vec<Entry>,
}

/// Una riga di [`Listing`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub description: String,
    /// Il dispositivo è nel grafo.
    pub present: bool,
    /// Il dispositivo è fra quelli scelti.
    pub chosen: bool,
}

impl Listing {
    /// Unisce i sink presenti (senza quelli di open-surround, che il nodo toglie prima) e la
    /// scelta. Un dispositivo scelto e presente compare una volta, con il nome e la descrizione di
    /// adesso (per il Bluetooth il suffisso può essere diverso da quello salvato); uno scelto e
    /// assente compare con quelli salvati. Le righe sono in ordine di descrizione e poi di nome,
    /// così nella finestra non si spostano quando un dispositivo va e viene.
    pub fn new(choice: &Choice, present: &[Output]) -> Listing {
        let mut devices: Vec<Entry> = present
            .iter()
            .map(|s| Entry { name: s.name.clone(), description: s.description.clone(), present: true, chosen: false })
            .collect();
        for c in choice.devices() {
            // Prima lo stesso nome, poi un altro nome dello stesso dispositivo non ancora preso.
            let hit = devices.iter().position(|e| e.present && e.name == c.name).or_else(|| {
                devices.iter().position(|e| e.present && !e.chosen && device_key(&e.name) == device_key(&c.name))
            });
            match hit {
                Some(i) => devices[i].chosen = true,
                None => devices.push(Entry { name: c.name.clone(), description: c.description.clone(), present: false, chosen: true }),
            }
        }
        devices.sort_by(|a, b| (&a.description, &a.name).cmp(&(&b.description, &b.name)));
        Listing { sync: choice.sync(), devices }
    }

    /// Il testo che segue `ok`: JSON compatto, su una riga.
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).unwrap()
    }

    /// Legge il testo che segue `ok`.
    pub fn parse(text: &str) -> Result<Listing> {
        serde_json::from_str(text).context("risposta a «uscite»")
    }

    /// La scelta del nodo, con i nomi e le descrizioni della risposta.
    pub fn choice(&self) -> Result<Choice> {
        let chosen = self.devices.iter().filter(|e| e.chosen).map(|e| Output::new(&e.name, &e.description)).collect();
        Choice::new(chosen, self.sync)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chiavi() {
        assert_eq!(device_key("bluez_output.AA_BB_CC_DD_EE_FF.1"), "bluez_output.AA_BB_CC_DD_EE_FF");
        assert_eq!(device_key("bluez_output.AA_BB_CC_DD_EE_FF.a2dp-sink"), "bluez_output.AA_BB_CC_DD_EE_FF");
        assert_eq!(device_key("bluez_output.AA_BB_CC_DD_EE_FF"), "bluez_output.AA_BB_CC_DD_EE_FF");
        assert_eq!(device_key("bluez_output..1"), "bluez_output..1", "indirizzo vuoto: nome intero");
        assert_eq!(device_key("alsa_output.pci-0000_01_00.1.hdmi-stereo"), "alsa_output.pci-0000_01_00.1.hdmi-stereo");
    }

    #[test]
    fn nomi() {
        for ok in ["alsa_output.pci-0000_01_00.1.hdmi-stereo", "bluez_output.AA_BB.1", "x"] {
            check_name(ok).unwrap();
        }
        for bad in ["", "auto", "a b", "a\tb", "a\u{7f}"] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
    }
}
