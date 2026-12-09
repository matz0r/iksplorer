mod filesystem;
mod install;
mod style;
mod terminal;
mod tree;
mod update;
mod usage;

use chrono::{DateTime, Local};
use eframe::egui;
use egui_extras::{Column, TableBuilder};
use filesystem::{Device, Entry};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};

type Listing = Result<Vec<Entry>, String>;
struct Loaded {
    path: PathBuf,
    generation: u64,
    result: Listing,
}

/// The New folder dialog: the name typed so far and the last error.
#[derive(Default)]
struct NewFolder {
    name: String,
    error: Option<String>,
}

struct Explorer {
    current: PathBuf,
    location: String,
    home: PathBuf,
    downloads: PathBuf,
    devices: Vec<Device>,
    cache: HashMap<PathBuf, Listing>,
    pending: HashSet<PathBuf>,
    expanded: HashSet<PathBuf>,
    history: Vec<PathBuf>,
    history_index: usize,
    selected: Option<PathBuf>,
    hidden: bool,
    generation: u64,
    tx: mpsc::Sender<Loaded>,
    rx: mpsc::Receiver<Loaded>,
    message: Option<String>,
    /// Show the Install button (running from a download, not the installed copy).
    offer_install: bool,
    /// Error window: title and message (failed Install or Update).
    error: Option<(&'static str, String)>,
    /// Running from the installed copy: the only one that offers updates.
    update_eligible: bool,
    update: update::Settings,
    updating: bool,
    update_rx: Option<mpsc::Receiver<update::Msg>>,
    new_folder: Option<NewFolder>,
    /// The Disk usage window and its scan, while it is open.
    usage: Option<usage::Scan>,
}

impl Explorer {
    fn new() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let (tx, rx) = mpsc::channel();
        let update_eligible = update::eligible();
        // A downloaded copy neither reads nor changes the update settings.
        let update = if update_eligible {
            update::Settings::load()
        } else {
            Default::default()
        };
        let mut app = Self {
            downloads: filesystem::downloads(&home),
            devices: filesystem::devices(),
            current: home.clone(),
            location: home.to_string_lossy().into(),
            home: home.clone(),
            cache: HashMap::new(),
            pending: HashSet::new(),
            expanded: HashSet::new(),
            history: vec![home],
            history_index: 0,
            selected: None,
            hidden: false,
            generation: 0,
            tx,
            rx,
            message: None,
            offer_install: install::available(),
            error: None,
            update_eligible,
            update,
            updating: false,
            update_rx: None,
            new_folder: None,
            usage: None,
        };
        app.expand_current();
        app
    }

    /// Starts at `start` (a folder given on the command line) and, in the
    /// installed copy with the setting on, checks for updates at most once a day.
    fn start(ctx: &egui::Context, start: Option<PathBuf>) -> Self {
        let mut app = Self::new();
        if let Some(path) = start {
            let path = if path.is_absolute() {
                path
            } else {
                std::env::current_dir().unwrap_or_default().join(path)
            };
            app.navigate(normalize(&path), true);
        }
        if app.update_eligible
            && app.update.check
            && update::due(app.update.last_check, update::now())
        {
            app.update_rx = Some(update::check(ctx));
        }
        app
    }

    /// Installs, then continues in the installed copy at the same folder.
    fn install(&mut self, ctx: &egui::Context) {
        let open = self.current.clone();
        match install::install().and_then(|t| install::launch(&t, &open)) {
            Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(e) => self.error = Some(("Install failed", e)),
        }
    }

    /// Downloads and installs `version` in the background.
    fn start_update(&mut self, ctx: &egui::Context, version: semver::Version) {
        self.updating = true;
        self.update_rx = Some(update::install(ctx, version, self.current.clone()));
    }

