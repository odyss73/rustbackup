//! Saves the drivers and makes the restore stick. `restore-usb.ps1` does the work without a
//! window and reports in lines of JSON, which this module turns into something to look at.

use crate::client::{Client, Event};
use crate::{card, os, Lang, ACCENT, BAD, GOOD, WARN};
use eframe::egui::{self, RichText};
use rustbackup_core::platform::{self, Group};
use serde::Deserialize;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Arguments of the elevated copy of this program.
pub const DRIVERS: &str = "--usb-drivers";
pub const STICK: &str = "--usb-stick";

/// One line of the script. Each line has only some of these.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Line {
    step: Option<String>,
    number: u32,
    of: u32,
    percent: Option<u32>,
    item: Option<String>,
    done: u32,
    total: u32,
    bytes: u64,
    bytes_total: u64,
    skipped: Option<String>,
    sticks: Option<Vec<Stick>>,
    finished: bool,
    drivers: u32,
    computers: Vec<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Stick {
    disk: u32,
    id: String,
    name: String,
    size: u64,
    volumes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Task {
    List,
    Drivers,
    /// Disk number and identity, as the list gave them.
    Stick(u32, String),
}

impl Task {
    pub fn args(&self) -> Vec<String> {
        match self {
            Self::List => vec!["-ListSticks".into()],
            Self::Drivers => vec!["-ExportDrivers".into()],
            Self::Stick(disk, id) => ["-Disk", &disk.to_string(), "-Id", id].map(String::from).to_vec(),
        }
    }
}

pub enum UsbEvent {
    Line(Line),
    End(Result<(), Why>),
}

/// Why the work ended early.
#[derive(Clone, Debug, PartialEq)]
pub enum Why {
    Stopped,
    /// Neither a report nor a byte read or written for `QUIET`.
    Stuck,
    Error(String),
}

/// What the script says when it has nothing to make the stick from.
const NO_RECOVERY: &str = "no-recovery-system";

const QUIET: Duration = Duration::from_secs(8 * 60);

struct Run {
    task: Task,
    line: Line,
    percent: Option<u32>,
    started: Instant,
    step_started: Instant,
    skipped: Vec<String>,
    stop: Arc<AtomicBool>,
    end: Option<(Result<Line, Why>, Duration)>,
}

impl Run {
    fn new(task: Task) -> Self {
        let now = Instant::now();
        let line = Line::default();
        Self {
            task,
            line,
            percent: None,
            started: now,
            step_started: now,
            skipped: vec![],
            stop: Arc::default(),
            end: None,
        }
    }

    fn take(&mut self, l: Line) {
        if l.step.is_some() {
            self.line = l;
            self.percent = None;
            self.step_started = Instant::now();
        } else if l.percent.is_some() {
            self.percent = l.percent;
        } else if l.item.is_some() {
            (self.line.item, self.line.done, self.line.total) = (l.item, l.done, l.total);
            (self.line.bytes, self.line.bytes_total) = (l.bytes, l.bytes_total);
        } else if let Some(s) = l.skipped {
            self.skipped.push(s);
        } else if l.error.is_some() || l.finished {
            let r = match &l.error {
                Some(e) => Err(Why::Error(e.clone())),
                None => Ok(l),
            };
            self.end = Some((r, self.started.elapsed()));
        }
    }

    /// How far the current step is, where that is known.
    fn part(&self) -> Option<f32> {
        let l = &self.line;
        let counted = match (l.bytes_total, l.total) {
            (0, 0) => None,
            (0, n) => Some(l.done as f32 / n as f32),
            (n, _) => Some(l.bytes as f32 / n as f32),
        };
        self.percent.map(|p| p.min(100) as f32 / 100.0).or(counted)
    }
}

#[derive(Default)]
pub struct Usb {
    /// `None` until they were listed.
    sticks: Option<Vec<Stick>>,
    listing: bool,
    chosen: Option<Stick>,
    confirmed: bool,
    run: Option<Run>,
}

impl Usb {
    pub fn running(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.end.is_none())
    }

    /// What the user had pressed before Windows asked for the permission.
    pub fn resume(&mut self, client: &Client, args: &[String]) -> bool {
        if args.iter().any(|a| a == DRIVERS) {
            self.start(client, Task::Drivers);
        } else if args.iter().any(|a| a == STICK) {
            self.list(client);
        } else {
            return false;
        }
        true
    }

    fn list(&mut self, client: &Client) {
        self.listing = true;
        self.sticks = None;
        self.chosen = None;
        self.confirmed = false;
        client.usb(Task::List, Arc::default());
    }

    fn start(&mut self, client: &Client, task: Task) {
        self.confirmed = false;
        let run = Run::new(task.clone());
        client.usb(task, run.stop.clone());
        self.run = Some(run);
    }

    /// Returns an error that belongs to the list of sticks.
    pub fn event(&mut self, e: UsbEvent, l: Lang) -> Option<String> {
        if self.listing {
            match e {
                UsbEvent::Line(line) => {
                    self.sticks = line.sticks.or(self.sticks.take());
                    return line.error;
                }
                UsbEvent::End(e) => {
                    self.listing = false;
                    return e.err().map(|w| why(l, &w));
                }
            }
        }
        let Some(run) = &mut self.run else { return None };
        match e {
            UsbEvent::Line(line) => run.take(line),
            UsbEvent::End(e) if run.end.is_none() => {
                let w = e.err().unwrap_or_else(|| Why::Error("The work ended without a result.".into()));
                run.end = Some((Err(w), run.started.elapsed()));
            }
            UsbEvent::End(_) => {}
        }
        if run.end.is_some() {
            // What is connected may have changed
            self.sticks = None;
            self.chosen = None;
        }
        None
    }

    /// False when the user declined the question from Windows.
    pub fn page(&mut self, ui: &mut egui::Ui, l: Lang, client: &Client, system_image: bool) -> bool {
        ui.heading(l.t("Restore USB", "USB επαναφοράς"));
        if let Some(run) = &self.run {
            let mut close = false;
            card(ui, |ui| close = show_run(ui, l, run));
            if self.running() {
                return true;
            }
            if close {
                self.run = None;
            }
        }
        ui.label(l.t(
            "One stick for all your PCs. It starts a PC whose Windows no longer works, lists the computers that \
             back up to the same storage, and rebuilds the one you choose.",
            "Ένα στικάκι για όλους τους υπολογιστές σου. Ξεκινά έναν υπολογιστή που δεν ανοίγει πια, δείχνει ποιοι \
             υπολογιστές έχουν backup στον ίδιο χώρο, και ξαναστήνει αυτόν που θα διαλέξεις.",
        ));
        let admin = client.is_demo() || os::is_admin();
        let mut ask = None;
        card(ui, |ui| {
            ui.strong(l.t("1. On every PC", "1. Σε κάθε υπολογιστή"));
            ui.label(l.t(
                "Save its drivers next to the backups, so that the stick finds its network and disk.",
                "Αποθήκευσε τους drivers του δίπλα στα backup, για να βρίσκει το στικάκι το δίκτυο και τον δίσκο του.",
            ));
            let b = egui::Button::new(l.t("Save the drivers of this PC", "Αποθήκευση των drivers"));
            if ui.add_enabled(!self.listing, b).clicked() {
                if admin {
                    self.start(client, Task::Drivers);
                } else {
                    ask = Some(DRIVERS);
                }
            }
        });
        card(ui, |ui| {
            ui.strong(l.t("2. Once, on any PC", "2. Μία φορά, σε έναν υπολογιστή"));
            ui.label(l.t(
                "Connect a USB stick of 8 GB or more. Everything on it is erased, after you confirm. \
                 Make it again when you add a PC.",
                "Σύνδεσε ένα USB από 8 GB και πάνω. Σβήνονται όλα όσα έχει, αφού το επιβεβαιώσεις. \
                 Ξαναφτιάξ' το όταν προσθέσεις υπολογιστή.",
            ));
            let b = egui::Button::new(if self.sticks.is_some() {
                l.t("Look again", "Αναζήτηση ξανά")
            } else {
                l.t("Choose the USB stick", "Επιλογή USB")
            });
            if ui.add_enabled(!self.listing, b).clicked() {
                if admin {
                    self.list(client);
                } else {
                    ask = Some(STICK);
                }
            }
            if self.listing {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(l.t("Looking for USB sticks ...", "Ψάχνω για USB ..."));
                });
            }
            self.choice(ui, l, client);
        });
        if !system_image {
            ui.colored_label(
                WARN,
                l.t(
                    "The backup of this PC does not include Windows and the programs. Turn it on in the settings, \
                     or the stick cannot rebuild this PC.",
                    "Το backup αυτού του υπολογιστή δεν έχει τα Windows και τα προγράμματα. Ενεργοποίησέ το στις \
                     ρυθμίσεις, αλλιώς το στικάκι δεν μπορεί να τον ξαναστήσει.",
                ),
            );
        }
        ui.weak(l.t(
            "The stick contains no passwords. You need the NAS password and the encryption password to use it.",
            "Το στικάκι δεν περιέχει κωδικούς. Για να το χρησιμοποιήσεις θα χρειαστείς τον κωδικό του NAS και τον \
             κωδικό κρυπτογράφησης.",
        ));
        let Some(arg) = ask else { return true };
        // The elevated copy goes on with the same step
        let started = os::restart_as_admin(arg);
        if started {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        started
    }

    fn choice(&mut self, ui: &mut egui::Ui, l: Lang, client: &Client) {
        let Some(sticks) = &self.sticks else { return };
        if sticks.is_empty() {
            ui.colored_label(
                WARN,
                l.t(
                    "No USB stick of 8 GB or more was found. Connect one and look again.",
                    "Δεν βρέθηκε USB από 8 GB και πάνω. Σύνδεσε ένα και πάτα «Αναζήτηση ξανά».",
                ),
            );
            return;
        }
        for s in sticks {
            let text = format!("{}   {}   {}", s.name, size(s.size), s.volumes.join(", "));
            if ui.radio(self.chosen.as_ref() == Some(s), text).clicked() {
                self.chosen = Some(s.clone());
                self.confirmed = false;
            }
        }
        let Some(s) = self.chosen.clone() else { return };
        ui.add_space(4.0);
        ui.colored_label(
            BAD,
            match l.0 {
                true => format!("Θα σβηστούν ΟΡΙΣΤΙΚΑ όλα όσα έχει το {} ({}).", s.name, size(s.size)),
                false => format!("EVERYTHING on {} ({}) will be PERMANENTLY erased.", s.name, size(s.size)),
            },
        );
        ui.checkbox(&mut self.confirmed, l.t("Yes, erase this stick", "Ναι, σβήσε αυτό το στικάκι"));
        let b = egui::Button::new(l.t("Create the USB stick", "Δημιουργία USB"));
        if ui.add_enabled(self.confirmed, b).clicked() {
            self.start(client, Task::Stick(s.disk, s.id));
        }
    }
}

