//! Background copy/move reporting and the transfer window.

use crate::filesystem::size_label;
use eframe::egui;
use std::{
    io::{self, Read, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const UPDATE_INTERVAL: Duration = Duration::from_millis(120);
/// Opening a file shows the window only when the download takes this long.
const OPEN_REVEAL_DELAY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
pub enum Kind {
    Copy,
    Move,
    /// Download a remote file, then open it in its default app.
    Open,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Self::Copy => "Copying files",
            Self::Move => "Moving files",
            Self::Open => "Opening file",
        }
    }
}

#[derive(Clone)]
pub enum Destination {
    Local(PathBuf),
    Smb(String),
    DefaultApp,
}

impl Destination {
    fn label(&self) -> String {
        match self {
            Self::Local(path) => path.display().to_string(),
            Self::Smb(url) => url.clone(),
            Self::DefaultApp => "Default app".into(),
        }
    }
}

pub type ResultPaths = Result<Vec<PathBuf>, String>;

pub struct Finished {
    pub kind: Kind,
    pub destination: Destination,
    pub paths: Option<Vec<PathBuf>>,
}

#[derive(Clone)]
struct Snapshot {
    phase: &'static str,
    current: String,
    items_done: usize,
    bytes: u64,
    total_bytes: Option<u64>,
    started: Instant,
}

impl Snapshot {
    fn new(phase: &'static str, total_bytes: Option<u64>) -> Self {
        Self {
            phase,
            current: String::new(),
            items_done: 0,
            bytes: 0,
            total_bytes,
            started: Instant::now(),
        }
    }

    fn fraction(&self, total_items: usize) -> Option<f32> {
        if let Some(total) = self.total_bytes.filter(|&total| total > 0) {
            // The totals are estimates. A growing source must not take the bar
            // past its end, and only the finished event reports completion.
            Some((self.bytes as f32 / total as f32).min(1.0))
        } else if self.items_done > 0 {
            Some((self.items_done as f32 / total_items.max(1) as f32).min(1.0))
        } else {
            None
        }
    }

    fn rate(&self) -> Option<f64> {
        let elapsed = self.started.elapsed().as_secs_f64();
        (elapsed >= 0.4 && self.bytes > 0).then(|| self.bytes as f64 / elapsed)
    }
}

enum Update {
    Progress(Snapshot),
    Done(Snapshot, Result<Vec<PathBuf>, Failure>),
}

enum Failure {
    Canceled,
    Error(String),
}

pub struct Progress {
    snapshot: Snapshot,
    last_update: Instant,
    notify: Option<(mpsc::Sender<Update>, egui::Context)>,
    cancel: Arc<AtomicBool>,
    cancel_observed: bool,
}

impl Progress {
    #[cfg(test)]
    pub(crate) fn silent() -> Self {
        Self {
            snapshot: Snapshot::new("Preparing…", None),
            last_update: Instant::now(),
            notify: None,
            cancel: Arc::default(),
            cancel_observed: false,
        }
    }

    pub fn check_cancelled(&mut self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            self.cancel_observed = true;
            // io::copy retries ErrorKind::Interrupted.
            Err(io::Error::other("Transfer canceled."))
        } else {
            Ok(())
        }
    }

    pub fn begin(&mut self, phase: &'static str, total_bytes: Option<u64>) {
        self.snapshot = Snapshot::new(phase, total_bytes);
        self.publish(true);
    }

    pub fn current(&mut self, name: &std::ffi::OsStr) {
        self.snapshot.current = name.to_string_lossy().into_owned();
        self.publish(false);
    }

    pub fn item_done(&mut self) {
        self.snapshot.items_done += 1;
        self.publish(false);
    }

    pub fn bytes_written(&mut self, count: u64) {
        self.snapshot.bytes = self.snapshot.bytes.saturating_add(count);
        self.publish(false);
    }

    pub fn copy(&mut self, input: &mut impl Read, output: &mut impl Write) -> io::Result<u64> {
        self.check_cancelled()?;
        io::copy(input, &mut self.writer(output))
    }

    pub fn writer<'a, W: Write>(&'a mut self, output: &'a mut W) -> impl Write + 'a {
        CountingWriter {
            output,
            progress: self,
        }
    }

    fn publish(&mut self, force: bool) {
        if (force || self.last_update.elapsed() >= UPDATE_INTERVAL)
            && let Some((tx, ctx)) = &self.notify
        {
            self.last_update = Instant::now();
            let _ = tx.send(Update::Progress(self.snapshot.clone()));
            ctx.request_repaint();
        }
    }
}

