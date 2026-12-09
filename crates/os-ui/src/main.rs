//! os-ui: la finestra di open-surround con gli stessi controlli di Dolby Access (fase 6, doc
//! 12.15, passo L3).
//!
//! Lo stato è un [`Settings`] del modello: a ogni cambio la finestra salva il file delle
//! impostazioni e manda al nodo `os-pipewire` il comando `profilo <stato>` sul socket di
//! controllo; ogni 2 s chiede `stato` al nodo e lo mostra. Al primo contatto con il nodo, se il
//! suo profilo è diverso da quello delle impostazioni, gli manda quello delle impostazioni.
//!
//! Uso:
//!   os-ui [opzioni]
//!     --settings <file>   file delle impostazioni (default ~/.config/open-surround/settings.json)
//!     --socket <path>     socket del nodo (default $XDG_RUNTIME_DIR/open-surround/control.sock)
//!   All'avvio controlla gli aggiornamenti al più una volta al giorno (si disattiva dalla
//!   finestra; doc 12.15, "Aggiornamenti").
//!   Per le prove:
//!     --select <profilo>  profilo attivo all'avvio (gaming, film, …, custom3), senza salvare
//!     --page uscita       parte dalla pagina "Uscita" (doc 12.18)
//!     --snapshot <f.ppm>  salva un'immagine della finestra dopo l'avvio ed esce

// Su Windows, nella build release (quella del pacchetto), niente console accanto alla finestra.
// In debug resta, per vedere i messaggi.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
#[cfg(windows)]
mod copies;
#[cfg(target_os = "linux")]
mod single;
#[cfg(target_os = "linux")]
mod tray;
#[cfg(target_os = "linux")]
mod update;
mod view;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use os_profiles::control;
use os_profiles::settings::{default_path, Kind, Settings};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use app::App;
#[cfg(target_os = "linux")]
use update::{Msg, Updater};
use view::Throttle;

slint::include_modules!();

/// Intervallo minimo fra due invii mentre si trascina uno slider del GEQ.
const GEQ_INTERVAL: Duration = Duration::from_millis(100);
/// Ogni quanto chiedere lo stato al nodo.
const POLL: Duration = Duration::from_secs(2);

struct Args {
    settings: PathBuf,
    socket: PathBuf,
    select: Option<Kind>,
    page: i32,
    snapshot: Option<PathBuf>,
}

impl Args {
    fn parse() -> Result<Args> {
        let mut a = Args { settings: default_path()?, socket: control::default_socket_path()?, select: None, page: 0, snapshot: None };
        let mut it = std::env::args().skip(1);
        while let Some(flag) = it.next() {
            let mut val = || it.next().with_context(|| format!("manca il valore di {flag}"));
            match flag.as_str() {
                "--settings" => a.settings = val()?.into(),
                "--socket" => a.socket = val()?.into(),
                "--select" => a.select = Some(val()?.parse()?),
                "--page" => {
                    a.page = match val()?.as_str() {
                        "profili" => 0,
                        "uscita" => 1,
                        "calibrazione" => 2,
                        p => bail!("--page: profili, uscita o calibrazione, non {p}"),
                    }
                }
                "--snapshot" => a.snapshot = Some(val()?.into()),
                "-h" | "--help" => {
                    let usage: Vec<&str> = include_str!("main.rs").lines().take_while(|l| l.starts_with("//!")).map(|l| l.trim_start_matches("//!")).collect();
                    eprintln!("{}", usage.join("\n"));
                    std::process::exit(0);
                }
                _ => bail!("opzione sconosciuta: {flag} (vedi --help)"),
            }
        }
        Ok(a)
    }
}

/// Copia lo stato di `Settings` nelle proprietà della finestra. Gli slider del GEQ si
/// ricreano (`rebuild`) quando cambiano i valori da fuori (profilo, "Predefinito"): uno slider
/// trascinato smette di seguire il modello, e uno nuovo riparte dal valore giusto. Durante il
/// trascinamento invece si aggiornano solo le righe, per non distruggere lo slider in mano
/// all'utente.
fn refresh(ui: &AppWindow, app: &App, rebuild: bool) {
    let s = &app.settings;
    ui.set_active(view::kind_index(s.active_kind()));
    ui.set_dolby(s.dolby());
    ui.set_performance(s.performance());
    if let Some(ieq) = s.ieq() {
        ui.set_ieq(view::ieq_index(ieq));
    }
    if let Some(c) = s.custom() {
        ui.set_virtualizer(c.virtualizer);
        ui.set_leveler(c.leveler);
        let bands: Vec<Band> = c.geq.iter().zip(view::band_labels()).map(|(&v, hz)| Band { hz: hz.into(), value: v as f32 }).collect();
        let current = ui.get_geq();
        let rows = current.as_any().downcast_ref::<VecModel<Band>>().filter(|m| m.row_count() == bands.len());
        match rows {
            Some(m) if !rebuild => {
                for (i, b) in bands.into_iter().enumerate() {
                    if m.row_data(i).as_ref() != Some(&b) {
                        m.set_row_data(i, b);
                    }
                }
            }
            _ => ui.set_geq(ModelRc::new(VecModel::from(bands))),
        }
    }
    refresh_outputs(ui, app, rebuild);
    refresh_eq(ui, app, rebuild);
    #[cfg(not(windows))]
    {
        ui.set_node_ok(app.connected);
        // Il servizio è fermo e la finestra non è riuscita ad avviarlo: il pulsante lo dice.
        ui.set_node_stopped(!app.connected && os_profiles::vsm::service_known());
    }
    ui.set_error(SharedString::from(app.error.as_str()));
}