/// True when the user has read the result.
fn show_run(ui: &mut egui::Ui, l: Lang, r: &Run) -> bool {
    let drivers = r.task == Task::Drivers;
    if let Some((end, took)) = &r.end {
        match end {
            Ok(line) => {
                let title = if drivers {
                    l.t("The drivers are saved", "Οι drivers αποθηκεύτηκαν")
                } else {
                    l.t("The USB stick is ready", "Το USB είναι έτοιμο")
                };
                ui.label(RichText::new(title).size(18.0).color(GOOD));
                if drivers {
                    ui.label(format!("{} {}", l.t("Drivers:", "Drivers:"), line.drivers));
                } else {
                    let t = l.t("It has the drivers of:", "Έχει τους drivers των:");
                    ui.label(format!("{t} {}", line.computers.join(", ")));
                }
                if !r.skipped.is_empty() {
                    let t = l.t(
                        "These drivers did not fit into the start of the stick:",
                        "Αυτοί οι drivers δεν μπήκαν στην εκκίνηση του USB:",
                    );
                    ui.colored_label(WARN, format!("{t} {}", r.skipped.join(", ")));
                }
            }
            Err(e) => {
                let t = l.t("It did not finish", "Δεν ολοκληρώθηκε");
                ui.label(RichText::new(t).size(18.0).color(BAD));
                ui.label(why(l, e));
            }
        }
        ui.weak(format!("{} {}", l.t("Time:", "Χρόνος:"), clock(*took)));
        return ui.button("OK").clicked();
    }

    let title = if drivers {
        l.t("Saving the drivers of this PC", "Αποθήκευση των drivers")
    } else {
        l.t("Creating the USB stick", "Δημιουργία USB")
    };
    ui.label(RichText::new(title).size(18.0).color(ACCENT));
    let step = r.line.step.as_deref().map_or(l.t("Starting", "Ξεκινά"), |s| step_name(l, s));
    ui.horizontal(|ui| {
        ui.spinner();
        if r.line.of > 0 {
            ui.strong(match l.0 {
                true => format!("Βήμα {} από {}:", r.line.number, r.line.of),
                false => format!("Step {} of {}:", r.line.number, r.line.of),
            });
        }
        ui.label(step);
    });
    if let Some(p) = r.part() {
        ui.add(egui::ProgressBar::new(p).show_percentage().fill(ACCENT));
    }
    if r.percent.is_none() && r.line.total > 0 {
        let (n, total) = ((r.line.done + 1).min(r.line.total), r.line.total);
        let item = r.line.item.as_deref().unwrap_or_default();
        let of = l.t("of", "από");
        ui.label(format!("{n} {of} {total}   {item}"));
        if r.line.bytes_total > 0 {
            ui.label(format!("{:.0} {of} {:.0} MB", r.line.bytes as f64 / 1e6, r.line.bytes_total as f64 / 1e6));
        }
    }
    ui.label(format!(
        "{} {}   ({} {})",
        l.t("Time:", "Χρόνος:"),
        clock(r.started.elapsed()),
        l.t("this step", "αυτό το βήμα"),
        clock(r.step_started.elapsed())
    ));
    ui.weak(if drivers {
        l.t(
            "It can take several minutes. Leave this window open.",
            "Μπορεί να πάρει μερικά λεπτά. Άφησε ανοιχτό αυτό το παράθυρο.",
        )
    } else {
        l.t(
            "It can take a quarter of an hour or more. Leave this window open and the stick connected.",
            "Μπορεί να πάρει ένα τέταρτο ή περισσότερο. Άφησε ανοιχτό αυτό το παράθυρο και συνδεδεμένο το USB.",
        )
    });
    let stopping = r.stop.load(Ordering::Relaxed);
    if ui.add_enabled(!stopping, egui::Button::new(l.t("Stop", "Διακοπή"))).clicked() {
        r.stop.store(true, Ordering::Relaxed);
    }
    // The clock has to move even when the script is quiet
    ui.ctx().request_repaint_after(Duration::from_millis(500));
    false
}