struct CountingWriter<'a, W> {
    output: &'a mut W,
    progress: &'a mut Progress,
}

impl<W: Write> Write for CountingWriter<'_, W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.progress.check_cancelled()?;
        let amount = self.output.write(data)?;
        self.progress.bytes_written(amount as u64);
        Ok(amount)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

struct Job {
    kind: Kind,
    source: String,
    destination: Destination,
    total_items: usize,
    started: Instant,
    /// When to show the window if the job is still running.
    reveal_at: Option<Instant>,
    snapshot: Snapshot,
    status: Status,
}

enum Status {
    Running {
        rx: mpsc::Receiver<Update>,
        cancel: Arc<AtomicBool>,
    },
    Done {
        duration: Duration,
        failure: Option<Failure>,
    },
}

#[derive(Default)]
pub struct Transfers {
    jobs: Vec<Job>,
    open: bool,
}

impl Transfers {
    pub fn start(
        &mut self,
        ctx: &egui::Context,
        kind: Kind,
        source: String,
        destination: Destination,
        total_items: usize,
        work: impl FnOnce(&mut Progress) -> ResultPaths + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let snapshot = Snapshot::new("Preparing…", None);
        let mut progress = Progress {
            snapshot: snapshot.clone(),
            last_update: Instant::now(),
            notify: Some((tx.clone(), ctx.clone())),
            cancel: Arc::clone(&cancel),
            cancel_observed: false,
        };
        let repaint = ctx.clone();
        thread::spawn(move || {
            let result = work(&mut progress).map_err(|error| {
                if progress.cancel_observed {
                    Failure::Canceled
                } else {
                    Failure::Error(error)
                }
            });
            let _ = tx.send(Update::Done(progress.snapshot, result));
            repaint.request_repaint();
        });
        // Most opened files arrive quickly: a window that flashes up and
        // away for each of them would only distract.
        let reveal_at = if matches!(kind, Kind::Open) {
            ctx.request_repaint_after(OPEN_REVEAL_DELAY);
            Some(Instant::now() + OPEN_REVEAL_DELAY)
        } else {
            self.open = true;
            None
        };
        self.jobs.push(Job {
            kind,
            source,
            destination,
            total_items,
            started: Instant::now(),
            reveal_at,
            snapshot,
            status: Status::Running { rx, cancel },
        });
    }

    pub fn poll(&mut self) -> Vec<Finished> {
        let mut finished = Vec::new();
        for job in &mut self.jobs {
            let Status::Running { rx, .. } = &job.status else {
                continue;
            };
            let result = loop {
                match rx.try_recv() {
                    Ok(Update::Progress(snapshot)) => job.snapshot = snapshot,
                    Ok(Update::Done(snapshot, result)) => {
                        job.snapshot = snapshot;
                        break Some(result);
                    }
                    Err(mpsc::TryRecvError::Empty) => break None,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        break Some(Err(Failure::Error("The transfer was interrupted.".into())));
                    }
                }
            };
            let Some(result) = result else {
                if job.reveal_at.is_some_and(|at| at <= Instant::now()) {
                    job.reveal_at = None;
                    self.open = true;
                }
                continue;
            };
            job.reveal_at = None;
            let (paths, failure) = match result {
                Ok(paths) => (Some(paths), None),
                Err(failure) => (None, Some(failure)),
            };
            if matches!(failure, Some(Failure::Error(_))) {
                // A failure is shown even for a job whose window stayed hidden.
                self.open = true;
            }
            job.status = Status::Done {
                duration: job.started.elapsed(),
                failure,
            };
            finished.push(Finished {
                kind: job.kind,
                destination: job.destination.clone(),
                paths,
            });
        }
        finished
    }

    pub fn status_button(&mut self, ui: &mut egui::Ui) {
        if self.jobs.is_empty() {
            return;
        }
        let running = self
            .jobs
            .iter()
            .filter(|job| matches!(job.status, Status::Running { .. }))
            .count();
        let failed = self
            .jobs
            .iter()
            .filter(|job| {
                matches!(
                    job.status,
                    Status::Done {
                        failure: Some(Failure::Error(_)),
                        ..
                    }
                )
            })
            .count();
        let label = if running > 0 {
            format!("Transfers ({running} active)")
        } else if failed > 0 {
            format!("Transfers ({failed} failed)")
        } else {
            "Transfers".into()
        };
        ui.toggle_value(&mut self.open, label);
    }

    pub fn window(&mut self, ctx: &egui::Context) {
        if !self.open || self.jobs.is_empty() {
            return;
        }
        let mut clear = false;
        egui::Window::new("File transfers")
            .open(&mut self.open)
            .collapsible(false)
            .resizable(false)
            .default_width(430.)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16., -45.))
            .show(ctx, |ui| {
                ui.set_width(420.);
                egui::ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 150.).clamp(120., 380.))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 8.;
                        for (index, job) in self.jobs.iter().enumerate().rev() {
                            ui.push_id(index, |ui| transfer_card(ui, job));
                        }
                    });
                if self
                    .jobs
                    .iter()
                    .any(|job| matches!(job.status, Status::Done { .. }))
                {
                    clear = ui.button("Clear finished").clicked();
                }
            });
        if clear {
            self.jobs
                .retain(|job| matches!(job.status, Status::Running { .. }));
            if self.jobs.is_empty() {
                self.open = false;
            }
        }
    }
}