/// La sezione "校准": le righe e il riepilogo.
fn refresh_eq(ui: &AppWindow, app: &App, rebuild: bool) {
    #[cfg(windows)]
    {
        let _ = (ui, app, rebuild);
    }
    #[cfg(not(windows))]
    {
        let present = app
            .listing
            .as_ref()
            .map(|l| l.devices.iter().filter(|e| e.present).map(|e| os_profiles::Output::new(e.name.as_str(), e.description.as_str())).collect::<Vec<_>>())
            .unwrap_or_default();
        let active = app.active_device.as_deref();
        let rows: Vec<EqRow> = view::eq_lines(&app.settings, &present, active)
            .into_iter()
            .map(|l| EqRow { name: l.name.into(), description: l.description.into(), active: l.active, enabled: l.enabled, file: l.file.into(), note: l.note.into() })
            .collect();
        let current = ui.get_eqs();
        let model = current.as_any().downcast_ref::<VecModel<EqRow>>().filter(|m| m.row_count() == rows.len());
        match model {
            Some(m) if !rebuild => {
                for (i, r) in rows.into_iter().enumerate() {
                    if m.row_data(i).as_ref() != Some(&r) {
                        m.set_row_data(i, r);
                    }
                }
            }
            _ => ui.set_eqs(ModelRc::new(VecModel::from(rows))),
        }
        ui.set_eq_here(true);
        ui.set_eq_summary(view::eq_summary(&app.settings, active).into());
        ui.set_eq_note(eq_note(app).into());
    }
}

/// La nota della sezione "校准": senza nodo non si sa quale dispositivo sta suonando.
#[cfg(not(windows))]
fn eq_note(app: &App) -> &'static str {
    if !app.connected {
        "节点未运行：无法确定当前输出设备，EQ 在节点启动后按设备生效。"
    } else if app.active_device.is_none() {
        "输出还没有连接到设备。"
    } else {
        ""
    }
}

/// La sezione "Uscita". Le caselle si ricreano a ogni azione dell'utente (`rebuild`): una casella
/// cliccata cambia da sola il proprio stato e smetterebbe di seguire la scelta, per esempio se il
/// nodo la rifiuta.
/// Le righe della sezione "Uscita": su Linux i dispositivi del nodo, su Windows le copie (W3).
fn output_lines(app: &App) -> Vec<view::OutputLine> {
    #[cfg(windows)]
    return view::copy_lines(app.settings.outputs(), &app.copies.present, app.copies.main_id.as_deref(), app.copies.fresh_status());
    #[cfg(not(windows))]
    view::output_lines(app.settings.outputs(), app.listing.as_ref())
}

fn refresh_outputs(ui: &AppWindow, app: &App, rebuild: bool) {
    let saved = app.settings.outputs();
    let rows: Vec<OutputRow> = output_lines(app)
        .into_iter()
        .map(|l| OutputRow { name: l.name.into(), description: l.description.into(), chosen: l.chosen, note: l.note.into() })
        .collect();
    let current = ui.get_outputs();
    let model = current.as_any().downcast_ref::<VecModel<OutputRow>>().filter(|m| m.row_count() == rows.len());
    match model {
        Some(m) if !rebuild => {
            for (i, r) in rows.into_iter().enumerate() {
                if m.row_data(i).as_ref() != Some(&r) {
                    m.set_row_data(i, r);
                }
            }
        }
        _ => ui.set_outputs(ModelRc::new(VecModel::from(rows))),
    }
    ui.set_outputs_sync(saved.sync());
    ui.set_outputs_combined(saved.devices().len() >= 2);
    #[cfg(windows)]
    {
        // Su Windows: copie del principale, niente sincronia, stato del processo di fondo in
        // fondo alla finestra al posto di quello del nodo.
        ui.set_outputs_copies(true);
        ui.set_outputs_summary(view::copies_summary(saved).into());
        let main = app.copies.main_name().map_or("nessuna uscita predefinita".to_string(), |n| n.to_string());
        ui.set_outputs_main(format!("主输出：{main}").into());
        let (ok, text) = view::copies_status(saved, app.copies.status.as_ref(), os_mirror::status::now_unix(), &app.copies.problem);
        ui.set_node_ok(ok);
        ui.set_node_status(text.into());
        ui.set_outputs_note("".into());
    }
    #[cfg(not(windows))]
    {
        ui.set_outputs_summary(view::outputs_summary(saved).into());
        ui.set_outputs_note(linux_outputs_note(app).into());
    }
}

/// La nota della sezione "Uscita" su Linux, sul nodo.
#[cfg(not(windows))]
fn linux_outputs_note(app: &App) -> &'static str {
    if !app.connected {
        "节点未运行：无法列出当前设备。选择会被保存，在节点启动后生效。"
    } else if app.outputs_known == Some(false) {
        "正在运行的节点不支持输出选择：请更新并重启（systemctl --user restart open-surround）。"
    } else if app.outputs_mismatch {
        "节点正在使用另一个输出（在窗口外被改动）：在这里修改会覆盖它。"
    } else {
        ""
    }
}