fn why(l: Lang, w: &Why) -> String {
    match w {
        Why::Stopped => l
            .t(
                "You stopped it. Your backups are not affected. A stick that was being made has to be made again.",
                "Το σταμάτησες. Τα backup σου δεν επηρεάστηκαν. Αν φτιαχνόταν USB, πρέπει να φτιαχτεί από την αρχή.",
            )
            .into(),
        Why::Stuck => l
            .t(
                "Nothing moved for 8 minutes, so it was stopped. Your backups are not affected. Restart the PC and try again.",
                "Δεν κινήθηκε τίποτα για 8 λεπτά και σταμάτησε. Τα backup σου δεν επηρεάστηκαν. Κάνε επανεκκίνηση \
                 και δοκίμασε ξανά.",
            )
            .into(),
        Why::Error(e) if e == NO_RECOVERY => l
            .t(
                "This PC does not have the recovery system of Windows (Windows RE), which the stick is made from. \
                 Nothing was erased.\n\n\
                 Make the stick on another of your PCs that has rustbackup: the same stick serves all of them. \
                 Or double-click a Windows 11 ISO file, so that it opens as a drive, and try again here.",
                "Αυτός ο υπολογιστής δεν έχει το σύστημα αποκατάστασης των Windows (Windows RE), από το οποίο \
                 φτιάχνεται το USB. Δεν σβήστηκε τίποτα.\n\n\
                 Φτιάξε το USB σε άλλον υπολογιστή σου που έχει rustbackup: το ίδιο USB κάνει για όλους. Ή κάνε \
                 διπλό κλικ σε ένα αρχείο ISO των Windows 11, ώστε να ανοίξει σαν δίσκος, και δοκίμασε ξανά εδώ.",
            )
            .into(),
        Why::Error(e) => e.clone(),
    }
}

