#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod client;
mod demo;
mod os;
mod usb;

use chrono::{DateTime, Local, TimeZone};
use client::{Client, Event, RouteAction, RouteEvent};
use eframe::egui::{self, Align, Color32, Layout, RichText, TextEdit};
use rustbackup_core::config::{Nas, Protocol, Settings};
use rustbackup_core::proto::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const ACCENT: Color32 = Color32::from_rgb(226, 113, 52);
const GOOD: Color32 = Color32::from_rgb(92, 178, 112);
const WARN: Color32 = Color32::from_rgb(222, 165, 60);
const BAD: Color32 = Color32::from_rgb(222, 92, 84);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, job] = &args[..] {
        if flag == "--route" {
            std::process::exit(client::elevated_route(job) as i32);
        }
        if flag == "--request" {
            std::process::exit(client::elevated_request(job) as i32);
        }
    }
    if args.iter().any(|a| a == START_SERVICE) {
        std::process::exit(client::elevated_start() as i32);
    }
    // Many PCs have no usable OpenGL: virtual machines, remote sessions, missing graphics
    // drivers. Direct3D always works there, if necessary on the processor alone. It gets
    // a new process, because the failed attempt may leave the window system half started.
    let direct3d = args.iter().any(|a| a == DIRECT3D);
    let Err(e) = show(args.iter().any(|a| a == "--demo"), direct3d) else { return };
    if cfg!(windows) && !direct3d && !STARTED.load(Ordering::Relaxed) {
        let again =
            std::env::current_exe().and_then(|p| std::process::Command::new(p).args(&args).arg(DIRECT3D).spawn());
        if again.is_ok() {
            return;
        }
    }
    os::show_error(&format!("rustbackup {}\n\n{e}", rustbackup_core::VERSION));
    eprintln!("{e}");
    std::process::exit(1);
}

const DIRECT3D: &str = "--direct3d";
pub const START_SERVICE: &str = "--start-service";
/// The window was created, so a later error is not about the graphics.
static STARTED: AtomicBool = AtomicBool::new(false);