/// La finestra con i callback collegati a `app`: la usano `main` e il test dei clic.
fn build(app: &Rc<RefCell<App>>) -> Result<AppWindow> {
    let ui = AppWindow::new()?;
    let names: Vec<SharedString> = view::PROFILE_NAMES.iter().map(|&n| n.into()).collect();
    ui.set_profiles(ModelRc::new(VecModel::from(names)));
    refresh(&ui, &app.borrow(), true);

    // Un'azione dell'utente: cambia Settings, aggiorna la finestra, salva e manda al nodo.
    // `slider`: viene da uno slider del GEQ, quindi invio limitato (al più uno ogni
    // GEQ_INTERVAL) e niente ricostruzione degli slider.
    let act = {
        let (app, weak) = (app.clone(), ui.as_weak());
        Rc::new(move |f: &dyn Fn(&mut Settings) -> Result<()>, slider: bool| {
            let Some(ui) = weak.upgrade() else { return };
            let mut a = app.borrow_mut();
            if let Err(e) = f(&mut a.settings) {
                a.error = format!("{e:#}");
                refresh(&ui, &a, !slider);
                return;
            }
            let delay = if slider { a.throttle.delay(Instant::now()) } else { Duration::ZERO };
            if delay.is_zero() {
                a.flush();
            } else if !a.flush_pending {
                a.flush_pending = true;
                let (app, weak) = (app.clone(), weak.clone());
                Timer::single_shot(delay, move || {
                    let mut a = app.borrow_mut();
                    a.flush_pending = false;
                    a.flush();
                    if let Some(ui) = weak.upgrade() {
                        refresh(&ui, &a, false);
                    }
                });
            }
            refresh(&ui, &a, !slider);
        })
    };

    let f = act.clone();
    ui.on_select(move |i| {
        if let Some(k) = view::kind_at(i) {
            f(
                &|s| {
                    s.select(k);
                    Ok(())
                },
                false,
            );
        }
    });
    let f = act.clone();
    ui.on_set_dolby(move |on| {
        f(
            &|s| {
                s.set_dolby(on);
                Ok(())
            },
            false,
        )
    });
    let f = act.clone();
    ui.on_set_performance(move |on| f(&|s| s.set_performance(on), false));
    let f = act.clone();
    ui.on_set_ieq(move |i| {
        if let Some(ieq) = view::ieq_at(i) {
            f(&|s| s.set_ieq(ieq), false);
        }
    });
    let f = act.clone();
    ui.on_set_virtualizer(move |on| f(&|s| s.set_virtualizer(on), false));
    let f = act.clone();
    ui.on_set_leveler(move |on| f(&|s| s.set_leveler(on), false));
    let f = act.clone();
    ui.on_set_geq(move |band, v| {
        let value = view::slider_value(v);
        f(&|s| s.set_geq(band as usize, value).map(|_| ()), true);
    });
    let f = act.clone();
    let a = app.clone();
    ui.on_set_output(move |i, chosen| {
        // La riga cliccata, come la mostra la finestra adesso.
        let line = usize::try_from(i).ok().and_then(|i| output_lines(&a.borrow()).into_iter().nth(i));
        if let Some(l) = line {
            let device = os_profiles::Output::new(l.name, l.description);
            f(&|s| s.outputs_mut().set_chosen(device.clone(), chosen), false);
        }
    });
    let f = act.clone();
    ui.on_set_outputs_sync(move |on| {
        f(
            &|s| {
                s.outputs_mut().set_sync(on);
                Ok(())
            },
            false,
        )
    });
    let f = act.clone();
    ui.on_reset(move || {
        f(
            &|s| {
                s.reset();
                Ok(())
            },
            false,
        )
    });

    // 校准: la curva di un dispositivo. La finestra scrive il file delle impostazioni e manda
    // `eq` al nodo, che rilegge la curva per il dispositivo su cui suona l'uscita.
    #[cfg(not(windows))]
    {
        let f = act.clone();
        let a = app.clone();
        ui.on_set_eq_enabled(move |i, on| {
            let Some(line) = usize::try_from(i).ok().and_then(|i| eq_rows(&a.borrow()).into_iter().nth(i)) else { return };
            f(
                &|s| {
                    let path = s.eq_for(&line.name).path;
                    s.set_eq(&line.name, on, &path);
                    Ok(())
                },
                false,
            );
            a.borrow_mut().send_eq();
        });
        let a = app.clone();
        ui.on_pick_eq_file(move |i| {
            let Some(line) = usize::try_from(i).ok().and_then(|i| eq_rows(&a.borrow()).into_iter().nth(i)) else { return };
            let start = {
                let s = a.borrow();
                let p = s.settings.eq_for(&line.name).path;
                std::path::Path::new(&p).parent().filter(|d| !d.as_os_str().is_empty()).map(|d| d.to_path_buf())
            };
            let mut dialog = rfd::FileDialog::new().set_title("选择 Equalizer APO 曲线").add_filter("参数 EQ", &["txt", "TXT"]);
            if let Some(dir) = start {
                dialog = dialog.set_directory(dir);
            }
            let Some(path) = dialog.pick_file() else { return };
            let text = path.display().to_string();
            // La curva si controlla prima di salvarla: un file sbagliato non deve arrivare al
            // nodo e restare lì.
            match os_profiles::OutputEqCurve::load(&path) {
                Ok(c) => {
                    let mut s = a.borrow_mut();
                    s.settings.set_eq(&line.name, true, &text);
                    s.error = format!("曲线已加载：{} 段，增益 {:+.2} dB", c.filters.len(), c.gain_db);
                    s.flush();
                    drop(s);
                    a.borrow_mut().send_eq();
                }
                Err(e) => {
                    a.borrow_mut().error = format!("曲线无法使用：{e:#}");
                }
            }
        });
        let f = act.clone();
        let a = app.clone();
        ui.on_clear_eq_file(move |i| {
            let Some(line) = usize::try_from(i).ok().and_then(|i| eq_rows(&a.borrow()).into_iter().nth(i)) else { return };
            f(
                &|s| {
                    s.set_eq(&line.name, false, "");
                    Ok(())
                },
                false,
            );
            a.borrow_mut().send_eq();
        });
    }

    // Avvio automatico: il servizio utente e, se lo si spegne, il ripristino di VSM.
    #[cfg(not(windows))]
    {
        let a = app.clone();
        let weak = ui.as_weak();
        ui.on_set_autostart(move |on| {
            let mut s = a.borrow_mut();
            s.settings.set_autostart(on);
            let settings_path = s.path.clone();
            if let Err(e) = os_profiles::vsm::set_autostart(on) {
                s.error = format!("无法修改自动启动：{e:#}");
            } else if on {
                // Riaccendendolo, VSM torna a cedere il posto: lo si ferma e lo si disattiva.
                os_profiles::vsm::stop_vsm(false);
                let _ = os_profiles::vsm::disable_vsm_autostart(&settings_path, false);
            } else {
                let _ = os_profiles::vsm::restore_vsm_autostart(&settings_path, false);
            }
            s.flush();
            if let Some(ui) = weak.upgrade() {
                refresh(&ui, &s, true);
            }
        });
    }

    // Uscita completa: ferma il servizio (che chiude il nodo) e la finestra.
    {
        let weak = ui.as_weak();
        ui.on_quit_all(move || {
            #[cfg(not(windows))]
            tray::TrayHandle::stop_service();
            if let Some(ui) = weak.upgrade() {
                let _ = ui.hide();
            }
            let _ = slint::quit_event_loop();
        });
    }

    // "启动节点": avvia il servizio fermo. Serve dopo "完全退出": riaprendo la finestra dal menu
    // il nodo deve tornare, e la finestra lo fa già da sola, ma un pulsante lo rende esplicito.
    #[cfg(not(windows))]
    {
        let a = app.clone();
        let weak = ui.as_weak();
        ui.on_start_node(move || {
            let mut s = a.borrow_mut();
            match os_profiles::vsm::start_service() {
                Ok(()) => s.error.clear(),
                Err(e) => s.error = format!("无法启动服务：{e:#}"),
            }
            s.start_attempt = Some(Instant::now());
            if let Some(ui) = weak.upgrade() {
                refresh(&ui, &s, true);
            }
        });
    }
    Ok(ui)
}