    /// Handles the result of an update check or installation.
    fn poll_update(&mut self, ctx: &egui::Context) {
        use update::Msg;
        let Some(msg) = self.update_rx.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return;
        };
        self.update_rx = None;
        match msg {
            Msg::Checked(latest) => {
                self.update.last_check = update::now();
                self.update.latest = latest;
                self.update.save();
            }
            // The installed copy opens its own window.
            Msg::Installed => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Msg::Failed(e) => {
                self.updating = false;
                self.error = Some(("Update failed", e));
            }
        }
    }

    /// Right end of the toolbar, laid out right to left: Settings, Update,
    /// the theme and hidden files switches.
    fn right_buttons(&mut self, ui: &mut egui::Ui) {
        let settings = style::icon_button(ui, style::SETTINGS, true, "Settings");
        egui::Popup::menu(&settings)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| self.settings_menu(ui));
        if self.updating {
            ui.weak("Updating…");
            ui.spinner();
        } else if let Some(version) = self.update.offered().cloned() {
            let button = style::icon_and_text(ui, style::UPDATE, &format!("Update to {version}"));
            if ui
                .add(button.selected(true))
                .on_hover_text("Download it from GitHub, install it and restart")
                .clicked()
            {
                self.start_update(ui.ctx(), version);
            }
        }
        ui.separator();
        style::theme_buttons(ui);
        ui.separator();
        if style::toggle_button(
            ui,
            style::PIE_CHART,
            self.usage.is_some(),
            "Disk usage of this folder",
        )
        .clicked()
        {
            self.usage = match self.usage {
                Some(_) => None,
                None => Some(usage::Scan::start(ui.ctx(), self.current.clone())),
            };
        }
        ui.separator();
        if style::toggle_button(ui, style::HIDDEN, self.hidden, "Show hidden files (Ctrl+H)")
            .clicked()
        {
            self.hidden = !self.hidden;
            self.refresh();
        }
    }

    /// The Settings menu: update check, desktop integration and the version.
    fn settings_menu(&mut self, ui: &mut egui::Ui) {
        ui.weak("Updates");
        if self.update_eligible {
            self.update_settings(ui);
        } else {
            ui.label("Only the installed copy checks for updates.");
        }

        ui.separator();
        ui.weak("Desktop integration");
        if self.offer_install {
            let (label, tooltip) = if install::has_installed_copy() {
                (
                    "Update installation",
                    "Replace the installed copy with this version",
                )
            } else {
                (
                    "Install for this user",
                    "Install in your user folder and application menu, \
                     so you can delete this download",
                )
            };
            let button = style::icon_and_text(ui, style::INSTALL, label);
            if ui.add(button).on_hover_text(tooltip).clicked() {
                self.install(ui.ctx());
                ui.close();
            }
        } else if let Ok(path) = install::installed_exe() {
            ui.label(format!("Installed in {}", path.display()));
        }

        ui.separator();
        ui.weak(format!("iksplorer {}", env!("CARGO_PKG_VERSION")));
    }

    /// "Check for updates" switch and its status (installed copy only).
    fn update_settings(&mut self, ui: &mut egui::Ui) {
        let changed = ui
            .checkbox(&mut self.update.check, "Check for updates once a day")
            .on_hover_text(
                "Looks for a new version on GitHub when iksplorer starts. \
                 Nothing is installed without your click.",
            )
            .changed();
        if changed {
            self.update.save();
            // Turning it on checks right away; off cancels a running check.
            self.update_rx = (self.update.check && !self.updating).then(|| update::check(ui.ctx()));
        }
        if !self.update.check || self.updating {
            return;
        }
        if self.update_rx.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Checking…");
            });
        } else if let Some(version) = self.update.offered() {
            ui.label(format!("Version {version} is available."));
        } else if self.update.last_check > 0 {
            ui.weak("iksplorer is up to date.");
        }
    }

    fn error_window(&mut self, ctx: &egui::Context) {
        let Some((title, error)) = &self.error else {
            return;
        };
        let mut open = true;
        egui::Window::new(*title)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(error);
            });
        if !open {
            self.error = None;
        }
    }

    /// Back, Forward, Up and Refresh, then the actions on the current folder.
    fn navigation_buttons(&mut self, ui: &mut egui::Ui) {
        if style::icon_button(ui, style::BACK, self.history_index > 0, "Back").clicked() {
            self.history_index -= 1;
            self.navigate(self.history[self.history_index].clone(), false);
        }
        let forward = self.history_index + 1 < self.history.len();
        if style::icon_button(ui, style::FORWARD, forward, "Forward").clicked() {
            self.history_index += 1;
            self.navigate(self.history[self.history_index].clone(), false);
        }
        let parent = self.current.parent().map(Path::to_path_buf);
        if style::icon_button(ui, style::UP, parent.is_some(), "Parent folder").clicked()
            && let Some(parent) = parent
        {
            self.navigate(parent, true);
        }
        if style::icon_button(ui, style::REFRESH, true, "Refresh (F5)").clicked() {
            self.refresh();
        }
        ui.separator();
        if style::icon_button(ui, style::NEW_FOLDER, true, "New folder (Ctrl+Shift+N)").clicked() {
            self.new_folder = Some(NewFolder::default());
        }
        if style::icon_button(ui, style::TERMINAL, true, "Open a terminal here").clicked() {
            self.open_terminal();
        }
        ui.separator();
    }

    fn open_terminal(&mut self) {
        if let Err(e) = terminal::open(&self.current) {
            self.message = Some(e);
        }
    }

    /// The Disk usage window; it follows the current folder.
    fn usage_window(&mut self, ctx: &egui::Context) {
        let Some(scan) = &mut self.usage else {
            return;
        };
        if scan.dir != self.current {
            *scan = usage::Scan::start(ctx, self.current.clone());
        }
        let (navigate, open) = usage::window(ctx, scan);
        if !open {
            self.usage = None;
        } else if let Some(path) = navigate {
            self.navigate(path, true);
        }
    }

    /// Asks for a name and creates the folder in the current directory.
    fn new_folder_window(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.new_folder else {
            return;
        };
        let mut open = true;
        let mut create = false;
        let mut cancel = false;
        egui::Window::new("New folder")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.weak(format!("In {}", self.current.display()));
                let field = ui.add(
                    egui::TextEdit::singleline(&mut dialog.name)
                        .hint_text("Folder name")
                        .desired_width(300.),
                );
                if !field.has_focus() && !field.lost_focus() {
                    field.request_focus();
                }
                if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    create = true;
                }
                if field.changed() {
                    dialog.error = None;
                }
                if let Some(error) = &dialog.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.add_space(4.);
                ui.horizontal(|ui| {
                    create |= ui
                        .add_enabled(!dialog.name.trim().is_empty(), egui::Button::new("Create"))
                        .clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if !open || cancel || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.new_folder = None;
            return;
        }
        if create {
            match filesystem::create_directory(&self.current, &dialog.name) {
                Ok(path) => {
                    self.new_folder = None;
                    self.refresh();
                    self.selected = Some(path);
                }
                Err(e) => dialog.error = Some(e),
            }
        }
    }

    fn expand_current(&mut self) {
        for path in self.current.ancestors() {
            self.expanded.insert(path.into());
        }
    }

    fn navigate(&mut self, path: PathBuf, record: bool) {
        if self.current == path {
            self.expand_current();
            return;
        }
        if record {
            self.history.truncate(self.history_index + 1);
            self.history.push(path.clone());
            self.history_index = self.history.len() - 1;
        }
        self.current = path;
        self.location = self.current.to_string_lossy().into();
        self.selected = None;
        self.message = None;
        self.expand_current();
    }

    fn request(&mut self, path: &Path, ctx: &egui::Context) {
        if self.cache.contains_key(path) || !self.pending.insert(path.into()) {
            return;
        }
        let path = path.to_path_buf();
        let hidden = self.hidden;
        let generation = self.generation;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let result = filesystem::read_directory(&path, hidden).map_err(|e| e.to_string());
            let _ = tx.send(Loaded {
                path,
                generation,
                result,
            });
            ctx.request_repaint();
        });
    }

    fn refresh(&mut self) {
        self.generation += 1;
        self.cache.clear();
        self.pending.clear();
        self.devices = filesystem::devices();
    }

    /// A root folder in the left pane (favorite or device) and its subtree.
    fn tree_root(&mut self, ui: &mut egui::Ui, path: &Path, label: &str, kind: tree::Kind) {
        self.tree(ui, path, label, kind, 0, &mut Vec::new(), true);
    }

    /// A folder in the left pane and, if expanded, its subfolders.
    /// `ancestors_last` holds, for each ancestor below the root, whether it is
    /// the last of its siblings: its connector line ends there.
    #[allow(clippy::too_many_arguments)]
    fn tree(
        &mut self,
        ui: &mut egui::Ui,
        path: &Path,
        label: &str,
        kind: tree::Kind,
        depth: usize,
        ancestors_last: &mut Vec<bool>,
        last: bool,
    ) {
        let open = self.expanded.contains(path);
        if open {
            self.request(path, ui.ctx());
        }
        let listing = open.then(|| self.cache.get(path).cloned()).flatten();
        let folders: Option<Vec<Entry>> = match &listing {
            Some(Ok(entries)) => Some(entries.iter().filter(|e| e.directory).cloned().collect()),
            _ => None,
        };
        let row = tree::show(
            ui,
            &tree::Row {
                label,
                kind,
                depth,
                ancestors_last,
                last,
                open,
                selected: self.current == path,
            },
        );
        row.response.on_hover_text(path.display().to_string());
        if row.toggle {
            if open {
                self.expanded.remove(path);
            } else {
                self.expanded.insert(path.into());
            }
        }
        if row.navigate {
            self.navigate(path.into(), true);
        }
        if !open {
            return;
        }
        // The children of a root have no line to their parent's level.
        if depth > 0 {
            ancestors_last.push(last);
        }
        match (folders, listing) {
            // Expansion is explicit, never recursively traverses symlinks by itself.
            (Some(folders), _) if depth < 64 => {
                for (i, entry) in folders.iter().enumerate() {
                    self.tree(
                        ui,
                        &entry.path,
                        &entry.name,
                        tree::Kind::Folder,
                        depth + 1,
                        ancestors_last,
                        i + 1 == folders.len(),
                    );
                }
            }
            (_, Some(Err(error))) => {
                tree::note(ui, depth + 1, "Unavailable").on_hover_text(error);
            }
            (_, None) => {
                tree::note(ui, depth + 1, "Loading…");
            }
            _ => {}
        }
        if depth > 0 {
            ancestors_last.pop();
        }
    }

    fn open_file(&mut self, path: &Path) {
        match std::process::Command::new("xdg-open").arg(path).spawn() {
            Ok(mut child) => {
                thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(error) => {
                self.message = Some(format!("Could not open file: {error}"));
            }
        }
    }
}