/// Runs the window until it is closed. A panic is returned as an error too: without a
/// console the program would otherwise disappear without a word.
fn show(demo: bool, direct3d: bool) -> Result<(), String> {
    let title = if demo { "rustbackup (demo data)" } else { "rustbackup" };
    let mut viewport =
        egui::ViewportBuilder::default().with_inner_size([980.0, 680.0]).with_min_inner_size([760.0, 520.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
        viewport = viewport.with_icon(icon);
    }
    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    #[cfg(windows)]
    {
        options.renderer = if direct3d { eframe::Renderer::Wgpu } else { eframe::Renderer::Glow };
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(new) = &mut options.wgpu_options.wgpu_setup {
            new.instance_descriptor.backends = wgpu::Backends::DX12;
        }
    }
    #[cfg(not(windows))]
    let _ = direct3d;
    let last = Arc::new(Mutex::new(String::new()));
    let l = last.clone();
    std::panic::set_hook(Box::new(move |i| {
        eprintln!("{i}");
        *l.lock().unwrap_or_else(|e| e.into_inner()) = i.to_string();
    }));
    let run = move || {
        eframe::run_native(
            title,
            options,
            Box::new(move |cc| {
                STARTED.store(true, Ordering::Relaxed);
                Ok(Box::new(App::new(&cc.egui_ctx, demo)))
            }),
        )
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(r) => r.map_err(|e| e.to_string()),
        Err(_) => Err(last.lock().unwrap_or_else(|e| e.into_inner()).clone()),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Overview,
    Backups,
    Usb,
    Settings,
    Log,
}

/// Texts are written next to their use as (English, Greek).
#[derive(Clone, Copy)]
struct Lang(bool);
impl Lang {
    fn t(self, en: &'static str, el: &'static str) -> &'static str {
        if self.0 {
            el
        } else {
            en
        }
    }
}

#[derive(Default)]
struct Form {
    s: Settings,
    use_nas: bool,
    protocol: Protocol,
    host: String,
    port: String,
    host_key: Option<String>,
    any_certificate: bool,
    share: String,
    user: String,
    mac: String,
    nas_password: String,
    repo_password: String,
    repo_password2: String,
    /// Made here, so it is shown and does not have to be typed twice.
    generated: bool,
    /// The user says that the new password is kept outside this PC.
    kept: bool,
    /// Changing the password of existing backups.
    changing: bool,
    /// Where the backups are now, to notice when the user points to another place.
    place: String,
    sources: String,
    excludes: String,
    loaded: bool,
}

impl Form {
    fn load(&mut self, s: Settings) {
        let place = s.repository_url();
        let n = s.nas.clone().unwrap_or_default();
        *self = Self {
            use_nas: s.nas.is_some(),
            place,
            protocol: n.protocol,
            host: n.host,
            port: n.port.map(|p| p.to_string()).unwrap_or_default(),
            host_key: n.host_key,
            any_certificate: n.any_certificate,
            share: n.share,
            user: n.user,
            mac: n.mac.unwrap_or_default(),
            sources: s.sources.join("\n"),
            excludes: s.excludes.join("\n"),
            s,
            loaded: true,
            ..Default::default()
        };
    }
    fn forget_password(&mut self) {
        self.repo_password.clear();
        self.repo_password2.clear();
        (self.generated, self.kept, self.changing) = (false, false, false);
    }
    fn settings(&self) -> Settings {
        let lines = |t: &str| t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
        let text = |t: &str| t.trim().to_string();
        Settings {
            repository: text(&self.s.repository),
            nas: self.use_nas.then(|| Nas {
                protocol: self.protocol,
                // 0 is refused with an explanation
                port: Some(text(&self.port)).filter(|p| !p.is_empty()).map(|p| p.parse().unwrap_or(0)),
                host_key: self.host_key.clone(),
                any_certificate: self.any_certificate,
                host: text(&self.host),
                share: text(&self.share),
                user: text(&self.user),
                mac: Some(text(&self.mac)).filter(|m| !m.is_empty()),
            }),
            sources: lines(&self.sources),
            excludes: lines(&self.excludes),
            ..self.s.clone()
        }
    }
}

struct App {
    client: Client,
    lang: Lang,
    page: Page,
    status: Option<Result<Box<Status>, String>>,
    drives: Vec<Drive>,
    snapshots: Option<Vec<Snapshot>>,
    selected: Option<String>,
    folder: String,
    target: String,
    log: Vec<String>,
    log_kind: JobKind,
    form: Form,
    notice: Option<(Color32, String)>,
    needs_admin: bool,
    awake: bool,
    was_running: bool,
    route_busy: bool,
    /// Settings or a new password are on their way to the service.
    saving: bool,
    usb: usb::Usb,
    /// The user asked for the service to start.
    starting: bool,
}

impl App {
    fn new(ctx: &egui::Context, demo: bool) -> Self {
        ctx.set_theme(egui::Theme::Dark);
        ctx.style_mut(|s| {
            s.spacing.item_spacing = egui::vec2(8.0, 8.0);
            s.spacing.button_padding = egui::vec2(12.0, 6.0);
            s.visuals.selection.bg_fill = Color32::from_rgb(140, 70, 32);
            s.visuals.widgets.noninteractive.fg_stroke.color = Color32::from_gray(208);
            s.visuals.panel_fill = Color32::from_rgb(24, 28, 34);
            for (style, size) in [
                (egui::TextStyle::Body, 14.5),
                (egui::TextStyle::Button, 14.5),
                (egui::TextStyle::Heading, 22.0),
                (egui::TextStyle::Small, 12.0),
            ] {
                s.text_styles.insert(style, egui::FontId::proportional(size));
            }
        });
        let greek = sys_locale::get_locale().is_some_and(|l| l.starts_with("el"));
        let client = Client::new(ctx.clone(), demo);
        client.send(Request::Settings);
        client.send(Request::Drives);
        // Set by a restart as administrator
        let args: Vec<String> = std::env::args().collect();
        let mut usb = usb::Usb::default();
        let page = if usb.resume(&client, &args) {
            Page::Usb
        } else if args.iter().any(|a| a == "--settings") {
            Page::Settings
        } else {
            Page::Overview
        };
        Self {
            client,
            usb,
            lang: Lang(greek),
            page,
            status: None,
            drives: vec![],
            snapshots: None,
            selected: None,
            folder: String::new(),
            target: String::new(),
            log: vec![],
            log_kind: JobKind::Files,
            form: Form::default(),
            notice: None,
            needs_admin: false,
            awake: false,
            was_running: false,
            route_busy: false,
            saving: false,
            starting: false,
        }
    }

    fn events(&mut self) {
        while let Ok(e) = self.client.rx.try_recv() {
            match e {
                Event::Status(s) => {
                    let back = matches!(self.status, Some(Err(_))) && s.is_ok();
                    let running = s.as_ref().is_ok_and(|s| s.job.as_ref().is_some_and(|j| !j.progress.held));
                    let want = s.as_ref().is_ok_and(|s| s.keep_display_on) && running || self.usb.running();
                    if want != self.awake {
                        self.awake = want;
                        os::keep_display_on(want);
                    }
                    if self.was_running && !running {
                        self.client.send(Request::Drives);
                        if self.snapshots.is_some() {
                            self.client.send(Request::Snapshots);
                        }
                    }
                    self.was_running = running;
                    self.status = Some(s);
                    if back {
                        self.notice = None;
                        self.client.send(Request::Settings);
                        self.client.send(Request::Drives);
                    }
                }
                Event::Started(None) => {
                    self.starting = false;
                    self.notice = Some((WARN, declined(self.lang).into()));
                }
                // The next status says whether it runs. A reason was shown if it does not
                Event::Started(Some(_)) => self.starting = false,
                Event::Usb(e) => {
                    if let Some(e) = self.usb.event(e, self.lang) {
                        self.notice = Some((BAD, e));
                    }
                }
                Event::Failed(e) => {
                    self.saving = false;
                    self.notice = Some((BAD, e));
                }
                Event::Declined => {
                    self.saving = false;
                    self.notice = Some((WARN, declined(self.lang).into()));
                }
                Event::Refused => {
                    self.saving = false;
                    self.notice = Some((BAD, self.lang.t("Nothing changed.", "Δεν άλλαξε τίποτα.").into()));
                }
                Event::PasswordSaved(Err(e)) => self.notice = Some((BAD, e)),
                Event::PasswordSaved(Ok(f)) => {
                    let l = self.lang;
                    let (color, t) = if client::on_system_drive(&f) {
                        (WARN, l.t(
                            "Saved, but on this PC. If its disk breaks, the password is lost too. Copy the file somewhere else as well:",
                            "Αποθηκεύτηκε, αλλά σε αυτό το PC. Αν χαλάσει ο δίσκος του, χάνεται και ο κωδικός. Αντέγραψε το αρχείο και κάπου αλλού:",
                        ))
                    } else {
                        (GOOD, l.t("The password is saved in", "Ο κωδικός αποθηκεύτηκε στο"))
                    };
                    self.notice = Some((color, format!("{t} {}", f.display())));
                }
                Event::Route(e) => {
                    self.route_busy = false;
                    let l = self.lang;
                    self.notice = match e {
                        RouteEvent::Nothing => None,
                        RouteEvent::Declined => Some((WARN, declined(l).into())),
                        RouteEvent::Works => {
                            let t = l.t(
                                "It works: your backups open this way.",
                                "Δουλεύει: τα backup σου ανοίγουν από εκεί.",
                            );
                            Some((GOOD, t.into()))
                        }
                        RouteEvent::Removed => Some((GOOD, l.t("Removed.", "Αφαιρέθηκε.").into())),
                        RouteEvent::Refused(e) if e.is_empty() => {
                            Some((BAD, l.t("Nothing changed.", "Δεν άλλαξε τίποτα.").into()))
                        }
                        RouteEvent::Refused(e) => Some((BAD, e)),
                        RouteEvent::TestFailed(e) => {
                            let t = l.t(
                                "The route is loaded, but the test failed.",
                                "Η διαδρομή είναι φορτωμένη, αλλά ο έλεγχος απέτυχε.",
                            );
                            Some((BAD, format!("{t} {e}")))
                        }
                    };
                }
                Event::Reply(r) => match r {
                    Response::Settings(s) => {
                        if s.is_none() && self.page != Page::Usb {
                            self.page = Page::Settings;
                        }
                        self.form.load(s.map(|s| *s).unwrap_or_default());
                    }
                    Response::Drives(d) => self.drives = d,
                    Response::Snapshots(mut s) => {
                        s.sort_by_key(|s| std::cmp::Reverse(s.time));
                        self.snapshots = Some(s);
                    }
                    Response::Log(l) => self.log = l,
                    Response::NeedsAdmin => self.needs_admin = true,
                    Response::Error(e) => {
                        self.saving = false;
                        self.notice = Some((BAD, e));
                    }
                    Response::Ok => {
                        self.notice = Some((GOOD, self.lang.t("Done.", "Έγινε.").into()));
                        self.client.send(Request::Drives);
                        if std::mem::take(&mut self.saving) {
                            if !self.form.changing {
                                // The service may have chosen a folder
                                self.client.send(Request::Settings);
                                self.form.nas_password.clear();
                                if self.form.place.is_empty() {
                                    // Set up for the first time: the button for the first backup is there
                                    self.page = Page::Overview;
                                }
                            }
                            self.form.forget_password();
                            // Until the next status arrives
                            if let Some(Ok(s)) = &mut self.status {
                                s.password_set = true;
                            }
                        }
                    }
                    Response::Status(_) => {}
                },
            }
        }
    }

    fn go(&mut self, p: Page) {
        self.page = p;
        self.notice = None;
        match p {
            Page::Overview => self.client.send(Request::Drives),
            Page::Backups if self.snapshots.is_none() => self.client.send(Request::Snapshots),
            Page::Log => self.client.send(Request::Log { kind: self.log_kind, lines: 500 }),
            _ => {}
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let l = self.lang;
        ui.add_space(14.0);
        ui.label(RichText::new("rustbackup").size(20.0).strong().color(ACCENT));
        ui.add_space(14.0);
        for (p, text) in [
            (Page::Overview, l.t("Overview", "Επισκόπηση")),
            (Page::Backups, l.t("Backups and restore", "Backup και επαναφορά")),
            (Page::Usb, l.t("Restore USB", "USB επαναφοράς")),
            (Page::Settings, l.t("Settings", "Ρυθμίσεις")),
            (Page::Log, l.t("Log", "Ιστορικό")),
        ] {
            if ui.add_sized([ui.available_width(), 34.0], egui::Button::selectable(self.page == p, text)).clicked() {
                self.go(p);
            }
        }
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        if let Some(Ok(s)) = &self.status {
            ui.label(RichText::new(format!("v{}", s.version)).small().weak());
        }
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.lang.0, false, "English");
            ui.selectable_value(&mut self.lang.0, true, "Ελληνικά");
        });
        ui.add_space(8.0);
    }

    /// The panel asks again every second, so this goes away by itself.
    fn no_service(&mut self, ui: &mut egui::Ui, error: &str) {
        let l = self.lang;
        // Windows starts the service about two minutes after its own start, on a slow PC later
        let fresh = os::uptime().is_some_and(|t| t < std::time::Duration::from_secs(6 * 60));
        if fresh || self.starting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(l.t("Starting", "Ξεκινά")).size(18.0).color(ACCENT));
            });
            ui.label(if self.starting {
                l.t("The service is being started.", "Το service ξεκινά τώρα.")
            } else {
                l.t(
                    "Windows has just started, and rustbackup follows a few minutes later. This page changes by itself.",
                    "Τα Windows μόλις άνοιξαν, και το rustbackup ξεκινά λίγα λεπτά μετά. Η σελίδα θα αλλάξει μόνη της.",
                )
            });
        } else {
            ui.label(RichText::new(l.t("The service is not running", "Το service δεν τρέχει")).size(18.0).color(BAD));
            ui.label(l.t("No backups are made until it runs.", "Μέχρι να τρέξει, δεν γίνονται backup."));
            ui.weak(error);
        }
        let b = egui::Button::new(l.t("Start now", "Εκκίνηση τώρα"));
        if ui.add_enabled(!self.starting, b).clicked() {
            self.starting = true;
            self.notice = None;
            self.client.start_service();
        }
    }

    fn overview(&mut self, ui: &mut egui::Ui) {
        let l = self.lang;
        ui.heading(l.t("Overview", "Επισκόπηση"));
        let s = match &self.status {
            Some(Ok(s)) => s.clone(),
            Some(Err(e)) => {
                let e = e.clone();
                card(ui, |ui| self.no_service(ui, &e));
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        card(ui, |ui| self.now(ui, &s));
        ui.columns(2, |c| {
            card(&mut c[0], |ui| {
                ui.strong(l.t("Last completed", "Τελευταία ολοκλήρωση"));
                let mut row = |name: &str, t: Option<DateTime<Local>>| {
                    ui.horizontal(|ui| {
                        ui.label(name);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| match t {
                            Some(t) => ui.label(when(l, t)),
                            None => ui.colored_label(WARN, l.t("never", "ποτέ")),
                        });
                    });
                };
                row(l.t("Files", "Αρχεία"), s.history.files_ok);
                if self.form.s.system_image {
                    row(l.t("Windows and programs", "Windows και προγράμματα"), s.history.image_ok);
                }
                row(l.t("Integrity check", "Έλεγχος ακεραιότητας"), s.history.maintenance_ok);
                if s.history.last_warnings > 0 {
                    let t = l.t("Files that could not be read:", "Αρχεία που δεν διαβάστηκαν:");
                    ui.colored_label(WARN, format!("{t} {}", s.history.last_warnings));
                }
            });
            card(&mut c[1], |ui| {
                ui.strong(l.t("Storage", "Αποθήκευση"));
                match s.nas_online {
                    Some(true) if self.form.s.nas.as_ref().is_some_and(|n| n.protocol != Protocol::Smb) => {
                        drop(ui.colored_label(GOOD, l.t("The NAS answers", "Το NAS απαντά")))
                    }
                    Some(false) if self.form.s.nas.as_ref().is_some_and(|n| n.protocol != Protocol::Smb) => {
                        drop(ui.colored_label(WARN, l.t("The NAS does not answer", "Το NAS δεν απαντά")))
                    }
                    Some(true) => drop(ui.colored_label(GOOD, l.t("NAS on this network", "Το NAS είναι στο δίκτυο"))),
                    Some(false) if s.route.is_some() => {
                        let t = l.t("Away from the NAS, backing up through", "Μακριά από το NAS, backup μέσω");
                        drop(ui.label(format!("{t} {}", s.route.as_deref().unwrap_or_default())))
                    }
                    Some(false) => {
                        drop(ui.colored_label(WARN, l.t("NAS not on this network", "Το NAS δεν είναι στο δίκτυο")))
                    }
                    None => {}
                }
                if let (Some(free), Some(total)) = (s.storage_free, s.storage_total) {
                    usage(ui, l, free, total);
                }
                if s.on_ac_power == Some(false) {
                    let t = l.t(
                        "On battery: Windows may slow the backup.",
                        "Σε μπαταρία: τα Windows ίσως επιβραδύνουν το backup.",
                    );
                    ui.colored_label(WARN, t);
                }
            });
        });
        card(ui, |ui| {
            ui.strong(l.t("Drives of this PC", "Δίσκοι του υπολογιστή"));
            egui::Grid::new("drives").num_columns(4).spacing([24.0, 8.0]).striped(true).show(ui, |ui| {
                for d in &self.drives {
                    ui.label(RichText::new(&d.root).strong());
                    if d.file_system.is_empty() {
                        ui.label(l.t("Windows cannot read it", "Δεν το διαβάζουν τα Windows"));
                        ui.weak("-");
                    } else {
                        ui.label(if d.label.is_empty() {
                            d.file_system.clone()
                        } else {
                            format!("{} ({})", d.label, d.file_system)
                        });
                        ui.label(format!("{} / {}", size(d.total - d.free.min(d.total)), size(d.total)));
                    }
                    if d.file_system.is_empty() && !d.included {
                        ui.colored_label(WARN, l.t("not backed up", "όχι στο backup"));
                    } else if d.included && d.backed_up {
                        ui.colored_label(GOOD, l.t("backed up", "στο backup"));
                    } else if d.included {
                        ui.colored_label(WARN, l.t("chosen, no backup yet", "επιλεγμένος, χωρίς backup ακόμα"));
                    } else {
                        ui.colored_label(WARN, l.t("not backed up as a whole", "όχι ολόκληρος στο backup"));
                    }
                    ui.end_row();
                }
            });
        });
    }

    fn now(&mut self, ui: &mut egui::Ui, s: &Status) {
        let l = self.lang;
        let (color, text) = phase(l, s);
        ui.horizontal(|ui| {
            ui.label(RichText::new(text).size(18.0).strong().color(color));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let busy = s.job.is_some();
                if s.phase == Phase::NeedsSetup {
                    if ui.button(l.t("Set up", "Ρύθμιση")).clicked() {
                        self.go(Page::Settings);
                    }
                } else if s.history.paused {
                    if ui.button(l.t("Resume", "Συνέχεια")).clicked() {
                        self.client.send(Request::Resume);
                    }
                } else if busy {
                    let b = ui.button(l.t("Pause", "Παύση"));
                    if b.on_hover_text(l.t(
                        "It stops here and continues from the same point.",
                        "Σταματά εδώ και συνεχίζει από το ίδιο σημείο.",
                    ))
                    .clicked()
                    {
                        self.client.send(Request::Pause);
                    }
                } else if s.phase == Phase::Ready {
                    let start = RichText::new(l.t("Start the first backup", "Ξεκίνα το πρώτο backup")).strong();
                    if ui.add(egui::Button::new(start).fill(ui.visuals().selection.bg_fill)).clicked() {
                        self.client.send(Request::BackupNow { kind: JobKind::Files });
                    }
                } else {
                    if self.form.s.system_image
                        && ui.button(l.t("Back up Windows now", "Backup Windows τώρα")).clicked()
                    {
                        self.client.send(Request::BackupNow { kind: JobKind::Image });
                    }
                    if ui.button(l.t("Back up files now", "Backup αρχείων τώρα")).clicked() {
                        self.client.send(Request::BackupNow { kind: JobKind::Files });
                    }
                }
            });
        });
        if let Some(j) = &s.job {
            let p = &j.progress;
            // restic first fetches the file list of the last backup, which takes long on a slow connection
            let comparing = !p.held && j.kind == JobKind::Files && s.history.files_ok.is_some() && p.bytes_done == 0;
            let bar = match p.percent {
                _ if comparing => egui::ProgressBar::new(0.0)
                    .animate(true)
                    .text(l.t("Comparing with the last backup", "Συγκρίνει με το προηγούμενο backup")),
                Some(v) if p.estimated => {
                    egui::ProgressBar::new(v as f32 / 100.0).text(format!("{} {v:.0}%", l.t("about", "περίπου")))
                }
                Some(v) => egui::ProgressBar::new(v as f32 / 100.0).text(format!("{v:.1}%")),
                None => egui::ProgressBar::new(0.0).animate(true),
            };
            ui.add(bar.desired_height(22.0).fill(ACCENT));
            egui::Grid::new("job").num_columns(4).spacing([18.0, 6.0]).show(ui, |ui| {
                let mut cell = |k: &str, v: String| {
                    ui.weak(k);
                    ui.label(v);
                };
                if p.bytes_total > 0 {
                    let name = match j.kind {
                        JobKind::Files => l.t("Checked", "Ελέγχθηκαν"),
                        _ => l.t("Data", "Δεδομένα"),
                    };
                    cell(name, format!("{} / {}", size(p.bytes_done), size(p.bytes_total)));
                    if j.kind != JobKind::Image {
                        cell(l.t("Files", "Αρχεία"), format!("{} / {}", count(p.files_done), count(p.files_total)));
                    }
                    ui.end_row();
                }
                let mut cell = |k: &str, v: String| {
                    ui.weak(k);
                    ui.label(v);
                };
                cell(l.t("Speed", "Ταχύτητα"), format!("{}/s", size(p.bytes_per_second as u64)));
                cell(l.t("Time left", "Απομένουν"), p.eta_seconds.map_or("-".into(), |s| duration(l, s)));
                ui.end_row();
                let mut cell = |k: &str, v: String| {
                    ui.weak(k);
                    ui.label(v);
                };
                cell(l.t("Started", "Έναρξη"), when(l, j.started));
                cell(l.t("Errors", "Σφάλματα"), p.errors.to_string());
                ui.end_row();
                if let Some(r) = p.io_read {
                    ui.weak(l.t("Read", "Ανάγνωση"))
                        .on_hover_text(l.t("From the disk and from the NAS.", "Από τον δίσκο και από το NAS."));
                    ui.label(format!("{} ({}/s)", size(r), size(p.io_read_per_second as u64)));
                    if let Some(d) = p.disk_priority {
                        ui.weak(l.t("Disk priority", "Προτεραιότητα δίσκου"));
                        let normal = d >= 2;
                        ui.colored_label(
                            if normal { GOOD } else { WARN },
                            if normal { l.t("normal", "κανονική") } else { l.t("low", "χαμηλή") },
                        );
                    }
                    ui.end_row();
                }
            });
            if p.held {
                ui.weak(l.t(
                    "Resume continues from this point. After a shutdown, a change of network or 8 hours, files are checked again from the start, but what is already stored is not sent again.",
                    "Η Συνέχεια προχωρά από αυτό το σημείο. Μετά από τερματισμό, αλλαγή δικτύου ή 8 ώρες, ο έλεγχος των αρχείων γίνεται ξανά από την αρχή, αλλά όσα έχουν αποθηκευτεί δεν ξαναστέλνονται.",
                ));
            } else if comparing {
                ui.weak(l.t(
                    "It is not starting over. It fetches the list of files that are already stored, which can take long away from home.",
                    "Δεν ξαναρχίζει από την αρχή. Φέρνει τη λίστα με όσα έχουν ήδη αποθηκευτεί, και εκτός σπιτιού αυτό μπορεί να αργήσει.",
                ));
            } else if j.kind == JobKind::Files {
                ui.weak(l.t(
                    "Only what is not stored yet is sent. The total grows while files are being counted.",
                    "Στέλνει μόνο όσα δεν έχουν αποθηκευτεί. Το σύνολο μεγαλώνει όσο μετράει τα αρχεία.",
                ));
            }
            if j.kind == JobKind::Image {
                ui.weak(if p.bytes_done == 0 {
                    l.t(
                        "Step 1 of 2: reading Windows and the programs once. Nothing is sent yet.",
                        "Βήμα 1 από 2: διαβάζει μία φορά τα Windows και τα προγράμματα. Δεν στέλνει ακόμα τίποτα.",
                    )
                } else {
                    l.t(
                        "Step 2 of 2: reading them again and sending what is not stored yet. Thousands of small files make it slow at times.",
                        "Βήμα 2 από 2: τα ξαναδιαβάζει και στέλνει όσα δεν έχουν αποθηκευτεί. Τα χιλιάδες μικρά αρχεία το κάνουν κατά διαστήματα αργό.",
                    )
                });
            }
            if p.idle_seconds >= 300 {
                let t = l.t("No progress for", "Καμία πρόοδος εδώ και");
                ui.colored_label(BAD, format!("{t} {}", duration(l, p.idle_seconds)));
            }
            for f in p.current.iter().take(2) {
                ui.add(egui::Label::new(RichText::new(f).small().weak()).truncate());
            }
        } else if let (Phase::Idle, Some(t)) = (s.phase, s.next_run) {
            ui.weak(format!("{} {}", l.t("Next backup:", "Επόμενο backup:"), when(l, t)));
        } else if s.phase == Phase::Idle && s.history.files_ok.is_some() {
            ui.weak(l.t(
                "The next backup starts when you press the button.",
                "Το επόμενο backup ξεκινά όταν πατήσεις το κουμπί.",
            ));
        } else if s.phase == Phase::Ready {
            let place = l.t("The backups will go to the folder", "Τα backup θα μπουν στον φάκελο");
            ui.label(format!("{place} {}", self.form.s.repository));
            ui.weak(l.t("Nothing runs until you press the button.", "Δεν ξεκινά τίποτα μέχρι να πατήσεις το κουμπί."));
        }
        if let Some(e) = &s.history.last_error {
            ui.colored_label(BAD, format!("{} {e}", l.t("Last error:", "Τελευταίο σφάλμα:")));
        }
    }

    fn backups(&mut self, ui: &mut egui::Ui) {
        let l = self.lang;
        ui.horizontal(|ui| {
            ui.heading(l.t("Backups and restore", "Backup και επαναφορά"));
            if ui.button(l.t("Refresh", "Ανανέωση")).clicked() {
                self.client.send(Request::Snapshots);
            }
        });
        let Some(list) = &self.snapshots else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(l.t("Reading the list from the repository", "Ανάγνωση της λίστας από το repository"));
            });
            return;
        };
        card(ui, |ui| {
            if list.is_empty() {
                ui.label(l.t("No completed backup yet.", "Κανένα ολοκληρωμένο backup ακόμα."));
            }
            egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
                egui::Grid::new("snaps").num_columns(5).spacing([22.0, 6.0]).striped(true).show(ui, |ui| {
                    for h in [
                        l.t("Date", "Ημερομηνία"),
                        l.t("Content", "Περιεχόμενο"),
                        l.t("Size", "Μέγεθος"),
                        l.t("New data", "Νέα δεδομένα"),
                        l.t("Computer", "Υπολογιστής"),
                    ] {
                        ui.weak(h);
                    }
                    ui.end_row();
                    for s in list {
                        let image = s.tags.iter().any(|t| t == "system");
                        let on = self.selected.as_ref() == Some(&s.id);
                        let date = s.time.with_timezone(&Local).format("%d/%m/%Y %H:%M").to_string();
                        if ui.add_enabled(!image, egui::Button::selectable(on, date)).clicked() {
                            self.selected = Some(s.id.clone());
                        }
                        ui.label(if image {
                            l.t("Windows and programs", "Windows και προγράμματα").into()
                        } else {
                            s.paths.join("  ")
                        });
                        let sum = s.summary.clone().unwrap_or_default();
                        ui.label(size(sum.total_bytes_processed));
                        ui.label(size(sum.data_added));
                        ui.label(&s.hostname);
                        ui.end_row();
                    }
                });
            });
        });
        card(ui, |ui| {
            ui.strong(l.t("Restore a folder", "Επαναφορά φακέλου"));
            ui.weak(l.t(
                "Choose a backup above. Files go to a new or empty folder, never over existing ones.",
                "Διάλεξε backup από πάνω. Τα αρχεία πάνε σε νέο ή άδειο φάκελο, ποτέ πάνω σε υπάρχοντα.",
            ));
            field(
                ui,
                l.t("Folder to restore", "Φάκελος προς επαναφορά"),
                &mut self.folder,
                r"C:\Users\name\Documents",
                false,
            );
            field(ui, l.t("Restore into", "Επαναφορά στο"), &mut self.target, r"C:\Restore", false);
            let ready = self.selected.is_some() && !self.folder.trim().is_empty() && !self.target.trim().is_empty();
            if ui.add_enabled(ready, egui::Button::new(l.t("Restore", "Επαναφορά"))).clicked() {
                self.client.send(Request::Restore {
                    snapshot: self.selected.clone().unwrap_or_default(),
                    folder: self.folder.trim().into(),
                    target: self.target.trim().into(),
                });
            }
        });
    }

    fn usb(&mut self, ui: &mut egui::Ui) {
        let l = self.lang;
        if !self.usb.page(ui, l, &self.client, self.form.s.system_image) {
            self.notice = Some((WARN, declined(l).into()));
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        let l = self.lang;
        ui.heading(l.t("Settings", "Ρυθμίσεις"));
        if !self.form.loaded {
            ui.spinner();
            return;
        }
        let keep = l.t("unchanged when empty", "κενό = δεν αλλάζει");
        let (route, password_set) = match &self.status {
            Some(Ok(s)) => (s.route.clone(), s.password_set),
            _ => (None, true),
        };
        let mut password = None;
        let (busy, mut action) = (self.route_busy, None);
        let f = &mut self.form;
        card(ui, |ui| {
            ui.strong(l.t("Where backups are stored", "Πού αποθηκεύονται"));
            ui.checkbox(&mut f.use_nas, l.t("On a NAS or another server", "Σε NAS ή άλλον server"));
            if f.use_nas {
                protocol_part(ui, l, f);
                let p = f.protocol;
                field(ui, l.t("NAS address", "Διεύθυνση NAS"), &mut f.host, "192.0.2.10", false);
                if !p.is_folder() {
                    field(ui, l.t("Port", "Θύρα (port)"), &mut f.port, &p.port().to_string(), false);
                }
                match p {
                    Protocol::Smb => field(ui, "Share", &mut f.share, "Backup", false),
                    Protocol::Nfs => field(ui, "NFS export", &mut f.share, "/share/Backup", false),
                    _ => {
                        let hint = l.t("empty: where the login leads", "κενό: εκεί που οδηγεί η σύνδεση");
                        field(ui, l.t("Folder on the NAS", "Φάκελος στο NAS"), &mut f.share, hint, false)
                    }
                }
                if p.has_login() {
                    field(ui, l.t("User", "Χρήστης"), &mut f.user, "backup", false);
                    field(ui, l.t("NAS password", "Κωδικός NAS"), &mut f.nas_password, keep, true);
                }
                field(
                    ui,
                    l.t("Hardware address (MAC)", "Διεύθυνση MAC"),
                    &mut f.mac,
                    l.t("optional", "προαιρετικό"),
                    false,
                );
            }
            let name = if f.use_nas {
                l.t("Folder of this PC in there", "Φάκελος αυτού του PC εκεί μέσα")
            } else {
                l.t("Folder", "Φάκελος")
            };
            let hint = if f.use_nas {
                l.t("automatic: the name of this PC", "αυτόματα: το όνομα αυτού του PC")
            } else {
                r"E:\Backup"
            };
            field(ui, name, &mut f.s.repository, hint, false);
            password = password_part(ui, l, f, password_set, self.saving);
        });
        if f.use_nas && f.protocol == Protocol::Smb && f.s.nas.is_some() {
            card(ui, |ui| {
                ui.strong(l.t("Away from the NAS (advanced)", "Μακριά από το NAS (για προχωρημένους)"));
                match &route {
                    Some(name) => {
                        let t = l.t("Loaded:", "Φορτωμένη διαδρομή:");
                        ui.colored_label(GOOD, format!("{t} {name}"));
                        ui.weak(l.t(
                            "Used only when the NAS is not on this network.",
                            "Χρησιμοποιείται μόνο όταν το NAS δεν είναι στο ίδιο δίκτυο.",
                        ));
                    }
                    None => {
                        ui.weak(l.t(
                            "Load a JSON file with another way to the same NAS, for example through Tailscale.",
                            "Φόρτωσε ένα αρχείο JSON με άλλη διαδρομή προς το ίδιο NAS, για παράδειγμα μέσω Tailscale.",
                        ));
                    }
                }
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!busy, |ui| {
                        if ui.button("Import JSON...").clicked() {
                            action = Some(RouteAction::Import);
                        }
                        if route.is_some() {
                            if ui.button(l.t("Test", "Έλεγχος")).clicked() {
                                action = Some(RouteAction::Test);
                            }
                            if ui.button(l.t("Remove", "Αφαίρεση")).clicked() {
                                action = Some(RouteAction::Remove);
                            }
                        }
                    });
                    if busy {
                        ui.spinner();
                    }
                });
            });
        }
        card(ui, |ui| {
            ui.strong(l.t("What is backed up", "Τι μπαίνει στο backup"));
            ui.columns(2, |c| {
                c[0].label(l.t("Drives and folders, one per line", "Δίσκοι και φάκελοι, ένας ανά γραμμή"));
                c[0].add(
                    TextEdit::multiline(&mut f.sources).desired_rows(6).desired_width(f32::INFINITY).code_editor(),
                );
                c[1].label(l.t("Exclusions (restic syntax)", "Εξαιρέσεις (σύνταξη restic)"));
                egui::ScrollArea::vertical().id_salt("ex").max_height(130.0).show(&mut c[1], |ui| {
                    ui.add(
                        TextEdit::multiline(&mut f.excludes).desired_rows(6).desired_width(f32::INFINITY).code_editor(),
                    );
                });
            });
            ui.checkbox(
                &mut f.s.system_image,
                l.t(
                    "Also Windows and the programs (system image)",
                    "Και τα Windows με τα προγράμματα (εικόνα συστήματος)",
                ),
            );
        });
        card(ui, |ui| {
            ui.strong(l.t("When", "Πότε"));
            ui.radio_value(
                &mut f.s.automatic,
                true,
                l.t("Automatically, after you start the first one", "Αυτόματα, αφού ξεκινήσεις εσύ το πρώτο"),
            );
            ui.radio_value(&mut f.s.automatic, false, l.t("Only when I press the button", "Μόνο όταν πατάω το κουμπί"));
            let mut number = |text: &str, v: &mut u32, min| {
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(v).range(min..=1000));
                    ui.label(text);
                });
            };
            if f.s.automatic {
                number(
                    l.t("hours between file backups", "ώρες ανάμεσα στα backup αρχείων"),
                    &mut f.s.interval_hours,
                    1,
                );
            }
            if f.s.automatic && f.s.system_image {
                number(
                    l.t("days between system images", "μέρες ανάμεσα στις εικόνες συστήματος"),
                    &mut f.s.system_image_days,
                    1,
                );
            }
            number(l.t("daily backups to keep", "ημερήσια backup που κρατάμε"), &mut f.s.retention.daily, 0);
            number(l.t("weekly backups to keep", "εβδομαδιαία backup που κρατάμε"), &mut f.s.retention.weekly, 0);
            number(l.t("monthly backups to keep", "μηνιαία backup που κρατάμε"), &mut f.s.retention.monthly, 0);
            ui.checkbox(
                &mut f.s.keep_awake,
                l.t("Ask Windows not to sleep during a backup", "Να μην κοιμάται ο υπολογιστής στο backup"),
            );
            ui.checkbox(
                &mut f.s.keep_display_on,
                l.t(
                    "Keep the display on during a backup, while this window is open",
                    "Να μένει αναμμένη η οθόνη στο backup, όσο είναι ανοιχτό αυτό το παράθυρο",
                ),
            );
        });
        let save = egui::Button::new(RichText::new(l.t("Save", "Αποθήκευση")).strong()).min_size([140.0, 34.0].into());
        // A password that is being changed has its own button
        if ui.add_enabled(!self.saving && !f.changing, save).clicked() {
            if let Some(problem) = password_problem(l, f) {
                self.notice = Some((BAD, problem.into()));
            } else {
                self.saving = true;
                self.notice = None;
                let some = |t: &str| (!t.is_empty()).then(|| t.to_string());
                self.client.send(Request::Configure {
                    settings: Box::new(f.settings()),
                    nas_password: some(&f.nas_password),
                    repository_password: some(&f.repo_password),
                });
            }
        }
        match password {
            Some(PasswordAction::Generate) => match client::random_password() {
                Ok(p) => {
                    f.repo_password2 = p.clone();
                    f.repo_password = p;
                    (f.generated, f.kept) = (true, false);
                    self.notice = None;
                }
                Err(e) => self.notice = Some((BAD, e)),
            },
            Some(PasswordAction::ToFile) => {
                let title = l.t("Save the encryption password", "Αποθήκευση του κωδικού κρυπτογράφησης");
                let head = l.t(
                    "rustbackup encryption password. Without it the backups cannot be opened.",
                    "Κωδικός κρυπτογράφησης του rustbackup. Χωρίς αυτόν τα backup δεν ανοίγουν.",
                );
                let (pc, day) = (rustbackup_core::restore_kit::computer_name(), Local::now().format("%Y-%m-%d"));
                // The mark at the start makes every Windows editor read Greek letters
                let text = format!("\u{feff}{head}\r\n\r\nPC: {pc}\r\n{day}\r\n\r\n{}\r\n", f.repo_password);
                self.client.save_password(title, text);
            }
            Some(PasswordAction::Change) => match password_problem(l, f) {
                Some(problem) => self.notice = Some((BAD, problem.into())),
                None => {
                    self.saving = true;
                    self.notice = None;
                    self.client.send(Request::ChangePassword { new: f.repo_password.clone() });
                }
            },
            None => {}
        }
        if let Some(a) = action {
            self.route_busy = true;
            self.notice = None;
            self.client.route(a, l.t("Choose the JSON file", "Διάλεξε το αρχείο JSON"));
        }
    }

    fn log_page(&mut self, ui: &mut egui::Ui) {
        let l = self.lang;
        ui.heading(l.t("Log", "Ιστορικό"));
        ui.horizontal(|ui| {
            let before = self.log_kind;
            for (k, t) in [
                (JobKind::Files, l.t("Files", "Αρχεία")),
                (JobKind::Image, l.t("Windows and programs", "Windows και προγράμματα")),
                (JobKind::Maintenance, l.t("Maintenance", "Συντήρηση")),
                (JobKind::Restore, l.t("Restore", "Επαναφορά")),
            ] {
                ui.selectable_value(&mut self.log_kind, k, t);
            }
            if ui.button(l.t("Refresh", "Ανανέωση")).clicked() || before != self.log_kind {
                self.log.clear();
                self.client.send(Request::Log { kind: self.log_kind, lines: 500 });
            }
        });
        card(ui, |ui| {
            egui::ScrollArea::both().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
                if self.log.is_empty() {
                    ui.weak(l.t("Nothing yet.", "Τίποτα ακόμα."));
                }
                for line in &self.log {
                    let color = if line.contains("ERROR") || line.contains("FAILED") {
                        BAD
                    } else if line.contains("WARNING") {
                        WARN
                    } else {
                        ui.visuals().text_color()
                    };
                    ui.add(egui::Label::new(RichText::new(line).monospace().size(12.5).color(color)).extend());
                }
            });
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.events();
        if self.usb.running() && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.page = Page::Usb;
            let t = self.lang.t(
                "Wait until this ends, and then close the window.",
                "Περίμενε να τελειώσει και μετά κλείσε το παράθυρο.",
            );
            self.notice = Some((WARN, t.into()));
        }
        egui::SidePanel::left("nav").exact_width(190.0).resizable(false).show(ctx, |ui| {
            egui::TopBottomPanel::bottom("foot").show_separator_line(false).show_inside(ui, |ui| self.footer(ui));
            self.sidebar(ui);
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(6.0);
            if self.needs_admin {
                card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            WARN,
                            self.lang.t("This needs administrator rights.", "Αυτό θέλει δικαιώματα διαχειριστή."),
                        );
                        if ui.button(self.lang.t("Restart as administrator", "Επανεκκίνηση ως διαχειριστής")).clicked()
                            && os::restart_as_admin(if self.page == Page::Settings { "--settings" } else { "" })
                        {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });
                });
            }
            // Without the service every question fails, and its page already says so
            let known = matches!(&self.status, Some(Err(e)) if self.notice.as_ref().is_some_and(|n| n.1 == *e));
            if let Some((c, t)) = self.notice.as_ref().filter(|_| !known || self.page != Page::Overview) {
                ui.colored_label(*c, t);
            }
            if self.page == Page::Log {
                self.log_page(ui);
                return;
            }
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.page {
                Page::Overview => self.overview(ui),
                Page::Backups => self.backups(ui),
                Page::Usb => self.usb(ui),
                Page::Settings => self.settings(ui),
                Page::Log => {}
            });
        });
    }
}