/// Le righe della sezione "校准" come le mostra la finestra (per i clic per indice).
#[cfg(not(windows))]
fn eq_rows(app: &App) -> Vec<view::EqLine> {
    let present = app
        .listing
        .as_ref()
        .map(|l| l.devices.iter().filter(|e| e.present).map(|e| os_profiles::Output::new(e.name.as_str(), e.description.as_str())).collect::<Vec<_>>())
        .unwrap_or_default();
    view::eq_lines(&app.settings, &present, app.active_device.as_deref())
}

fn main() -> Result<()> {
    let args = Args::parse()?;
    // Una sola finestra per sessione: il secondo avvio chiede alla prima di mostrarsi ed esce.
    // Senza questo, due avvii dal menu davano due finestre e due icone nella barra di stato
    // (l'oggetto D-Bus dell'icona ha il pid nel nome, quindi non si sovrappongono).
    #[cfg(target_os = "linux")]
    let instance = match single::Instance::acquire(&single::default_path()?) {
        Ok(Some(i)) => Some(i),
        Ok(None) => {
            eprintln!("open-surround è già aperto: ho chiesto alla finestra esistente di mostrarsi");
            return Ok(());
        }
        Err(e) => {
            // Senza il socket (XDG_RUNTIME_DIR assente) la finestra funziona lo stesso: si perde
            // solo la protezione dalle copie.
            eprintln!("istanza unica non attiva: {e:#}");
            None
        }
    };
    let (settings, error) = match Settings::load(&args.settings) {
        Ok(s) => (s, String::new()),
        Err(e) => (Settings::default(), format!("设置无法读取，使用默认值：{e:#}")),
    };
    let mut settings = settings;
    if let Some(k) = args.select {
        settings.select(k);
    }
    let app = Rc::new(RefCell::new(App::new(settings, args.settings.clone(), args.socket.clone(), Throttle::new(GEQ_INTERVAL), error)));
    let status = app.borrow_mut().poll();
    // Su Windows: con delle copie scelte il processo di fondo deve girare (per esempio dopo un
    // riavvio con l'avvio all'accesso tolto a mano).
    #[cfg(windows)]
    {
        let mut a = app.borrow_mut();
        let outputs = a.settings.outputs().clone();
        if !outputs.devices().is_empty() {
            a.copies.apply(&outputs);
        }
    }
    let ui = build(&app)?;
    ui.set_page(args.page);
    ui.set_node_status(status.into());
    refresh(&ui, &app.borrow(), true);

    // Stato del nodo ogni POLL.
    // Stato del nodo ogni POLL.
    let poll = Timer::default();
    {
        let (app, weak) = (app.clone(), ui.as_weak());
        poll.start(TimerMode::Repeated, POLL, move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut a = app.borrow_mut();
            let status = a.poll();
            ui.set_node_status(status.into());
            refresh(&ui, &a, false);
        });
    }

    // Icona nella barra di stato: stato del nodo, interruttore generale, uscita completa.
    #[cfg(target_os = "linux")]
    let tray = wire_tray(&ui, &app, &args);

    // Un secondo avvio ha chiesto di mostrare la finestra: la si tira su.
    #[cfg(target_os = "linux")]
    let single_timer = {
        let timer = Timer::default();
        if let Some(i) = &instance {
            let rx = i.requests();
            let weak = ui.as_weak();
            timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
                for single::Request::Show in rx.try_iter() {
                    if let Some(ui) = weak.upgrade() {
                        // Come per l'icona: una finestra già visibile ma dietro non si porta
                        // davanti con `show()`.
                        let _ = ui.hide();
                        let _ = ui.show();
                        ui.window().set_minimized(false);
                        ui.window().request_redraw();
                    }
                }
            });
        }
        timer
    };    // L'icona rilegge lo stato ogni pochi secondi, così il menu non è mai vecchio.
    #[cfg(target_os = "linux")]
    let tray_timer = {
        let timer = Timer::default();
        if let Some(t) = &tray {
            let t = t.handle.clone();
            timer.start(TimerMode::Repeated, Duration::from_secs(3), move || t.refresh());
        }
        timer
    };

    // Avvio automatico: lo stato vero è quello del servizio, non il file (l'utente può averlo
    // cambiato con systemctl).
    #[cfg(target_os = "linux")]
    {
        ui.set_autostart_here(true);
        let enabled = os_profiles::vsm::autostart_enabled();
        if enabled != app.borrow().settings.autostart() {
            app.borrow_mut().settings.set_autostart(enabled);
        }
        ui.set_autostart(enabled);
        ui.set_autostart_note("启动时自动接管音频；如虚拟环绕声管理器 (VSM) 在运行会先让它退出。".into());
    }

    if let Some(path) = args.snapshot.clone() {
        let weak = ui.as_weak();
        Timer::single_shot(Duration::from_millis(1500), move || {
            if let Some(ui) = weak.upgrade() {
                if let Err(e) = snapshot(&ui, &path) {
                    eprintln!("istantanea: {e:#}");
                }
            }
            let _ = slint::quit_event_loop();
        });
    }

    ui.set_version_text(format!("open-surround {}", os_profiles::version::describe()).into());
    #[cfg(target_os = "linux")]
    let updates = Timer::default();
    #[cfg(target_os = "linux")]
    if let Ok(paths) = os_update::paths::Paths::from_env() {
        let up = Rc::new(RefCell::new(Updater::new(paths)));
        wire_updates(&ui, &up);
        let (up, weak) = (up.clone(), ui.as_weak());
        updates.start(TimerMode::Repeated, Duration::from_millis(150), move || {
            if let Some(ui) = weak.upgrade() {
                handle_messages(&ui, &up);
            }
        });
    }

    // Con l'icona nella barra di stato, chiudere la finestra deve solo nasconderla: `hide()`
    // toglie l'ultimo riferimento che tiene vivo il loop, quindi `run()` lo farebbe finire e
    // l'icona sparirebbe con il processo. `run_event_loop_until_quit` lascia il loop acceso
    // finché non lo si chiede ("完全退出" o la voce dell'icona). Senza icona (Windows, o se non
    // è partita) vale il comportamento di `run()`: chiusa la finestra, il programma esce.
    #[cfg(target_os = "linux")]
    let keep_alive = tray.is_some();
    #[cfg(not(target_os = "linux"))]
    let keep_alive = false;
    if keep_alive {
        ui.show()?;
        slint::run_event_loop_until_quit()?;
        ui.hide()?;
    } else {
        ui.run()?;
    }
    // Le variabili vanno tenute vive fino a qui: i timer si fermano alla distruzione.
    #[cfg(target_os = "linux")]
    {
        drop(tray_timer);
        drop(tray);
        drop(single_timer);
        drop(instance);
    }
    Ok(())
}