fn transfer_card(ui: &mut egui::Ui, job: &Job) {
    let visuals = ui.visuals();
    egui::Frame::new()
        .fill(visuals.faint_bg_color)
        .stroke(visuals.widgets.noninteractive.bg_stroke)
        .corner_radius(8.)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.;
            ui.horizontal(|ui| {
                ui.strong(job.kind.title());
                ui.with_layout(
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| match &job.status {
                        Status::Running { cancel, .. } => {
                            let canceling = cancel.load(Ordering::Relaxed);
                            let label = if canceling { "Canceling…" } else { "Cancel" };
                            if ui
                                .add_enabled(!canceling, egui::Button::new(label))
                                .clicked()
                            {
                                cancel.store(true, Ordering::Relaxed);
                                ui.ctx().request_repaint();
                            }
                        }
                        Status::Done { failure: None, .. } => {
                            ui.strong("Completed");
                        }
                        Status::Done {
                            failure: Some(Failure::Canceled),
                            ..
                        } => {
                            ui.strong("Canceled");
                        }
                        Status::Done {
                            failure: Some(Failure::Error(_)),
                            ..
                        } => {
                            ui.colored_label(ui.visuals().error_fg_color, "Failed");
                        }
                    },
                );
            });
            route_line(ui, "From", &job.source);
            route_line(ui, "To", &job.destination.label());
            let snapshot = &job.snapshot;
            match &job.status {
                Status::Running { cancel, .. } => {
                    let canceling = cancel.load(Ordering::Relaxed);
                    let detail = if snapshot.current.is_empty() {
                        snapshot.phase.to_owned()
                    } else {
                        format!("{} {}", snapshot.phase, snapshot.current)
                    };
                    ui.add(egui::Label::new(&detail).truncate())
                        .on_hover_text(detail.clone());
                    let fraction = snapshot.fraction(job.total_items);
                    ui.horizontal(|ui| {
                        if fraction.is_none() {
                            ui.spinner();
                        }
                        let bar = egui::ProgressBar::new(fraction.unwrap_or(0.0))
                            .desired_height(8.)
                            .fill(ui.visuals().selection.bg_fill);
                        ui.add(bar);
                    });
                    let bytes = snapshot.total_bytes.filter(|&total| total > 0).map_or_else(
                        || size_label(Some(snapshot.bytes)),
                        |total| {
                            format!(
                                "{} of {}",
                                size_label(Some(snapshot.bytes)),
                                size_label(Some(total))
                            )
                        },
                    );
                    let item = if job.total_items == 1 {
                        "item"
                    } else {
                        "items"
                    };
                    ui.weak(format!(
                        "{} of {} {item} · {bytes}",
                        snapshot.items_done, job.total_items
                    ));
                    if !canceling && let Some(rate) = snapshot.rate() {
                        let mut metrics = format!("{}/s", size_label(Some(rate as u64)));
                        if let Some(total) =
                            snapshot.total_bytes.filter(|&total| total > snapshot.bytes)
                        {
                            let seconds = ((total - snapshot.bytes) as f64 / rate).ceil() as u64;
                            metrics.push_str(&format!(
                                " · About {} left",
                                duration_label(Duration::from_secs(seconds))
                            ));
                        }
                        ui.weak(metrics);
                    }
                    ui.ctx().request_repaint_after(Duration::from_millis(400));
                }
                Status::Done {
                    duration,
                    failure: None,
                } => {
                    let amount = if snapshot.bytes > 0 {
                        format!(" · {}", size_label(Some(snapshot.bytes)))
                    } else {
                        String::new()
                    };
                    ui.weak(format!(
                        "{} {}{amount} · {}",
                        job.total_items,
                        if job.total_items == 1 {
                            "item"
                        } else {
                            "items"
                        },
                        duration_label(*duration),
                    ));
                }
                Status::Done {
                    duration,
                    failure: Some(Failure::Canceled),
                } => {
                    ui.weak(format!(
                        "{} of {} finished · {}",
                        snapshot.items_done,
                        job.total_items,
                        duration_label(*duration),
                    ));
                }
                Status::Done {
                    failure: Some(Failure::Error(error)),
                    ..
                } => {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            }
        });
}