impl eframe::App for Explorer {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        while let Ok(loaded) = self.rx.try_recv() {
            if loaded.generation == self.generation {
                self.pending.remove(&loaded.path);
                self.cache.insert(loaded.path, loaded.result);
            }
        }
        self.request(&self.current.clone(), ui.ctx());
        let ctx = ui.ctx().clone();
        self.poll_update(&ctx);
        self.error_window(&ctx);
        self.new_folder_window(&ctx);
        self.usage_window(&ctx);
        if ctx.input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::N)) {
            self.new_folder = Some(NewFolder::default());
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F5)) {
            self.refresh();
        }
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::H)) {
            self.hidden = !self.hidden;
            self.refresh();
        }
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(6.);
            ui.horizontal(|ui| {
                self.navigation_buttons(ui);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.right_buttons(ui);
                    let location = ui.add(
                        egui::TextEdit::singleline(&mut self.location)
                            .desired_width(ui.available_width())
                            .margin(egui::vec2(8., 6.)),
                    );
                    if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::L)) {
                        location.request_focus();
                    }
                    if location.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let input = self.location.trim();
                        let path = if input == "~" {
                            self.home.clone()
                        } else if let Some(relative) = input.strip_prefix("~/") {
                            self.home.join(relative)
                        } else {
                            let path = PathBuf::from(input);
                            if path.is_absolute() {
                                path
                            } else {
                                self.current.join(path)
                            }
                        };
                        self.navigate(normalize(&path), true);
                    }
                });
            });
            ui.add_space(6.);
        });
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(Ok(entries)) = self.cache.get(&self.current) {
                    let folders = entries.iter().filter(|e| e.directory).count();
                    ui.weak(format!(
                        "{folders} folders · {} files",
                        entries.len() - folders
                    ));
                }
                if let Some(message) = &self.message {
                    ui.colored_label(ui.visuals().error_fg_color, message);
                }
            });
        });
        egui::Panel::left("navigation")
            .default_size(260.)
            .min_size(180.)
            .resizable(true)
            .show(ui, |ui| {
                egui::ScrollArea::both()
                    .id_salt("tree-scroll")
                    .show(ui, |ui| {
                        // Rows touch, so connector lines are continuous.
                        ui.spacing_mut().item_spacing.y = 0.;
                        ui.add_space(12.);
                        tree::heading(ui, "FAVORITES");
                        self.tree_root(ui, &self.home.clone(), "Home", tree::Kind::Home);
                        self.tree_root(
                            ui,
                            &self.downloads.clone(),
                            "Downloads",
                            tree::Kind::Folder,
                        );
                        ui.add_space(16.);
                        tree::heading(ui, "DEVICES");
                        for device in self.devices.clone() {
                            self.tree_root(ui, &device.path, &device.name, tree::Kind::Drive);
                        }
                        ui.add_space(8.);
                    });
            });
        egui::CentralPanel::default().show(ui, |ui| {
            // The folder's path is in the location bar: no heading here.
            ui.add_space(4.);
            match self.cache.get(&self.current).cloned() {
                None => {
                    ui.spinner();
                    ui.label("Reading directory…");
                }
                Some(Err(error)) => {
                    ui.colored_label(ui.visuals().error_fg_color, "Unable to read this directory");
                    ui.label(error);
                    if ui.button("Retry").clicked() {
                        self.refresh();
                    }
                }
                Some(Ok(entries)) => {
                    if entries.is_empty() {
                        ui.weak("This directory is empty.");
                    }
                    let mut navigate = None;
                    let mut open = None;
                    // Rows are clicked as a whole: no text selection, and so
                    // no text cursor, on their labels.
                    ui.style_mut().interaction.selectable_labels = false;
                    // One fixed id: the column widths are the same in every
                    // folder, and are saved with the window state on exit.
                    TableBuilder::new(ui)
                        .id_salt("file-list")
                        .sense(egui::Sense::click())
                        .striped(true)
                        .resizable(true)
                        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                        .column(Column::remainder().at_least(180.))
                        .column(Column::initial(90.).at_least(65.))
                        .column(Column::initial(140.).at_least(90.))
                        .column(Column::initial(170.).at_least(150.))
                        .header(28., |mut header| {
                            for (title, right) in [
                                ("Name", false),
                                ("Size", true),
                                ("Type", false),
                                ("Last modified", true),
                            ] {
                                header.col(|ui| {
                                    if right {
                                        right_aligned(ui, |ui| ui.strong(title));
                                    } else {
                                        ui.strong(title);
                                    }
                                });
                            }
                        })
                        .body(|body| {
                            body.rows(28., entries.len(), |mut row| {
                                let entry = &entries[row.index()];
                                row.set_selected(self.selected.as_ref() == Some(&entry.path));
                                row.col(|ui| {
                                    ui.add_space(2.);
                                    tree::icon(
                                        ui,
                                        if entry.directory {
                                            tree::Kind::Folder
                                        } else {
                                            tree::Kind::File(tree::FileType::of(&entry.path))
                                        },
                                    );
                                    ui.add_space(4.);
                                    ui.label(&entry.name)
                                        .on_hover_text(entry.path.display().to_string());
                                });
                                row.col(|ui| {
                                    number(ui, filesystem::size_label(entry.size));
                                });
                                row.col(|ui| {
                                    secondary(ui, &entry.kind);
                                });
                                row.col(|ui| {
                                    number(
                                        ui,
                                        entry
                                            .modified
                                            .map(|time| {
                                                DateTime::<Local>::from(time)
                                                    .format("%Y-%m-%d %H:%M")
                                                    .to_string()
                                            })
                                            .unwrap_or_else(|| "—".into()),
                                    );
                                });
                                let response = row.response();
                                if response.clicked() {
                                    self.selected = Some(entry.path.clone());
                                    if entry.directory {
                                        navigate = Some(entry.path.clone());
                                    }
                                }
                                if response.double_clicked() && !entry.directory {
                                    open = Some(entry.path.clone());
                                }
                            });
                        });
                    if let Some(path) = navigate {
                        self.navigate(path, true);
                    }
                    if let Some(path) = open {
                        self.open_file(&path);
                    }
                }
            }
        });
    }
}

