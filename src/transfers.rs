//! Background copy/move reporting and the transfer window.

use crate::filesystem::size_label;
use eframe::egui;
use std::{
    collections::VecDeque,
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
/// The speed is measured over about this much recent time, so it follows
/// changes (a slow disk, a busy network) instead of averaging the whole job.
const RATE_WINDOW: Duration = Duration::from_secs(4);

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

    fn done_title(self) -> &'static str {
        match self {
            Self::Copy => "Copy",
            Self::Move => "Move",
            Self::Open => "Open file",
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

/// A request from the window to show transferred items in their folder.
pub struct Show {
    pub directory: PathBuf,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone)]
struct Snapshot {
    phase: &'static str,
    current: String,
    items_done: usize,
    bytes: u64,
    total_bytes: Option<u64>,
}

impl Snapshot {
    fn new(phase: &'static str, total_bytes: Option<u64>) -> Self {
        Self {
            phase,
            current: String::new(),
            items_done: 0,
            bytes: 0,
            total_bytes,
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
    /// Recent (time, bytes) readings for the speed.
    samples: VecDeque<(Instant, u64)>,
    status: Status,
}

impl Job {
    fn running(&self) -> bool {
        matches!(self.status, Status::Running { .. })
    }

    fn failed(&self) -> bool {
        matches!(
            self.status,
            Status::Done {
                failure: Some(Failure::Error(_)),
                ..
            }
        )
    }

    fn update(&mut self, snapshot: Snapshot) {
        let now = Instant::now();
        // A new phase starts counting again.
        if snapshot.phase != self.snapshot.phase
            || self
                .samples
                .back()
                .is_some_and(|&(_, bytes)| snapshot.bytes < bytes)
        {
            self.samples.clear();
        }
        self.samples.push_back((now, snapshot.bytes));
        while self
            .samples
            .get(1)
            .is_some_and(|&(time, _)| now.duration_since(time) >= RATE_WINDOW)
        {
            self.samples.pop_front();
        }
        self.snapshot = snapshot;
    }

    /// Bytes per second over the recent readings. A stalled transfer sends
    /// no readings, so its speed falls as the oldest reading ages.
    fn rate(&self) -> Option<f64> {
        let &(time, bytes) = self.samples.front()?;
        let elapsed = time.elapsed().as_secs_f64();
        let moved = self.snapshot.bytes.checked_sub(bytes)?;
        if elapsed < 0.5 || self.snapshot.bytes == 0 {
            return None;
        }
        Some(moved as f64 / elapsed)
    }
}

enum CardAction {
    Dismiss,
    Show,
}

enum Status {
    Running {
        rx: mpsc::Receiver<Update>,
        cancel: Arc<AtomicBool>,
    },
    Done {
        duration: Duration,
        failure: Option<Failure>,
        /// The items created in a local folder, for Show.
        shown: Vec<PathBuf>,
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
            samples: VecDeque::new(),
            status: Status::Running { rx, cancel },
        });
    }

    pub fn poll(&mut self) -> Vec<Finished> {
        let mut finished = Vec::new();
        let mut quiet = Vec::new();
        for (index, job) in self.jobs.iter_mut().enumerate() {
            let Status::Running { rx, .. } = &job.status else {
                continue;
            };
            let mut snapshots = Vec::new();
            let result = loop {
                match rx.try_recv() {
                    Ok(Update::Progress(snapshot)) => snapshots.push(snapshot),
                    Ok(Update::Done(snapshot, result)) => {
                        snapshots.push(snapshot);
                        break Some(result);
                    }
                    Err(mpsc::TryRecvError::Empty) => break None,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        break Some(Err(Failure::Error("The transfer was interrupted.".into())));
                    }
                }
            };
            for snapshot in snapshots {
                job.update(snapshot);
            }
            let Some(result) = result else {
                if job.reveal_at.is_some_and(|at| at <= Instant::now()) {
                    job.reveal_at = None;
                    self.open = true;
                }
                continue;
            };
            let hidden = job.reveal_at.take().is_some();
            let (paths, failure) = match result {
                Ok(paths) => (Some(paths), None),
                Err(failure) => (None, Some(failure)),
            };
            if matches!(failure, Some(Failure::Error(_))) {
                // A failure is shown even for a job whose window stayed hidden.
                self.open = true;
            }
            let shown = match (&job.destination, &paths) {
                (Destination::Local(_), Some(paths)) if !matches!(job.kind, Kind::Open) => {
                    paths.clone()
                }
                _ => Vec::new(),
            };
            // A file that opened before its card appeared leaves no trace.
            if hidden && failure.is_none() {
                quiet.push(index);
            }
            job.status = Status::Done {
                duration: job.started.elapsed(),
                failure,
                shown,
            };
            finished.push(Finished {
                kind: job.kind,
                destination: job.destination.clone(),
                paths,
            });
        }
        for index in quiet.into_iter().rev() {
            self.jobs.remove(index);
        }
        if self.jobs.is_empty() {
            self.open = false;
        }
        finished
    }

    /// The combined fraction done of the running jobs, when all of them
    /// know their size.
    fn overall_fraction(&self) -> Option<f32> {
        let (mut done, mut total) = (0u64, 0u64);
        for job in self.jobs.iter().filter(|job| job.running()) {
            let size = job.snapshot.total_bytes.filter(|&total| total > 0)?;
            done += job.snapshot.bytes.min(size);
            total += size;
        }
        if total == 0 {
            return None;
        }
        Some(done as f32 / total as f32)
    }

    pub fn status_button(&mut self, ui: &mut egui::Ui) {
        if self.jobs.is_empty() {
            return;
        }
        let running = self.jobs.iter().filter(|job| job.running()).count();
        let failed = self.jobs.iter().filter(|job| job.failed()).count();
        let label = if running > 0 {
            match self.overall_fraction() {
                Some(fraction) => format!(
                    "Transfers ({running} active · {}%)",
                    (fraction * 100.).floor()
                ),
                None => format!("Transfers ({running} active)"),
            }
        } else if failed > 0 {
            format!("Transfers ({failed} failed)")
        } else {
            "Transfers".into()
        };
        ui.toggle_value(&mut self.open, label);
    }

    /// Draws the window. Returns items to show when the user asks for them.
    pub fn window(&mut self, ctx: &egui::Context) -> Option<Show> {
        if !self.open || self.jobs.is_empty() {
            return None;
        }
        // Running jobs first, then finished ones; the newest first in each.
        let mut order: Vec<usize> = (0..self.jobs.len()).rev().collect();
        order.sort_by_key(|&index| !self.jobs[index].running());
        let running = self.jobs.iter().filter(|job| job.running()).count();
        let any_done = running < self.jobs.len();
        let mut action = None;
        let (mut clear, mut cancel_all) = (false, false);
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
                        for &index in &order {
                            let job = &self.jobs[index];
                            if let Some(chosen) =
                                ui.push_id(index, |ui| transfer_card(ui, job)).inner
                            {
                                action = Some((index, chosen));
                            }
                        }
                    });
                if any_done || running > 1 {
                    ui.add_space(4.);
                    ui.horizontal(|ui| {
                        if any_done {
                            clear = ui.button("Clear finished").clicked();
                        }
                        if running > 1 {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| cancel_all = ui.button("Cancel all").clicked(),
                            );
                        }
                    });
                }
            });
        if cancel_all {
            for job in &self.jobs {
                if let Status::Running { cancel, .. } = &job.status {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        }
        let mut show = None;
        match action {
            Some((index, CardAction::Dismiss)) => {
                self.jobs.remove(index);
            }
            Some((index, CardAction::Show)) => {
                let job = &self.jobs[index];
                if let (Destination::Local(directory), Status::Done { shown, .. }) =
                    (&job.destination, &job.status)
                {
                    show = Some(Show {
                        directory: directory.clone(),
                        paths: shown.clone(),
                    });
                }
            }
            None => {}
        }
        if clear {
            self.jobs.retain(Job::running);
        }
        if self.jobs.is_empty() {
            self.open = false;
        }
        show
    }
}

