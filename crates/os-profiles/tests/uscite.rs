//! Passo L1 della 12.18: la scelta dei dispositivi di uscita in [`Settings`] e nel JSON, i comandi
//! `uscita` e `sincronia`, la risposta a `uscite` e `os-ctl`.
//!
//! - Requisito vincolante, la parte del file (criterio 1): senza dispositivi scelti il JSON è
//!   identico byte per byte a quello della 0.3.0, che lo legge; con un solo dispositivo non c'è
//!   sincronia.
//! - D2: nessuna spunta = automatica, una = dispositivo fisso, due o più = combinata. D3:
//!   sincronia accesa di default.
//! - Identità dei dispositivi: il Bluetooth per indirizzo, tutti gli altri per nome intero.

use std::path::PathBuf;

use os_profiles::control::{outputs_command, sync_command, Reply};
use os_profiles::outputs::{device_key, parse_command, Choice, Entry, Listing, Output, Routing};
use os_profiles::settings::{Kind, Settings};

const HDMI: &str = "alsa_output.pci-0000_01_00.1.hdmi-stereo";
const HDMI_EXTRA1: &str = "alsa_output.pci-0000_01_00.1.hdmi-stereo-extra1";
const HDMI_SURROUND: &str = "alsa_output.pci-0000_01_00.1.hdmi-surround";
const SPDIF: &str = "alsa_output.pci-0000_00_1f.3.iec958-stereo";
const BUDS: &str = "bluez_output.AA_BB_CC_DD_EE_FF.1";
const BUDS_OTHER_PROFILE: &str = "bluez_output.AA_BB_CC_DD_EE_FF.2";

fn fixture(name: &str) -> String {
    std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap()
}

fn out(name: &str) -> Output {
    Output::new(name, format!("descrizione di {name}"))
}

/// Il file come lo legge la 0.3.0: stessi campi, `deny_unknown_fields`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct File030 {
    version: u32,
    active: String,
    gaming_performance: bool,
    #[serde(default)]
    dolby: Option<bool>,
    profiles: Vec<String>,
}

fn readable_by_030(text: &str) -> bool {
    serde_json::from_str::<File030>(text).is_ok()
}

/// I due file di `fixtures` sono stati scritti dal codice della 0.3.0 (`settings.rs` invariato
/// fino al passo L1).
#[test]
fn senza_scelta_il_file_e_quello_della_0_3_0() {
    assert_eq!(Settings::default().to_json(), fixture("settings-0.3.0-default.json"));
    for name in ["settings-0.3.0-default.json", "settings-0.3.0-dolby-off.json"] {
        let text = fixture(name);
        let mut s = Settings::from_json(&text).unwrap();
        assert_eq!(s.to_json(), text, "{name}: letto e riscritto");
        assert!(s.outputs().is_auto() && s.outputs().sync(), "{name}: automatica, sincronia accesa");
        assert_eq!(s.outputs().routing(), Routing::Auto);
        // La sincronia spenta senza dispositivi non si scrive.
        s.outputs_mut().set_sync(false);
        assert_eq!(s.to_json(), text, "{name}: sincronia spenta senza dispositivi");
        // Un giro: uno, due, nessuno.
        s.outputs_mut().set_chosen(out(HDMI), true).unwrap();
        let one = s.to_json();
        assert!(one.contains("\"outputs\"") && !readable_by_030(&one), "{name}: con un dispositivo il file è nuovo");
        s.outputs_mut().set_chosen(out(BUDS), true).unwrap();
        s.outputs_mut().set_devices(vec![]).unwrap();
        assert_eq!(s.to_json(), text, "{name}: tornando a nessun dispositivo");
        assert!(readable_by_030(&s.to_json()));
    }
}