// ---------- pieces ----------

fn declined(l: Lang) -> &'static str {
    l.t("Nothing changed: Windows did not get your permission.", "Δεν άλλαξε τίποτα: δεν δόθηκε άδεια στα Windows.")
}

#[derive(Clone, Copy)]
enum PasswordAction {
    Generate,
    ToFile,
    Change,
}

/// Why the encryption password cannot be used as it is typed.
fn password_problem(l: Lang, f: &Form) -> Option<&'static str> {
    if f.repo_password != f.repo_password2 {
        Some(l.t("The two encryption passwords are different.", "Οι δύο κωδικοί κρυπτογράφησης διαφέρουν."))
    } else if !f.repo_password.is_empty() && !f.kept {
        Some(l.t(
            "Keep the encryption password outside this PC first, and tick the box below it.",
            "Φύλαξε πρώτα τον κωδικό κρυπτογράφησης έξω από αυτό το PC και τσέκαρε το κουτί κάτω από αυτόν.",
        ))
    } else {
        None
    }
}

/// The encryption password: locked once it is set, because a wrong one would stop the backups.
fn password_part(ui: &mut egui::Ui, l: Lang, f: &mut Form, set: bool, saving: bool) -> Option<PasswordAction> {
    let name = l.t("Encryption password", "Κωδικός κρυπτογράφησης");
    let moved = f.settings().repository_url() != f.place;
    if set && !moved && !f.changing {
        // Also what was typed for another folder, before the user went back to this one
        f.forget_password();
        ui.horizontal(|ui| {
            label(ui, name);
            ui.colored_label(GOOD, l.t("Set and locked", "Ορισμένος και κλειδωμένος"));
            if ui.button(l.t("Change password...", "Αλλαγή κωδικού...")).clicked() {
                f.changing = true;
            }
        });
        return None;
    }
    let mut action = None;
    if f.changing {
        ui.separator();
        ui.colored_label(
            WARN,
            l.t(
                "Your existing backups stay, and from now on they open only with the new password.",
                "Τα backup που έχεις μένουν, και από εδώ και πέρα ανοίγουν μόνο με τον νέο κωδικό.",
            ),
        );
    }
    let title = if f.changing {
        l.t("New encryption password", "Νέος κωδικός κρυπτογράφησης")
    } else {
        name
    };
    if f.generated {
        ui.horizontal(|ui| {
            label(ui, title);
            ui.label(RichText::new(&f.repo_password).monospace().size(16.0).strong());
        });
    } else {
        let hint = if set && !f.changing {
            l.t("empty = the same as now", "κενό = ο ίδιος με τώρα")
        } else {
            ""
        };
        field(ui, title, &mut f.repo_password, hint, true);
        if !f.repo_password.is_empty() {
            field(ui, l.t("The same again", "Ξανά ο ίδιος"), &mut f.repo_password2, "", true);
        }
    }
    ui.horizontal_wrapped(|ui| {
        let create = if f.generated {
            l.t("Another one", "Φτιάξε άλλον")
        } else {
            l.t("Create a random one", "Φτιάξε τυχαίο κωδικό")
        };
        if ui.button(create).clicked() {
            action = Some(PasswordAction::Generate);
        }
        if f.generated {
            if ui.button(l.t("Copy", "Αντιγραφή")).clicked() {
                ui.ctx().copy_text(f.repo_password.clone());
            }
            if ui.button(l.t("Save to a file...", "Αποθήκευση σε αρχείο...")).clicked() {
                action = Some(PasswordAction::ToFile);
            }
            if ui.button(l.t("Type my own", "Θα γράψω δικό μου")).clicked() {
                let changing = f.changing;
                f.forget_password();
                f.changing = changing;
            }
        }
    });
    if !f.repo_password.is_empty() {
        ui.colored_label(WARN, l.t(
            "If this password is lost, the backups can never be opened. Keep it on paper, on a USB stick or on your phone.",
            "Αν χαθεί αυτός ο κωδικός, τα backup δεν ανοίγουν ποτέ. Φύλαξέ τον σε χαρτί, σε USB ή στο κινητό σου.",
        ));
        if set && moved {
            ui.colored_label(
                WARN,
                l.t(
                    "Backups in the previous folder still need the previous password.",
                    "Τα backup στον προηγούμενο φάκελο θέλουν ακόμα τον προηγούμενο κωδικό.",
                ),
            );
        }
        ui.checkbox(
            &mut f.kept,
            l.t("I have kept this password outside this PC", "Έχω φυλάξει αυτόν τον κωδικό έξω από αυτό το PC"),
        );
    }
    if f.changing {
        ui.horizontal(|ui| {
            let ready = f.kept && !f.repo_password.is_empty() && !saving;
            let change = egui::Button::new(l.t("Change the password", "Άλλαξε τον κωδικό"));
            if ui.add_enabled(ready, change).clicked() {
                action = Some(PasswordAction::Change);
            }
            if ui.add_enabled(!saving, egui::Button::new(l.t("Cancel", "Άκυρο"))).clicked() {
                f.forget_password();
            }
            if saving {
                ui.spinner();
            }
        });
        ui.separator();
    }
    action
}