fn step_name(l: Lang, step: &str) -> &'static str {
    match step {
        "connect" => l.t("Connecting to the backups", "Σύνδεση με τον χώρο των backup"),
        "drivers-list" => l.t("Looking for the drivers of this PC", "Αναζήτηση των drivers αυτού του υπολογιστή"),
        "drivers-copy" => l.t("Collecting the drivers", "Συγκέντρωση των drivers"),
        "drivers-send" => l.t("Sending the drivers to the backups", "Αποστολή των drivers στον χώρο των backup"),
        "drivers-fetch" => l.t("Fetching the drivers of all PCs", "Λήψη των drivers όλων των υπολογιστών"),
        "image-find" => {
            l.t("Looking for the recovery system of Windows", "Αναζήτηση του συστήματος αποκατάστασης των Windows")
        }
        "image-open" => {
            l.t("Opening the recovery system of Windows", "Άνοιγμα του συστήματος αποκατάστασης των Windows")
        }
        "image-drivers" => l.t("Adding network and disk drivers", "Προσθήκη drivers δικτύου και δίσκου"),
        "image-save" => l.t("Saving the recovery system", "Αποθήκευση του συστήματος αποκατάστασης"),
        "stick-write" => l.t("Erasing and writing the stick", "Σβήσιμο και εγγραφή του USB"),
        "stick-drivers" => l.t("Copying the drivers to the stick", "Αντιγραφή των drivers στο USB"),
        "stick-check" => l.t("Checking the stick", "Έλεγχος του USB"),
        _ => l.t("Working", "Σε εξέλιξη"),
    }
}