/// L'icona nella barra di stato: la avvia e collega i suoi comandi alla finestra.
///
/// Il timer legge il canale dell'icona (che sta nel thread D-Bus) e agisce sulla finestra:
/// mostrarla, cambiare l'interruttore, uscire. L'icona non tocca lo stato dell'app da sola.
#[cfg(target_os = "linux")]
fn wire_tray(ui: &AppWindow, app: &Rc<RefCell<App>>, args: &Args) -> Option<TrayKeep> {
    let handle = Rc::new(tray::start(args.socket.clone(), args.settings.clone())?);
    let timer = Timer::default();
    let (weak, app_t, tray) = (ui.as_weak(), app.clone(), handle.clone());
    timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
        for action in tray.poll() {
            let Some(ui) = weak.upgrade() else { return };
            match action {
                tray::TrayAction::Show => {
                    // `show()` su una finestra già visibile non la porta davanti: se è dietro o
                    // ridotta a icona, il clic sull'icona sembrerebbe non fare niente. Si nasconde
                    // e si rimostra, che il window manager tratta come una mappa nuova (porta la
                    // finestra davanti) e toglie la riduzione a icona.
                    let _ = ui.hide();
                    let _ = ui.show();
                    ui.window().set_minimized(false);
                    ui.window().request_redraw();
                }
                tray::TrayAction::ToggleDolby => {
                    let mut a = app_t.borrow_mut();
                    let on = !a.settings.dolby();
                    a.settings.set_dolby(on);
                    a.flush();
                    refresh(&ui, &a, true);
                }
                tray::TrayAction::Quit => {
                    tray::TrayHandle::stop_service();
                    let _ = ui.hide();
                    let _ = slint::quit_event_loop();
                    return;
                }
            }
        }
    });
    // Il timer si spegne quando muore il suo `Timer`: la finestra lo tiene vivo finché vive.
    Some(TrayKeep { _timer: timer, handle })
}

/// Quello che la finestra tiene vivo per l'icona: il timer che legge i comandi e l'icona.
#[cfg(target_os = "linux")]
struct TrayKeep {
    _timer: Timer,
    handle: Rc<tray::TrayHandle>,
}

/// Preferenze, avviso sul DLL all'avvio e callback degli aggiornamenti.
#[cfg(target_os = "linux")]
fn wire_updates(ui: &AppWindow, up: &Rc<RefCell<Updater>>) {
    ui.set_updates_here(true);
    {
        let mut u = up.borrow_mut();
        ui.set_auto_check(u.prefs.automatico);
        // Nodo installato senza DLL: lo si dice subito (il servizio non può partire).
        if u.installed() {
            let state = u.dll_state();
            if state == os_update::dll::DllState::Mancante {
                show_dll(ui, &u, &state, false);
            }
        }
        if u.due() {
            u.start_check(false);
        }
    }
    let u = up.clone();
    ui.on_set_auto_check(move |on| u.borrow_mut().set_auto(on));
    let (u, weak) = (up.clone(), ui.as_weak());
    ui.on_check_updates(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_update_error(false);
            ui.set_update_message("正在检查更新…".into());
        }
        u.borrow_mut().start_check(true);
    });
    let (u, weak) = (up.clone(), ui.as_weak());
    ui.on_apply_update(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut u = u.borrow_mut();
        // Il DLL si controlla prima di cominciare: mancante blocca, sconosciuto chiede conferma.
        let state = u.dll_state();
        match state {
            os_update::dll::DllState::Verificato { .. } => start_apply(&ui, &mut u, false),
            _ => {
                show_dll(&ui, &u, &state, true);
                ui.set_update_error(true);
                ui.set_update_message(if state == os_update::dll::DllState::Mancante { "更新被阻止：缺少 DLL。" } else { "需要确认：已安装的 DLL 不是已验证版本。" }.into());
            }
        }
    });
    let (u, weak) = (up.clone(), ui.as_weak());
    ui.on_confirm_update(move || {
        if let Some(ui) = weak.upgrade() {
            start_apply(&ui, &mut u.borrow_mut(), true);
        }
    });
    let u = up.clone();
    ui.on_open_release(move || {
        let url = u.borrow().report.as_ref().map_or(os_update::github::RELEASES_PAGE.to_string(), |r| r.pagina.clone());
        update::open_url(&url);
    });
    let u = up.clone();
    ui.on_pick_dll(move || u.borrow_mut().pick_dll());
}