fn card(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().fill(Color32::from_rgb(33, 38, 46)).corner_radius(8.0).inner_margin(14.0).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        content(ui);
    });
}

fn label(ui: &mut egui::Ui, name: &str) {
    ui.allocate_ui_with_layout([230.0, 24.0].into(), Layout::left_to_right(Align::Center), |ui| {
        ui.set_min_width(230.0);
        ui.label(name);
    });
}

fn protocol_name(l: Lang, p: Protocol) -> &'static str {
    match p {
        Protocol::Smb => "Samba / Windows share (SMB)",
        Protocol::Sftp => "SFTP (SSH)",
        Protocol::Ftps => l.t("FTPS (encrypted FTP)", "FTPS (κρυπτογραφημένο FTP)"),
        Protocol::Ftp => l.t("FTP (not encrypted)", "FTP (χωρίς κρυπτογράφηση)"),
        Protocol::Webdavs => "WebDAV (HTTPS)",
        Protocol::Webdav => l.t("WebDAV (HTTP, not encrypted)", "WebDAV (HTTP, χωρίς κρυπτογράφηση)"),
        Protocol::Nfs => "NFS",
    }
}

/// The protocol, and what the user should know about the chosen one.
fn protocol_part(ui: &mut egui::Ui, l: Lang, f: &mut Form) {
    let before = f.protocol;
    ui.horizontal(|ui| {
        label(ui, l.t("Protocol", "Πρωτόκολλο"));
        egui::ComboBox::from_id_salt("protocol")
            .width(348.0)
            .height(320.0)
            .selected_text(protocol_name(l, f.protocol))
            .show_ui(ui, |ui| {
                for p in Protocol::ALL {
                    ui.selectable_value(&mut f.protocol, p, protocol_name(l, p));
                }
            });
    });
    if f.protocol != before {
        f.port.clear();
        f.any_certificate = false;
    }
    match f.protocol {
        Protocol::Ftp | Protocol::Webdav => {
            ui.colored_label(
                WARN,
                l.t(
                    "The NAS password travels unencrypted, so others on the network can read it. The backups \
                     themselves stay encrypted. SFTP is safer, if the NAS has it.",
                    "Ο κωδικός του NAS ταξιδεύει χωρίς κρυπτογράφηση, άρα μπορεί να τον διαβάσει κάποιος στο δίκτυο. \
                     Τα ίδια τα backup μένουν κρυπτογραφημένα. Το SFTP είναι πιο ασφαλές, αν το έχει το NAS.",
                ),
            );
        }
        Protocol::Ftps | Protocol::Webdavs => {
            ui.checkbox(
                &mut f.any_certificate,
                l.t(
                    "Accept the certificate that my NAS made itself",
                    "Δέξου το πιστοποιητικό που έφτιαξε το ίδιο το NAS",
                ),
            );
        }
        Protocol::Sftp if f.host_key.is_some() => {
            ui.horizontal(|ui| {
                ui.weak(l.t(
                    "The password is sent only to the server that you saved.",
                    "Ο κωδικός στέλνεται μόνο στον server που αποθήκευσες.",
                ));
                if ui.button(l.t("Trust a new server", "Εμπιστοσύνη σε νέο server")).clicked() {
                    f.host_key = None;
                }
            });
        }
        Protocol::Sftp => {
            ui.weak(l.t(
                "Save remembers this server. Later the password is sent only to the same one.",
                "Η αποθήκευση θυμάται αυτόν τον server. Μετά ο κωδικός στέλνεται μόνο στον ίδιο.",
            ));
        }
        Protocol::Nfs => {
            ui.weak(l.t(
                "NFS has no password: the NAS decides which PCs may write. Save also turns on the NFS client of \
                 Windows, which Windows Home does not have.",
                "Το NFS δεν έχει κωδικό: το NAS ορίζει ποια PC γράφουν. Η αποθήκευση ενεργοποιεί και το NFS των \
                 Windows, που δεν υπάρχει στα Windows Home.",
            ));
        }
        Protocol::Smb => {}
    }
}