fn size(bytes: u64) -> String {
    format!("{:.0} GB", bytes as f64 / 1e9)
}

fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

/// Runs the script to its end and sends what it reports. Blocks. Only from an elevated
/// copy of this program: the script cannot ask for more rights itself.
pub fn work(task: &Task, stop: &AtomicBool, mut send: impl FnMut(Event)) {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut c = Command::new(format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"));
    c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]);
    c.arg(std::env::current_exe().unwrap_or_default().with_file_name("restore-usb.ps1")).args(task.args());
    let end = run(c, stop, QUIET, |text| {
        // Anything else is noise of a Windows tool
        if let Ok(l) = serde_json::from_str::<Line>(text) {
            send(Event::Usb(UsbEvent::Line(l)));
        }
    });
    send(Event::Usb(UsbEvent::End(end)));
}

/// Passes on every line the command prints, and ends it with everything it started when
/// `stop` is set or nothing at all has moved for `quiet`.
fn run(mut c: Command, stop: &AtomicBool, quiet: Duration, mut line: impl FnMut(&str)) -> Result<(), Why> {
    let error = |e: std::io::Error| Why::Error(e.to_string());
    platform::prepare(&mut c);
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(error)?;
    let group = match Group::new(&child) {
        Ok(g) => g,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Why::Error(format!("{e:#}")));
        }
    };
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        // Windows tools do not always write UTF-8
        while out.read_until(b'\n', &mut bytes).is_ok_and(|n| n > 0) {
            if tx.send(String::from_utf8_lossy(&bytes).trim().to_string()).is_err() {
                return;
            }
            bytes.clear();
        }
    });
    let (mut moved, mut io) = (Instant::now(), None);
    loop {
        match rx.recv_timeout(Duration::from_millis(300)) {
            Ok(text) => {
                moved = Instant::now();
                line(&text);
            }
            Err(RecvTimeoutError::Timeout) => {
                let now = group.io().map(|i| i.read + i.written);
                if now != io {
                    (io, moved) = (now, Instant::now());
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let stopped = stop.load(Ordering::Relaxed);
        if stopped || moved.elapsed() > quiet {
            group.kill(&mut child);
            let _ = child.wait();
            return Err(if stopped { Why::Stopped } else { Why::Stuck });
        }
    }
    match child.wait() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(Why::Error(format!("restore-usb.ps1: {s}"))),
        Err(e) => Err(error(e)),
    }
}

/// Invented progress for `--demo`.
pub fn demo(task: &Task, stop: &AtomicBool, mut send: impl FnMut(Event)) {
    let mut say = |t: String, ms| {
        send(Event::Usb(UsbEvent::Line(serde_json::from_str(&t).unwrap())));
        std::thread::sleep(Duration::from_millis(ms));
    };
    match task {
        Task::List => say(
            r#"{"sticks":[{"disk":2,"id":"a","name":"SanDisk Ultra","size":30752636928,"volumes":["E: PHOTOS"]},
                {"disk":3,"id":"b","name":"Kingston DataTraveler","size":62008590336,"volumes":["F:"]}]}"#
                .into(),
            0,
        ),
        _ => {
            let steps: &[&str] = match task {
                Task::Drivers => &["connect", "drivers-list", "drivers-copy", "drivers-send"],
                _ => &["connect", "drivers-fetch", "image-open", "image-drivers", "image-save", "stick-write"],
            };
            for (i, s) in steps.iter().enumerate() {
                say(format!(r#"{{"step":"{s}","number":{},"of":{}}}"#, i + 1, steps.len()), 1500);
                for n in 0..40 {
                    if stop.load(Ordering::Relaxed) {
                        return send(Event::Usb(UsbEvent::End(Err(Why::Stopped))));
                    }
                    match *s {
                        "connect" | "drivers-list" => break,
                        "drivers-copy" | "drivers-send" | "drivers-fetch" | "image-drivers" => say(
                            format!(
                                r#"{{"item":"driver{n}.inf","done":{n},"total":40,"bytes":{},"bytes_total":40000000}}"#,
                                n * 1_000_000
                            ),
                            250,
                        ),
                        _ => say(format!(r#"{{"percent":{}}}"#, n * 100 / 40), 150),
                    }
                }
            }
            say(r#"{"finished":true,"drivers":40,"computers":["LAPTOP","DESKTOP"]}"#.into(), 0);
        }
    }
    send(Event::Usb(UsbEvent::End(Ok(()))));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(t: &str) -> UsbEvent {
        UsbEvent::Line(serde_json::from_str(t).unwrap())
    }

    #[test]
    fn the_report_of_the_script_becomes_progress() {
        let mut u = Usb { run: Some(Run::new(Task::Drivers)), ..Default::default() };
        let part = |u: &Usb| u.run.as_ref().unwrap().part();
        u.event(line(r#"{"step":"drivers-copy","number":3,"of":4}"#), Lang(false));
        assert_eq!(part(&u), None);
        u.event(line(r#"{"item":"\u03b1.inf","done":1,"total":4}"#), Lang(false));
        assert_eq!(part(&u), Some(0.25));
        u.event(line(r#"{"item":"b.inf","done":2,"total":4,"bytes":90,"bytes_total":100}"#), Lang(false));
        assert_eq!(part(&u), Some(0.9), "one driver can be most of the work");
        u.event(line(r#"{"percent":70}"#), Lang(false));
        assert_eq!(part(&u), Some(0.7));
        u.event(line(r#"{"step":"drivers-send","number":4,"of":4}"#), Lang(false));
        assert_eq!(part(&u), None, "a new step starts empty");
        assert!(u.running());
        u.event(line(r#"{"finished":true,"drivers":12}"#), Lang(false));
        u.event(UsbEvent::End(Ok(())), Lang(false));
        assert!(!u.running());
        assert_eq!(u.run.unwrap().end.unwrap().0.unwrap().drivers, 12);
    }

    #[test]
    fn an_error_or_a_sudden_end_is_not_a_success() {
        for last in [line(r#"{"error":"No space"}"#), UsbEvent::End(Ok(())), UsbEvent::End(Err(Why::Stuck))] {
            let mut u = Usb { run: Some(Run::new(Task::Stick(2, "a".into()))), ..Default::default() };
            u.event(last, Lang(false));
            u.event(UsbEvent::End(Ok(())), Lang(false));
            assert!(u.run.unwrap().end.unwrap().0.is_err());
        }
    }

    #[test]
    fn a_pc_without_a_recovery_system_gets_advice() {
        let script = include_str!("../../../scripts/restore-usb.ps1");
        assert!(script.contains(&format!("throw '{NO_RECOVERY}'")));
        for greek in [false, true] {
            assert!(why(Lang(greek), &Why::Error(NO_RECOVERY.into())).contains("ISO"));
        }
    }

    #[test]
    fn sticks_are_listed_and_nothing_is_chosen_for_the_user() {
        let mut u = Usb { listing: true, ..Default::default() };
        let e = u.event(
            line(r#"{"sticks":[{"disk":2,"id":"ab","name":"X","size":16000000000,"volumes":[]}]}"#),
            Lang(false),
        );
        assert_eq!(e, None);
        u.event(UsbEvent::End(Ok(())), Lang(false));
        assert_eq!((u.sticks.unwrap().len(), u.chosen, u.confirmed), (1, None, false));
    }

    #[cfg(unix)]
    #[test]
    fn work_that_hangs_is_ended_with_everything_it_started() {
        let sh = |t: &str| {
            let mut c = Command::new("sh");
            c.args(["-c", t]);
            c
        };
        let mut seen = vec![];
        let go = AtomicBool::new(false);
        let long = Duration::from_secs(60);
        assert_eq!(run(sh("echo one; echo two"), &go, long, |l| seen.push(l.to_string())), Ok(()));
        assert_eq!(seen, ["one", "two"]);
        assert!(matches!(run(sh("exit 3"), &go, long, |_| {}), Err(Why::Error(_))));
        let start = Instant::now();
        let hang = "echo a; sleep 30 & wait";
        assert_eq!(run(sh(hang), &go, Duration::from_secs(1), |_| {}), Err(Why::Stuck));
        assert_eq!(run(sh(hang), &AtomicBool::new(true), long, |_| {}), Err(Why::Stopped));
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}