fn transfer_card(ui: &mut egui::Ui, job: &Job) -> Option<CardAction> {
    let visuals = ui.visuals();
    let mut action = None;
    egui::Frame::new()
        .fill(visuals.faint_bg_color)
        .stroke(visuals.widgets.noninteractive.bg_stroke)
        .corner_radius(8.)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.;
            ui.horizontal(|ui| {
                let title = if job.running() {
                    job.kind.title()
                } else {
                    job.kind.done_title()
                };
                ui.strong(title);
                match &job.status {
                    Status::Done { failure: None, .. } => {
                        ui.weak("· Completed");
                    }
                    Status::Done {
                        failure: Some(Failure::Canceled),
                        ..
                    } => {
                        ui.weak("· Canceled");
                    }
                    Status::Done {
                        failure: Some(Failure::Error(_)),
                        ..
                    } => {
                        ui.colored_label(ui.visuals().error_fg_color, "· Failed");
                    }
                    Status::Running { .. } => {}
                }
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
                        Status::Done { shown, .. } => {
                            if ui
                                .add(egui::Button::new("✕").frame(false))
                                .on_hover_text("Remove from the list")
                                .clicked()
                            {
                                action = Some(CardAction::Dismiss);
                            }
                            if !shown.is_empty()
                                && ui
                                    .button("Show")
                                    .on_hover_text("Open the folder and select the items")
                                    .clicked()
                            {
                                action = Some(CardAction::Show);
                            }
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
                        let percent =
                            fraction.map(|fraction| format!("{}%", (fraction * 100.).floor()));
                        let reserve = if percent.is_some() { 44. } else { 0. };
                        let bar = egui::ProgressBar::new(fraction.unwrap_or(0.0))
                            .desired_width((ui.available_width() - reserve).max(40.))
                            .desired_height(8.)
                            .fill(ui.visuals().selection.bg_fill);
                        ui.add(bar);
                        if let Some(percent) = percent {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| ui.weak(percent),
                            );
                        }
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
                    let mut stats = format!(
                        "{} of {} {} · {bytes}",
                        snapshot.items_done,
                        job.total_items,
                        items(job.total_items)
                    );
                    if !canceling && let Some(rate) = job.rate() {
                        stats.push_str(&format!(" · {}/s", size_label(Some(rate as u64))));
                    }
                    ui.weak(stats);
                    let remaining = snapshot
                        .total_bytes
                        .filter(|&total| total > snapshot.bytes)
                        .zip(job.rate().filter(|&rate| rate >= 1.));
                    if !canceling && let Some((total, rate)) = remaining {
                        let seconds = ((total - snapshot.bytes) as f64 / rate).ceil() as u64;
                        ui.weak(format!(
                            "About {} left",
                            duration_label(Duration::from_secs(seconds))
                        ));
                    }
                    ui.ctx().request_repaint_after(Duration::from_millis(400));
                }
                Status::Done {
                    duration,
                    failure: None,
                    ..
                } => {
                    let amount = if snapshot.bytes > 0 {
                        format!(" · {}", size_label(Some(snapshot.bytes)))
                    } else {
                        String::new()
                    };
                    let seconds = duration.as_secs_f64();
                    let speed = if snapshot.bytes > 0 && seconds >= 1. {
                        format!(
                            " · {}/s",
                            size_label(Some((snapshot.bytes as f64 / seconds) as u64))
                        )
                    } else {
                        String::new()
                    };
                    ui.weak(format!(
                        "{} {}{amount} in {}{speed}",
                        job.total_items,
                        items(job.total_items),
                        duration_label(*duration),
                    ));
                }
                Status::Done {
                    duration,
                    failure: Some(Failure::Canceled),
                    ..
                } => {
                    ui.weak(format!(
                        "{} of {} {} finished · {}",
                        snapshot.items_done,
                        job.total_items,
                        items(job.total_items),
                        duration_label(*duration),
                    ));
                }
                Status::Done {
                    failure: Some(Failure::Error(error)),
                    ..
                } => {
                    let message = ui.colored_label(ui.visuals().error_fg_color, error);
                    crate::style::context_menu(&message, |ui| {
                        if ui.button("Copy message").clicked() {
                            ui.ctx().copy_text(error.clone());
                            ui.close();
                        }
                    });
                }
            }
        });
    action
}