/// Lays out `add` against the right edge of a table cell, clear of the next
/// column's text.
fn right_aligned<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.add_space(10.);
        add(ui)
    })
    .inner
}

/// A size or date in the file list: right-aligned, in the text color. The
/// UI font's digits all have the same width, so they line up from row to row.
fn number(ui: &mut egui::Ui, text: impl Into<String>) {
    let text = text.into();
    right_aligned(ui, |ui| ui.label(text));
}

/// Less prominent text in the file list (size, type, date); in a selected
/// row, the row's text color.
fn secondary(ui: &mut egui::Ui, text: impl Into<String>) {
    let color = match ui.visuals().override_text_color {
        Some(color) => color,
        None => ui.visuals().weak_text_color(),
    };
    ui.label(egui::RichText::new(text).color(color));
}

fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                result.pop();
            }
            std::path::Component::CurDir => {}
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// assets/icon.svg rendered as a PNG: the window icon, so a copy run
/// from the download shows it too, not only the installed one.
/// 128 px: X11 drops a 256 px icon (too big for winit's request), leaving none.
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

fn window_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(ICON_PNG).expect("assets/icon.png is a valid PNG")
}

fn main() -> eframe::Result {
    if std::env::args().any(|a| a == "--version") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // Same as the Install button, without starting the installed copy.
    if std::env::args().any(|a| a == "--install") {
        match install::install() {
            Ok(target) => println!("Installed {}", target.display()),
            Err(e) => {
                eprintln!("iksplorer: {e}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    if std::env::args().any(|a| a == "--update") {
        match update::update_now() {
            Ok(Some(version)) => println!("Updated to {version}"),
            Ok(None) => println!("{} is up to date", env!("CARGO_PKG_VERSION")),
            Err(e) => {
                eprintln!("iksplorer: {e}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    // Optional start folder, e.g. from "Open with" or after Install/Update.
    let start = std::env::args_os().nth(1).map(PathBuf::from);
    eframe::run_native(
        "iksplorer",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("iksplorer")
                .with_app_id("iksplorer")
                .with_inner_size([1120., 720.])
                .with_min_inner_size([760., 420.])
                .with_icon(window_icon()),
            ..Default::default()
        },
        Box::new(|cc| {
            style::setup(&cc.egui_ctx);
            Ok(Box::new(Explorer::start(&cc.egui_ctx, start)))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn navigation_expands_ancestors_and_handles_history_branches() {
        let mut app = Explorer::new();
        app.navigate(PathBuf::from("/tmp/parent/child"), true);
        for path in ["/", "/tmp", "/tmp/parent", "/tmp/parent/child"] {
            assert!(app.expanded.contains(Path::new(path)));
        }
        app.history_index = 0;
        app.navigate(app.history[0].clone(), false);
        app.navigate(PathBuf::from("/var"), true);
        assert_eq!(app.history.len(), 2);
        assert_eq!(app.history[1], PathBuf::from("/var"));
    }
    #[test]
    fn refresh_invalidates_pending_results() {
        let mut app = Explorer::new();
        app.pending.insert(PathBuf::from("/tmp"));
        app.refresh();
        assert_eq!(app.generation, 1);
        assert!(app.pending.is_empty());
    }
    #[test]
    fn window_icon_decodes() {
        let icon = window_icon();
        assert_eq!((icon.width, icon.height), (128, 128));
    }
    #[test]
    fn location_normalization_stays_at_root() {
        assert_eq!(
            normalize(Path::new("/tmp/../var/./log")),
            PathBuf::from("/var/log")
        );
        assert_eq!(normalize(Path::new("/../../")), PathBuf::from("/"));
    }
}