fn field(ui: &mut egui::Ui, name: &str, value: &mut String, hint: &str, secret: bool) {
    ui.horizontal(|ui| {
        label(ui, name);
        ui.add(TextEdit::singleline(value).hint_text(hint).password(secret).desired_width(340.0));
    });
}

fn usage(ui: &mut egui::Ui, l: Lang, free: u64, total: u64) {
    let used = total.saturating_sub(free) as f32 / total.max(1) as f32;
    ui.add(egui::ProgressBar::new(used).desired_height(10.0).fill(if used > 0.9 { BAD } else { GOOD }));
    ui.label(format!("{} {} {}", size(free), l.t("free of", "ελεύθερα από"), size(total)));
}

fn phase(l: Lang, s: &Status) -> (Color32, &'static str) {
    match s.phase {
        Phase::NeedsSetup => (WARN, l.t("Not set up yet", "Δεν έχει ρυθμιστεί ακόμα")),
        Phase::Idle if s.history.last_error.is_some() => (WARN, l.t("Will try again soon", "Θα ξαναδοκιμάσει σύντομα")),
        Phase::Ready => (GOOD, l.t("Ready", "Έτοιμο")),
        Phase::Idle if s.next_run.is_none() => (GOOD, l.t("Ready", "Έτοιμο")),
        Phase::Idle => (GOOD, l.t("Everything is backed up", "Όλα είναι στο backup")),
        Phase::WaitingForNas => (WARN, l.t("Waiting for the NAS", "Περιμένει το NAS")),
        Phase::WaitingForLegacy => {
            (WARN, l.t("Waiting for LaptopBackup to finish", "Περιμένει να τελειώσει το LaptopBackup"))
        }
        Phase::LoginFailed => (BAD, l.t("The NAS rejected the login", "Το NAS απέρριψε τη σύνδεση")),
        Phase::Paused => (WARN, l.t("Paused", "Σε παύση")),
        Phase::Recovering => (ACCENT, l.t("Continuing an interrupted backup", "Συνεχίζει backup που διακόπηκε")),
        Phase::Running => {
            let t = match s.job.as_ref().map(|j| j.kind) {
                Some(JobKind::Image) => {
                    l.t("Backing up Windows and programs", "Backup των Windows και των προγραμμάτων")
                }
                Some(JobKind::Maintenance) => l.t("Cleaning up and checking", "Συντήρηση και έλεγχος"),
                Some(JobKind::Restore) => l.t("Restoring", "Επαναφορά"),
                _ => l.t("Backing up files", "Backup αρχείων"),
            };
            (ACCENT, t)
        }
    }
}