#[cfg(target_os = "linux")]
fn show_dll(ui: &AppWindow, u: &Updater, state: &os_update::dll::DllState, updating: bool) {
    let (level, text, confirm) = update::dll_alert(state, &u.paths.dll(), updating);
    ui.set_dll_level(level);
    ui.set_dll_text(text.into());
    ui.set_dll_confirm(confirm);
}

#[cfg(target_os = "linux")]
fn start_apply(ui: &AppWindow, u: &mut Updater, accept_unknown_dll: bool) {
    ui.set_dll_level(0);
    ui.set_dll_confirm(false);
    ui.set_update_busy(true);
    ui.set_update_error(false);
    ui.set_update_message("正在开始更新…".into());
    u.start_apply(accept_unknown_dll);
}

/// I messaggi dei thread degli aggiornamenti.
#[cfg(target_os = "linux")]
fn handle_messages(ui: &AppWindow, up: &Rc<RefCell<Updater>>) {
    let msgs: Vec<Msg> = up.borrow().rx.try_iter().collect();
    for msg in msgs {
        let mut u = up.borrow_mut();
        match msg {
            Msg::Checked { result: Ok(r), manual } => {
                u.checked();
                match update::banner(&r, u.in_app) {
                    Some(b) => {
                        ui.set_update_banner(true);
                        ui.set_update_title(b.title.into());
                        ui.set_update_notes(b.notes.into());
                        ui.set_update_action(b.action);
                        ui.set_update_message("".into());
                        // L'avviso sul DLL insieme all'aggiornamento che si potrebbe fare
                        // (la conferma per un DLL non verificato si chiede al clic).
                        if b.action == 1 {
                            show_dll(ui, &u, &r.dll, false);
                        }
                    }
                    None if manual => {
                        ui.set_update_banner(false);
                        ui.set_update_error(false);
                        ui.set_update_message(format!("没有更新：{} 已是最新版本。", r.ultima).into());
                    }
                    None => {}
                }
                u.report = Some(r);
            }
            Msg::Checked { result: Err(e), manual } => {
                eprintln!("controllo degli aggiornamenti: {e}");
                if manual {
                    ui.set_update_error(true);
                    ui.set_update_message(format!("检查失败：{e}").into());
                }
            }
            Msg::Progress(line) => ui.set_update_message(update::progress_text(&line).into()),
            Msg::Done { code: 0, .. } => {
                u.busy = false;
                ui.set_update_banner(false);
                ui.set_update_error(false);
                ui.set_update_message("更新已安装：正在重新打开窗口…".into());
                let exe = u.installed_ui();
                Timer::single_shot(Duration::from_millis(1200), move || relaunch(&exe));
            }
            Msg::Done { code, error } => {
                u.busy = false;
                ui.set_update_busy(false);
                ui.set_update_error(true);
                match code {
                    3 => {
                        let st = os_update::dll::DllState::Mancante;
                        show_dll(ui, &u, &st, true);
                        ui.set_update_message("更新被阻止：缺少 DLL。".into());
                    }
                    4 => {
                        let st = u.dll_state();
                        show_dll(ui, &u, &st, true);
                        ui.set_update_message("需要确认：已安装的 DLL 不是已验证版本。".into());
                    }
                    _ => ui.set_update_message(format!("更新失败：{error}").into()),
                }
            }
            Msg::DllPicked(Ok(None)) => {}
            Msg::DllPicked(Ok(Some(state))) => {
                let updating = ui.get_update_banner() && ui.get_update_action() == 1;
                show_dll(ui, &u, &state, updating);
                ui.set_update_error(false);
                let what = match &state {
                    os_update::dll::DllState::Verificato { versione, .. } => format!("{versione}, verificato"),
                    _ => "versione non verificata".into(),
                };
                ui.set_update_message(format!("DLL 已复制到 {}（{what}）。如果服务正在运行：systemctl --user restart open-surround", u.paths.dll().display()).into());
            }
            Msg::DllPicked(Err(e)) => {
                ui.set_update_error(true);
                ui.set_update_message(format!("DLL 未复制：{e}").into());
            }
        }
    }
}

/// Riapre la finestra aggiornata al posto di questa, con gli stessi argomenti.
#[cfg(target_os = "linux")]
fn relaunch(exe: &Path) {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec();
    eprintln!("riapertura di {}: {err}", exe.display());
    let _ = slint::quit_event_loop();
}

/// Immagine della finestra in PPM (P6), senza dipendenze in più: per le prove.
fn snapshot(ui: &AppWindow, path: &Path) -> Result<()> {
    let buf = ui.window().take_snapshot()?;
    let mut out = format!("P6\n{} {}\n255\n", buf.width(), buf.height()).into_bytes();
    for px in buf.as_slice() {
        out.extend_from_slice(&[px.r, px.g, px.b]);
    }
    std::fs::write(path, out).with_context(|| path.display().to_string())?;
    eprintln!("istantanea {}x{} in {}", buf.width(), buf.height(), path.display());
    Ok(())
}