#[test]
fn json_con_scelta() {
    let mut s = Settings::default();
    s.select(Kind::Music);
    s.outputs_mut().set_devices(vec![out(BUDS), out(HDMI)]).unwrap();
    let text = s.to_json();
    assert!(text.contains("\"outputs\"") && !text.contains("outputs_sync"), "sincronia accesa: non scritta\n{text}");
    let back = Settings::from_json(&text).unwrap();
    assert_eq!(back, s);
    let names: Vec<&str> = back.outputs().devices().iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, [HDMI, BUDS], "in ordine di nome");
    assert_eq!(back.outputs().devices()[1].description, format!("descrizione di {BUDS}"));

    s.outputs_mut().set_sync(false);
    let text = s.to_json();
    assert!(text.contains("\"outputs_sync\": false"), "{text}");
    assert_eq!(Settings::from_json(&text).unwrap(), s);
    // Con un solo dispositivo la sincronia spenta si salva: vale quando se ne aggiunge un altro.
    s.outputs_mut().set_chosen(out(BUDS), false).unwrap();
    assert!(!Settings::from_json(&s.to_json()).unwrap().outputs().sync());

    let base = r#""version":1,"active":"film","gaming_performance":true,"profiles":[]"#;
    let file = |extra: &str| format!("{{{base}{extra}}}");
    let hdmi = format!(r#"{{"name":"{HDMI}","description":"Monitor"}}"#);
    // Campi accettati: la sincronia accesa scritta, la sincronia senza dispositivi.
    let ok = Settings::from_json(&file(&format!(r#","outputs":[{hdmi}],"outputs_sync":true"#))).unwrap();
    assert_eq!(ok.outputs().devices(), [Output::new(HDMI, "Monitor")]);
    assert!(ok.outputs().sync());
    assert!(!Settings::from_json(&file(r#","outputs":[],"outputs_sync":false"#)).unwrap().outputs().sync());
    // Un campo sconosciuto in un'uscita si ignora, come nel resto del file (dalla 0.4.0).
    let extra = Settings::from_json(&file(&format!(r#","outputs":[{{"name":"{HDMI}","description":"Monitor","extra":1}}]"#))).unwrap();
    assert_eq!(extra.outputs().devices(), [Output::new(HDMI, "Monitor")]);
    // Rifiutati: nome non valido, dispositivo ripetuto (anche per indirizzo), campi mancanti in
    // un'uscita.
    for bad in [
        r#","outputs":[{"name":"a b","description":"x"}]"#.to_string(),
        r#","outputs":[{"name":"auto","description":"x"}]"#.to_string(),
        format!(r#","outputs":[{hdmi},{hdmi}]"#),
        format!(r#","outputs":[{{"name":"{BUDS}","description":"x"}},{{"name":"{BUDS_OTHER_PROFILE}","description":"y"}}]"#),
        format!(r#","outputs":[{{"name":"{HDMI}"}}]"#),
        r#","outputs_sync":"no""#.to_string(),
    ] {
        assert!(Settings::from_json(&file(&bad)).is_err(), "{bad}");
    }
}

#[test]
fn scelta_d2_e_sincronia_d3() {
    let mut c = Choice::default();
    assert!(c.sync(), "D3: sincronia accesa di default");
    assert_eq!(c.routing(), Routing::Auto);
    assert_eq!(c.state_field(), "auto");

    c.set_chosen(out(HDMI), true).unwrap();
    assert_eq!(c.routing(), Routing::Single(&out(HDMI)), "uno: dispositivo fisso, senza sincronia");
    c.set_sync(false);
    assert_eq!(c.routing(), Routing::Single(&out(HDMI)));
    assert_eq!(c.state_field(), "1");

    c.set_chosen(out(BUDS), true).unwrap();
    assert_eq!(c.routing(), Routing::Combined { devices: &[out(HDMI), out(BUDS)], sync: false });
    c.set_sync(true);
    assert_eq!(c.routing(), Routing::Combined { devices: &[out(HDMI), out(BUDS)], sync: true });
    assert_eq!(c.state_field(), "2");

    c.set_chosen(out(HDMI), false).unwrap();
    assert_eq!(c.routing(), Routing::Single(&out(BUDS)));
    c.set_chosen(out(BUDS), false).unwrap();
    assert_eq!(c.routing(), Routing::Auto);
    // Togliere un dispositivo non scelto non cambia niente.
    c.set_chosen(out(SPDIF), false).unwrap();
    assert!(c.is_auto());
}

#[test]
fn identita_dei_dispositivi() {
    assert_eq!(device_key(BUDS), device_key(BUDS_OTHER_PROFILE), "Bluetooth: conta l'indirizzo");
    assert_ne!(device_key(HDMI), device_key(HDMI_EXTRA1), "due monitor della stessa scheda");
    assert_ne!(device_key(HDMI), device_key(HDMI_SURROUND), "ALSA: un altro profilo è un altro nome");

    let mut c = Choice::default();
    c.set_chosen(out(BUDS), true).unwrap();
    assert!(c.is_chosen(BUDS_OTHER_PROFILE));
    // Spuntato di nuovo con un altro suffisso: un solo dispositivo, con nome e descrizione nuovi.
    c.set_chosen(Output::new(BUDS_OTHER_PROFILE, "Auricolari"), true).unwrap();
    assert_eq!(c.devices(), [Output::new(BUDS_OTHER_PROFILE, "Auricolari")]);
    // Un errore lascia la scelta com'era.
    assert!(c.set_devices(vec![out(BUDS), out(BUDS_OTHER_PROFILE)]).is_err(), "stesso indirizzo");
    assert!(c.set_chosen(out("a b"), true).is_err());
    assert_eq!(c.devices(), [Output::new(BUDS_OTHER_PROFILE, "Auricolari")]);
    // Due monitor si possono scegliere insieme.
    c.set_devices(vec![out(HDMI), out(HDMI_EXTRA1)]).unwrap();
    assert_eq!(c.devices().len(), 2);

    // Confronto fra scelte: contano i dispositivi, non descrizioni, suffissi o sincronia.
    let a = Choice::new(vec![out(BUDS), out(HDMI)], true).unwrap();
    let b = Choice::new(vec![Output::new(HDMI, "altra"), Output::new(BUDS_OTHER_PROFILE, "")], false).unwrap();
    assert!(a.same_devices(&b));
    assert!(!a.same_devices(&Choice::new(vec![out(HDMI)], true).unwrap()));
    assert!(!a.same_devices(&Choice::new(vec![out(HDMI_EXTRA1), out(BUDS)], true).unwrap()));
}

#[test]
fn risposta_a_uscite() {
    let present = [Output::new(SPDIF, "S/PDIF"), Output::new(HDMI, "Monitor"), Output::new(BUDS_OTHER_PROFILE, "Auricolari")];
    let choice = Choice::new(
        vec![Output::new(BUDS, "Auricolari (salvati)"), Output::new(HDMI, "Monitor"), Output::new(HDMI_EXTRA1, "Secondo monitor")],
        false,
    )
    .unwrap();
    let l = Listing::new(&choice, &present);
    let entry = |name: &str, description: &str, present, chosen| Entry { name: name.into(), description: description.into(), present, chosen };
    assert_eq!(
        l.devices,
        [
            entry(BUDS_OTHER_PROFILE, "Auricolari", true, true),
            entry(HDMI, "Monitor", true, true),
            entry(SPDIF, "S/PDIF", true, false),
            entry(HDMI_EXTRA1, "Secondo monitor", false, true),
        ],
        "presenti con il nome di adesso, scelti assenti con quello salvato, in ordine di descrizione"
    );
    assert!(!l.sync);

    let line = l.to_line();
    assert!(!line.contains('\n'));
    assert_eq!(Reply::parse(&format!("ok {line}\n")).unwrap(), Reply::Ok(line.clone()));
    assert_eq!(Listing::parse(&line).unwrap(), l);
    let node = l.choice().unwrap();
    assert!(node.same_devices(&choice) && !node.sync());
    // Una versione successiva del nodo può aggiungere campi.
    let extra = line.replacen('{', r#"{"combinata":true,"#, 1).replace(r#""chosen":true}"#, r#""chosen":true,"ritardo_ms":0}"#);
    assert_eq!(Listing::parse(&extra).unwrap(), l);
    assert!(Listing::parse("{}").is_err());

    // Nessuna scelta: tutti presenti, nessuno scelto; una descrizione con a capo resta su una riga.
    let l = Listing::new(&Choice::default(), &[Output::new("x", "riga\naltra riga")]);
    assert_eq!(l.devices, [entry("x", "riga\naltra riga", true, false)]);
    assert!(l.sync && !l.to_line().contains('\n'));
    assert!(l.choice().unwrap().is_auto());
}

#[test]
fn comandi() {
    assert!(parse_command(&["auto"]).unwrap().is_empty());
    assert_eq!(parse_command(&[HDMI, BUDS]).unwrap(), [HDMI, BUDS]);
    for bad in [&[][..], &["auto", HDMI], &[HDMI, HDMI], &[BUDS, BUDS_OTHER_PROFILE], &[""], &["a\tb"]] {
        assert!(parse_command(bad).is_err(), "{bad:?}");
    }
    // `outputs_command` produce quello che `parse_command` legge.
    for choice in [Choice::default(), Choice::new(vec![out(BUDS)], true).unwrap(), Choice::new(vec![out(BUDS), out(HDMI)], false).unwrap()] {
        let command = outputs_command(&choice);
        let words: Vec<&str> = command.split(' ').collect();
        assert_eq!(words[0], "uscita");
        let names: Vec<String> = choice.devices().iter().map(|d| d.name.clone()).collect();
        assert_eq!(parse_command(&words[1..]).unwrap(), names, "{command}");
    }
    assert_eq!(sync_command(true), "sincronia on");
    assert_eq!(sync_command(false), "sincronia off");
}

/// `os-ctl` con un nodo finto: stampa la risposta così com'è ed esce con errore se il nodo
/// rifiuta.
#[cfg(unix)]
#[test]
fn os_ctl_con_le_uscite() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::process::Command;

    let listing = Listing::new(&Choice::new(vec![out(HDMI)], true).unwrap(), &[Output::new(HDMI, "Monitor"), Output::new(SPDIF, "S/PDIF")]);
    let line = listing.to_line();
    let path = std::env::temp_dir().join(format!("os-ctl-uscite-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let reply_line = line.clone();
    let server = std::thread::spawn(move || {
        let mut received = Vec::new();
        for _ in 0..3 {
            let (s, _) = listener.accept().unwrap();
            let mut command = String::new();
            BufReader::new(&s).read_line(&mut command).unwrap();
            let command = command.trim().to_string();
            let words: Vec<&str> = command.split(' ').collect();
            let reply = match words.as_slice() {
                ["uscite"] => format!("ok {reply_line}"),
                ["uscita", args @ ..] => match parse_command(args) {
                    Ok(_) => format!("ok {command}"),
                    Err(e) => format!("errore {e:#}"),
                },
                _ => "errore comando sconosciuto".to_string(),
            };
            (&s).write_all(format!("{reply}\n").as_bytes()).unwrap();
            received.push(command);
        }
        received
    });
    let os_ctl = |args: &[&str]| Command::new(env!("CARGO_BIN_EXE_os-ctl")).arg("--socket").arg(&path).args(args).output().unwrap();

    let r = os_ctl(&["uscite"]);
    assert!(r.status.success());
    let stdout = String::from_utf8(r.stdout).unwrap();
    assert_eq!(stdout, format!("ok {line}\n"));
    assert_eq!(Listing::parse(stdout.trim_end().strip_prefix("ok ").unwrap()).unwrap(), listing);

    let r = os_ctl(&["uscita", HDMI, BUDS]);
    assert!(r.status.success());
    assert_eq!(String::from_utf8(r.stdout).unwrap(), format!("ok uscita {HDMI} {BUDS}\n"));

    let r = os_ctl(&["uscita", BUDS, BUDS_OTHER_PROFILE]);
    assert!(!r.status.success(), "rifiutato dal nodo: os-ctl esce con errore");
    assert!(String::from_utf8(r.stderr).unwrap().contains("dispositivo ripetuto"));

    assert_eq!(server.join().unwrap(), ["uscite".to_string(), format!("uscita {HDMI} {BUDS}"), format!("uscita {BUDS} {BUDS_OTHER_PROFILE}")]);
    std::fs::remove_file(&path).unwrap();
}