fn items(count: usize) -> &'static str {
    if count == 1 { "item" } else { "items" }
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
            samples: VecDeque::new(),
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

    fn running_job(
        kind: Kind,
        destination: Destination,
        reveal_at: Option<Instant>,
    ) -> (Job, mpsc::Sender<Update>) {
        let (tx, rx) = mpsc::channel();
        let job = Job {
            kind,
            source: "/tmp/a".into(),
            destination,
            total_items: 1,
            started: Instant::now(),
            reveal_at,
            snapshot: Snapshot::new("Preparing…", None),
            samples: VecDeque::new(),
            status: Status::Running {
                rx,
                cancel: Arc::default(),
            },
        };
        (job, tx)
    }

    #[test]
    fn quickly_opened_files_leave_the_list() {
        let mut transfers = Transfers::default();
        let later = Instant::now() + Duration::from_secs(60);
        let (job, tx) = running_job(Kind::Open, Destination::DefaultApp, Some(later));
        transfers.jobs.push(job);
        let done = Snapshot::new("Downloading", Some(10));
        assert!(
            tx.send(Update::Done(done, Ok(vec!["/tmp/a".into()])))
                .is_ok()
        );
        assert_eq!(transfers.poll().len(), 1);
        assert!(transfers.jobs.is_empty());
        assert!(!transfers.open);
    }

    #[test]
    fn local_copies_remember_their_items_for_show() {
        let mut transfers = Transfers::default();
        let (job, tx) = running_job(Kind::Copy, Destination::Local("/tmp".into()), None);
        transfers.jobs.push(job);
        let path = PathBuf::from("/tmp/a");
        let done = Snapshot::new("Copying", None);
        assert!(tx.send(Update::Done(done, Ok(vec![path.clone()]))).is_ok());
        transfers.poll();
        assert!(matches!(
            &transfers.jobs[0].status,
            Status::Done { shown, failure: None, .. } if shown == &vec![path]
        ));
    }

    #[test]
    fn speed_follows_recent_progress_and_restarts_with_a_phase() {
        let (mut job, _tx) = running_job(Kind::Copy, Destination::Local("/tmp".into()), None);
        let start = Instant::now() - Duration::from_secs(10);
        job.samples.push_back((start, 0));
        job.samples
            .push_back((start + Duration::from_secs(5), 1_000));
        job.snapshot.phase = "Copying";
        let mut snapshot = Snapshot::new("Copying", Some(100_000));
        snapshot.bytes = 11_000;
        job.update(snapshot);
        // The slow start is forgotten: 10 kB in the last 5 s, not 11 kB in 10 s.
        assert_eq!(job.samples.len(), 2);
        let rate = job.rate().unwrap_or_default();
        assert!((1900. ..2100.).contains(&rate), "{rate}");
        let mut next = Snapshot::new("Uploading", Some(100));
        next.bytes = 5;
        job.update(next);
        assert_eq!(job.samples.len(), 1);
        assert!(job.rate().is_none());
    }
}