fn route_line(ui: &mut egui::Ui, label: &str, path: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.;
        let response = ui.add(egui::Label::new(egui::RichText::new(label).weak()).truncate());
        ui.add_space((38. - response.rect.width()).max(0.));
        ui.add(egui::Label::new(egui::RichText::new(path).weak()).truncate())
            .on_hover_text(path);
    });
}

fn duration_label(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 3600 {
        format!("{} h {} min", seconds / 3600, seconds / 60 % 60)
    } else if seconds >= 60 {
        format!("{} min {} s", seconds / 60, seconds % 60)
    } else if seconds == 0 {
        "<1 s".into()
    } else {
        format!("{seconds} s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copying_stops_between_writes_when_canceled() {
        struct CancelOnWrite {
            cancel: Arc<AtomicBool>,
            bytes: Vec<u8>,
        }

        impl Write for CancelOnWrite {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                self.bytes.extend_from_slice(data);
                self.cancel.store(true, Ordering::Relaxed);
                Ok(data.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut progress = Progress::silent();
        let mut target = CancelOnWrite {
            cancel: Arc::clone(&progress.cancel),
            bytes: Vec::new(),
        };
        let size = 64 * 1024;
        let mut input = io::repeat(1).take(size as u64);
        assert!(progress.copy(&mut input, &mut target).is_err());
        assert!(progress.cancel_observed);
        assert!(!target.bytes.is_empty());
        assert!(target.bytes.len() < size);
        assert_eq!(progress.snapshot.bytes, target.bytes.len() as u64);
    }

    #[test]
    fn smb_completion_is_reported_even_without_local_paths() {
        let mut transfers = Transfers::default();
        let (tx, rx) = mpsc::channel();
        transfers.jobs.push(Job {
            kind: Kind::Copy,
            source: "/tmp".into(),
            destination: Destination::Smb("smb://server/share".into()),
            total_items: 1,
            started: Instant::now(),
            reveal_at: None,
            snapshot: Snapshot::new("Preparing…", None),
            status: Status::Running {
                rx,
                cancel: Arc::default(),
            },
        });
        let mut snapshot = Snapshot::new("Uploading", Some(200));
        snapshot.bytes = 80;
        assert!(tx.send(Update::Progress(snapshot.clone())).is_ok());
        assert!(transfers.poll().is_empty());
        assert_eq!(transfers.jobs[0].snapshot.bytes, 80);
        snapshot.bytes = 200;
        assert!(tx.send(Update::Done(snapshot, Ok(Vec::new()))).is_ok());
        let finished = transfers.poll();
        assert_eq!(finished.len(), 1);
        assert!(matches!(finished[0].destination, Destination::Smb(_)));
        assert!(finished[0].paths.as_ref().is_some_and(Vec::is_empty));
        assert!(transfers.poll().is_empty());
    }
}