fn size(b: u64) -> String {
    let (mut v, mut u) = (b as f64, 0);
    while v >= 1000.0 && u < 4 {
        v /= 1000.0;
        u += 1;
    }
    format!("{v:.*} {}", if u == 0 || v >= 100.0 { 0 } else { 1 }, ["B", "kB", "MB", "GB", "TB"][u])
}

fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

fn duration(l: Lang, s: u64) -> String {
    let (h, m) = (s / 3600, s % 3600 / 60);
    let (hh, mm) = (l.t("h", "ώ"), l.t("min", "λεπτά"));
    match (h, m) {
        (0, 0) => l.t("under a minute", "κάτω από ένα λεπτό").into(),
        (0, m) => format!("{m} {mm}"),
        (h, m) => format!("{h} {hh} {m} {mm}"),
    }
}

fn when<Z: TimeZone>(l: Lang, t: DateTime<Z>) -> String {
    let t = t.with_timezone(&Local);
    let days = (t.date_naive() - Local::now().date_naive()).num_days();
    let day = match days {
        0 => l.t("today", "σήμερα"),
        -1 => l.t("yesterday", "χθες"),
        1 => l.t("tomorrow", "αύριο"),
        _ => return t.format("%d/%m/%Y %H:%M").to_string(),
    };
    format!("{day} {}", t.format("%H:%M"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_well() {
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_500_000_000), "1.5 GB");
        assert_eq!(size(812_000_000_000), "812 GB");
        assert_eq!(count(1_204_551), "1 204 551");
        assert_eq!(duration(Lang(false), 7260), "2 h 1 min");
    }

    #[test]
    fn the_form_keeps_what_it_does_not_show() {
        let s = Settings { repository: "r".into(), system_image_days: 9, ..Default::default() };
        let mut f = Form::default();
        f.load(s.clone());
        assert_eq!(f.settings(), s);
    }
}