/// La finestra vera con i suoi callback, cliccata dal backend di prova di Slint (senza
/// finestra sullo schermo e senza nodo). Riproduce il difetto della prova a mano del
/// 12/11/2026: un preset o un interruttore cliccato restava selezionato cambiando preset o
/// profilo.
#[cfg(test)]
mod clic {
    use super::*;
    use i_slint_backend_testing::ElementHandle;
    use os_profiles::model::Ieq;
    use os_profiles::Profile;

    fn one(ui: &AppWindow, label: &str) -> ElementHandle {
        // Il testo dentro un pulsante ha la stessa etichetta: contano solo i controlli.
        let found: Vec<_> = ElementHandle::find_by_accessible_label(ui, label)
            .filter(|e| e.accessible_role() != Some(i_slint_backend_testing::AccessibleRole::Text))
            .collect();
        assert_eq!(found.len(), 1, "elementi con etichetta {label:?}");
        found.into_iter().next().unwrap()
    }

    fn checked(ui: &AppWindow, label: &str) -> bool {
        one(ui, label).accessible_checked().unwrap_or_else(|| panic!("{label}: senza stato"))
    }

    fn click(ui: &AppWindow, label: &str) {
        one(ui, label).invoke_accessible_default_action();
    }

    const PRESETS: [&str; 4] = ["细节", "均衡", "温暖", "关闭"];

    fn selected_presets(ui: &AppWindow) -> Vec<&'static str> {
        PRESETS.into_iter().filter(|p| checked(ui, p)).collect()
    }

    #[test]
    fn preset_interruttori_e_slider_seguono_il_profilo() {
        i_slint_backend_testing::init_integration_test_with_mock_time();
        let dir = std::env::temp_dir().join(format!("os-ui-clic-{}", std::process::id()));
        let app = Rc::new(RefCell::new(App::new(Settings::default(), dir.join("settings.json"), dir.join("nessun-nodo.sock"), Throttle::new(GEQ_INTERVAL), String::new())));
        let ui = build(&app).unwrap();
        ui.show().unwrap(); // sul backend di prova: crea gli elementi di `if` e `for`, nessuna finestra
        let select = |k: Kind| ui.invoke_select(view::kind_index(k));

        // Film (default Non attivo): Caldo, poi Dettagliato → un solo preset acceso.
        select(Kind::Film);
        assert_eq!(selected_presets(&ui), ["关闭"]);
        click(&ui, "温暖");
        assert_eq!(selected_presets(&ui), ["温暖"]);
        click(&ui, "细节");
        assert_eq!(selected_presets(&ui), ["细节"]);
        // Musica (default Equilibrato), poi di nuovo Film: ognuno con il suo preset.
        select(Kind::Music);
        assert_eq!(selected_presets(&ui), ["均衡"]);
        select(Kind::Film);
        assert_eq!(selected_presets(&ui), ["细节"]);
        assert_eq!(app.borrow().settings.active(), Profile::Film { ieq: Ieq::Detailed });

        // Gaming: Modalità performance accesa → nessun preset; spenta → i preset, uno solo.
        select(Kind::Gaming);
        assert!(checked(&ui, "性能模式"));
        assert_eq!(selected_presets(&ui), Vec::<&str>::new());
        click(&ui, "性能模式");
        assert!(!app.borrow().settings.performance());
        click(&ui, "温暖");
        assert_eq!(selected_presets(&ui), ["温暖"]);
        click(&ui, "性能模式");
        assert!(checked(&ui, "性能模式") && app.borrow().settings.performance());

        // Person. 1: virtualizzatore spento e slider dei 32 Hz a −145; Person. 2 ha i suoi
        // valori (default), e tornando a Person. 1 si ritrovano quelli di prima.
        select(Kind::Custom1);
        click(&ui, "环绕虚拟器");
        assert!(!checked(&ui, "环绕虚拟器"));
        one(&ui, "32 Hz").set_accessible_value("-145");
        assert_eq!(app.borrow().settings.custom().unwrap().geq[0], -145);
        select(Kind::Custom2);
        assert!(checked(&ui, "环绕虚拟器"), "Person. 2: virtualizzatore del suo profilo");
        assert_eq!(one(&ui, "32 Hz").accessible_value().unwrap().parse::<f32>().unwrap(), 0.0, "Person. 2: slider del suo profilo");
        select(Kind::Custom1);
        assert!(!checked(&ui, "环绕虚拟器"));
        assert_eq!(one(&ui, "32 Hz").accessible_value().unwrap().parse::<f32>().unwrap(), -145.0);
        // "Predefinito" riporta anche lo slider a 0.
        ui.invoke_reset();
        assert!(checked(&ui, "环绕虚拟器"));
        assert_eq!(one(&ui, "32 Hz").accessible_value().unwrap().parse::<f32>().unwrap(), 0.0);

        // Interruttore generale: spento e riacceso, i profili non cambiano.
        assert!(checked(&ui, "Dolby 处理"));
        click(&ui, "Dolby 处理");
        assert!(!checked(&ui, "Dolby 处理") && !app.borrow().settings.dolby());
        assert!(!Settings::load(&dir.join("settings.json")).unwrap().dolby());
        select(Kind::Film);
        assert!(!checked(&ui, "Dolby 处理"), "l'interruttore non dipende dal profilo");
        assert_eq!(selected_presets(&ui), ["细节"]);
        click(&ui, "Dolby 处理");
        assert!(app.borrow().settings.dolby());

        // Tutto è finito nel file, che il nodo legge al riavvio.
        assert_eq!(Settings::load(&dir.join("settings.json")).unwrap(), app.borrow().settings);
        let _ = std::fs::remove_dir_all(&dir);

        #[cfg(not(windows))]
        uscita_caselle_e_sincronia();
        #[cfg(windows)]
        uscita_copie_su_windows();
    }

    /// La sezione "Uscita" su Windows (doc 12.18, W3): le spunte scelgono le copie, il principale
    /// non è fra le righe, niente sincronia. Dispositivi finti al posto di quelli di WASAPI.
    #[cfg(windows)]
    fn uscita_copie_su_windows() {
        use os_mirror::plan::Device;
        let dir = std::env::temp_dir().join(format!("os-ui-clic-copie-{}", std::process::id()));
        let app = Rc::new(RefCell::new(App::new(Settings::default(), dir.join("settings.json"), dir.join("nessun-nodo.sock"), Throttle::new(GEQ_INTERVAL), String::new())));
        {
            let mut a = app.borrow_mut();
            a.copies.present = vec![Device::new("{0.0.0.00000000}.{a}", "Cuffie"), Device::new("{0.0.0.00000000}.{b}", "Uscita ottica"), Device::new("{0.0.0.00000000}.{c}", "Monitor 2")];
            a.copies.main_id = Some("{0.0.0.00000000}.{a}".into());
            a.copies.status = None;
        }
        let ui = build(&app).unwrap();
        ui.show().unwrap();
        assert!(ui.get_outputs_copies());
        assert_eq!(ui.get_outputs_main(), "Principale: Cuffie");
        assert_eq!(ui.get_outputs_summary(), "仅主输出");
        click(&ui, "Uscita: Solo il principale");
        assert_eq!(ui.get_page(), 1);
        assert_eq!(ElementHandle::find_by_accessible_label(&ui, "Cuffie").count(), 0, "il principale non si spunta");
        assert_eq!(ElementHandle::find_by_accessible_label(&ui, "设备间同步").count(), 0, "niente sincronia su Windows");
        click(&ui, "Uscita ottica");
        assert!(checked(&ui, "Uscita ottica") && !checked(&ui, "Monitor 2"));
        assert_eq!(ui.get_outputs_summary(), "+ Uscita ottica");
        let saved = Settings::load(&dir.join("settings.json")).unwrap();
        assert_eq!(saved.outputs().devices()[0].name, "{0.0.0.00000000}.{b}");
        // Il processo di fondo non c'è accanto all'eseguibile delle prove: la riga in fondo lo dice.
        assert!(!ui.get_node_ok());
        click(&ui, "Monitor 2");
        assert_eq!(ui.get_outputs_summary(), "+ 2 dispositivi");
        click(&ui, "Uscita ottica");
        click(&ui, "Monitor 2");
        assert_eq!(ui.get_outputs_summary(), "仅主输出");
        assert!(ui.get_node_ok(), "senza copie va tutto bene");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// La sezione "Uscita" (doc 12.18, L3). Chiamata dal test qui sopra: il backend di prova si
    /// inizializza una volta sola per processo.
    #[cfg(not(windows))]
    fn uscita_caselle_e_sincronia() {
        use os_profiles::outputs::{Choice, Listing, Output};
        let dir = std::env::temp_dir().join(format!("os-ui-clic-uscita-{}", std::process::id()));
        let hdmi = Output::new("alsa_output.pci-0000_01_00.1.hdmi-stereo", "Monitor");
        let spdif = Output::new("alsa_output.pci-0000_00_1f.3.iec958-stereo", "S/PDIF");
        let app = Rc::new(RefCell::new(App::new(Settings::default(), dir.join("settings.json"), dir.join("nessun-nodo.sock"), Throttle::new(GEQ_INTERVAL), String::new())));
        // Come se il nodo avesse risposto a `uscite` con due sink presenti.
        app.borrow_mut().listing = Some(Listing::new(&Choice::default(), &[hdmi.clone(), spdif.clone()]));
        let ui = build(&app).unwrap();
        ui.show().unwrap();
        assert_eq!(ui.get_outputs_summary(), "自动");
        click(&ui, "输出: 自动");
        assert_eq!(ui.get_page(), 1, "la voce Uscita apre la sua pagina");

        // Una casella: quel dispositivo, salvato; la voce a sinistra lo dice.
        click(&ui, "Monitor");
        assert!(checked(&ui, "Monitor") && !checked(&ui, "S/PDIF"));
        assert!(app.borrow().settings.outputs().is_chosen(&hdmi.name));
        assert_eq!(ui.get_outputs_summary(), "Monitor");
        assert!(!ui.get_outputs_combined(), "con un dispositivo la sincronia non vale");
        // Due caselle: combinata, la sincronia si può spegnere ed è salvata.
        click(&ui, "S/PDIF");
        assert!(checked(&ui, "Monitor") && checked(&ui, "S/PDIF"));
        assert!(ui.get_outputs_combined());
        assert_eq!(ui.get_outputs_summary(), "2 个设备同时输出");
        assert!(checked(&ui, "设备间同步"));
        click(&ui, "设备间同步");
        assert!(!app.borrow().settings.outputs().sync());
        let saved = Settings::load(&dir.join("settings.json")).unwrap();
        assert_eq!(saved.outputs().devices().len(), 2);
        assert!(!saved.outputs().sync());
        // Tolta una spunta: di nuovo un dispositivo solo, l'altra casella resta com'era.
        click(&ui, "Monitor");
        assert!(!checked(&ui, "Monitor") && checked(&ui, "S/PDIF"));
        assert_eq!(ui.get_outputs_summary(), "S/PDIF");
        // Un profilo riporta alla sua pagina; la scelta delle uscite non cambia.
        ui.invoke_select(view::kind_index(Kind::Music));
        assert_eq!(app.borrow().settings.outputs().devices().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
