mod config;
mod fileops;
mod filesystem;
mod icons;
mod install;
mod mime;
mod network;
mod search;
mod selection;
mod style;
mod terminal;
mod transfers;
mod tree;
mod update;
mod usage;

use chrono::{DateTime, Local};
use eframe::egui;
use egui_extras::{Column, TableBuilder};
use filesystem::{Device, Entry};
use selection::Selection;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};

type Listing = Result<Vec<Entry>, String>;
/// What a paste or extraction made, or why it failed.
type JobResult = Result<Vec<PathBuf>, String>;
struct Loaded {
    path: PathBuf,
    generation: u64,
    result: Listing,
}

/// The icon picker of a folder's Properties.
struct IconPicker {
    folder: PathBuf,
    /// 0: iksplorer's own, then the theme's categories.
    category: usize,
    search: String,
    /// A running "From file…" dialog: the chosen file, or None if cancelled.
    browse: Option<mpsc::Receiver<Result<Option<PathBuf>, String>>>,
    error: Option<String>,
}

/// What a folder icon is, for people: "Theme icon folder-music".
fn icon_label(icon: &tree::FolderIcon) -> String {
    match icon {
        tree::FolderIcon::Emblem(emblem) => emblem.label().into(),
        tree::FolderIcon::Theme(name) => format!("Theme icon {name}"),
        tree::FolderIcon::File(path) => path.display().to_string(),
    }
}

/// An icon in the picker's grid.
#[derive(Clone, Copy)]
enum PickerItem {
    Emblem(tree::Emblem),
    Theme(&'static icons::Icon),
}

impl PickerItem {
    fn icon(self) -> tree::FolderIcon {
        match self {
            PickerItem::Emblem(emblem) => tree::FolderIcon::Emblem(emblem),
            PickerItem::Theme(icon) => tree::FolderIcon::Theme(icon.name.clone()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            PickerItem::Emblem(emblem) => emblem.label(),
            PickerItem::Theme(icon) => &icon.name,
        }
    }
}

/// Asks for an image file with the desktop's file dialog (zenity).
fn browse_for_image(ctx: &egui::Context) -> mpsc::Receiver<Result<Option<PathBuf>, String>> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    thread::spawn(move || {
        let result = std::process::Command::new("zenity")
            .args([
                "--file-selection",
                "--title=Choose an icon",
                "--file-filter=Images | *.png *.svg *.jpg *.jpeg *.PNG *.SVG *.JPG *.JPEG",
                "--file-filter=All files | *",
            ])
            .output()
            .map_err(|e| format!("Can't open the file dialog (zenity): {e}"))
            .map(|output| {
                let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
                (output.status.success() && !path.is_empty()).then(|| PathBuf::from(path))
            });
        let _ = tx.send(result);
        ctx.request_repaint();
    });
    rx
}

/// The Properties window: which entry, and the last error changing it.
struct Properties {
    path: PathBuf,
    error: Option<String>,
}

/// The New folder dialog: the name typed so far and the last error.
#[derive(Default)]
struct NewFolder {
    name: String,
    error: Option<String>,
}

#[derive(Clone)]
enum RenameTarget {
    Local { path: PathBuf, directory: bool },
    Smb(network::RenameEntry),
}

impl RenameTarget {
    fn is_directory(&self) -> bool {
        match self {
            Self::Local { directory, .. } => *directory,
            Self::Smb(entry) => entry.directory,
        }
    }
}

struct RenameDialog {
    target: RenameTarget,
    original: String,
    name: String,
    focus: bool,
    error: Option<String>,
    pending: Option<mpsc::Receiver<Result<(), String>>>,
}

impl RenameDialog {
    fn new(target: RenameTarget) -> Self {
        let original = match &target {
            RenameTarget::Local { path, .. } => {
                path.file_name().unwrap_or_default().to_string_lossy()
            }
            RenameTarget::Smb(entry) => String::from_utf8_lossy(&entry.name),
        }
        .into_owned();
        Self {
            target,
            name: original.clone(),
            original,
            focus: true,
            error: None,
            pending: None,
        }
    }

    fn submit(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let target = self.target.clone();
        let name = self.name.clone();
        thread::spawn(move || {
            let result = match target {
                RenameTarget::Local { path, .. } => fileops::rename(&path, &name),
                RenameTarget::Smb(entry) => entry.rename(&name),
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.pending = Some(rx);
        self.error = None;
    }

    fn show(&mut self, ctx: &egui::Context) -> bool {
        let busy = self.pending.is_some();
        let modal = egui::Modal::new(egui::Id::unique("rename-entry")).show(ctx, |ui| {
            ui.heading("Rename");
            let mut field = ui
                .add_enabled_ui(!busy, |ui| {
                    egui::TextEdit::singleline(&mut self.name)
                        .hint_text("New name")
                        .desired_width(300.)
                        .show(ui)
                })
                .inner;
            if std::mem::take(&mut self.focus) {
                field.response.request_focus();
                let selection = if self.target.is_directory() {
                    self.name.as_str()
                } else {
                    fileops::split_extension(&self.name).0
                };
                field
                    .state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(selection.chars().count()),
                    )));
                field.state.store(ctx, field.response.id);
            }
            if field.response.changed() {
                self.error = None;
            }
            if let Some(error) = &self.error {
                ui.add(
                    egui::Label::new(egui::RichText::new(error).color(ui.visuals().error_fg_color))
                        .wrap(),
                );
            }
            let pressed_enter = field.response.lost_focus()
                && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let can_rename = !busy && !self.name.is_empty() && self.name != self.original;
            let mut answer = Answer::None;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(can_rename, egui::Button::new("Rename"))
                    .clicked()
                    || (can_rename && pressed_enter)
                {
                    answer = Answer::Confirm;
                }
                if ui.add_enabled(!busy, egui::Button::new("Cancel")).clicked() {
                    answer = Answer::Cancel;
                }
                if busy {
                    ui.spinner();
                }
            });
            answer
        });
        if !busy && (modal.should_close() || modal.inner == Answer::Cancel) {
            return false;
        }
        if modal.inner == Answer::Confirm {
            self.submit(ctx);
        }
        true
    }
}

/// The Add to zip dialog: what to pack, the file name and the last error.
struct ZipDialog {
    paths: Vec<PathBuf>,
    name: String,
    error: Option<String>,
}

/// What a name dialog's buttons and keys asked for.
#[derive(PartialEq)]
enum Answer {
    None,
    Confirm,
    Cancel,
}

/// A small window that asks for a name: `info` above the field, `button`
/// to confirm (also Enter), Cancel or Esc to close.
fn name_dialog(
    ctx: &egui::Context,
    title: &str,
    info: &str,
    hint: &str,
    button: &str,
    name: &mut String,
    error: &mut Option<String>,
) -> Answer {
    let mut open = true;
    let mut answer = Answer::None;
    egui::Window::new(title)
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.weak(info);
            let field = ui.add(
                egui::TextEdit::singleline(name)
                    .hint_text(hint)
                    .desired_width(300.),
            );
            if !field.has_focus() && !field.lost_focus() {
                field.request_focus();
            }
            if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                answer = Answer::Confirm;
            }
            if field.changed() {
                *error = None;
            }
            if let Some(error) = error {
                ui.colored_label(ui.visuals().error_fg_color, error.as_str());
            }
            ui.add_space(4.);
            // At the right edge of the field: Cancel, then the confirming
            // button (laid out from the right, so added first). As wide as
            // the field, so the window doesn't grow to fit the layout.
            let width = field.rect.width();
            let layout = egui::Layout::right_to_left(egui::Align::Center);
            ui.allocate_ui_with_layout(egui::vec2(width, 0.), layout, |ui| {
                if ui
                    .add_enabled(!name.trim().is_empty(), egui::Button::new(button))
                    .clicked()
                {
                    answer = Answer::Confirm;
                }
                if ui.button("Cancel").clicked() {
                    answer = Answer::Cancel;
                }
            });
        });
    if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        answer = Answer::Cancel;
    }
    answer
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
    selected: Selection,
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
    rename: Option<RenameDialog>,
    zip: Option<ZipDialog>,
    properties: Option<Properties>,
    picker: Option<IconPicker>,
    /// Icons of folders: chosen ones, saved in the config file.
    folder_icons: config::FolderIcons,
    /// Favorite folders in the left pane, saved in the config file.
    favorites: config::Favorites,
    shares: network::Shares,
    /// The Disk usage window and its scan, while it is open.
    usage: Option<usage::Scan>,
    /// Scroll the tree to the open folder once its row is shown.
    reveal: bool,
    /// The search field's text; a search runs while it isn't blank.
    search_text: String,
    search: Option<search::Search>,
    /// Files and folders copied or cut, for Paste.
    clipboard: Vec<PathBuf>,
    /// The clipboard was cut: Paste moves instead of copying.
    cut: bool,
    transfers: transfers::Transfers,
    /// Running archive and trash operations: what they do, and their result (the
    /// new paths).
    jobs: Vec<(String, mpsc::Receiver<JobResult>)>,
    /// Errors from programs started in the background (opening a file,
    /// running a program).
    errors_tx: mpsc::Sender<String>,
    errors_rx: mpsc::Receiver<String>,
}

impl Explorer {
    fn new() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let (tx, rx) = mpsc::channel();
        let (errors_tx, errors_rx) = mpsc::channel();
        let update_eligible = update::eligible();
        // A downloaded copy neither reads nor changes the update settings.
        let update = if update_eligible {
            update::Settings::load()
        } else {
            Default::default()
        };
        let mut app = Self {
            downloads: filesystem::downloads(&home),
            devices: filesystem::parse_devices(""),
            current: home.clone(),
            location: home.to_string_lossy().into(),
            home: home.clone(),
            cache: HashMap::new(),
            pending: HashSet::new(),
            expanded: HashSet::new(),
            history: vec![home.clone()],
            history_index: 0,
            selected: Selection::default(),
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
            rename: None,
            zip: None,
            properties: None,
            picker: None,
            folder_icons: config::FolderIcons::load(filesystem::downloads(&home)),
            favorites: config::Favorites::load(home.clone(), filesystem::downloads(&home)),
            shares: network::Shares::load(),
            usage: None,
            reveal: true,
            search_text: String::new(),
            search: None,
            clipboard: Vec::new(),
            cut: false,
            transfers: transfers::Transfers::default(),
            jobs: Vec::new(),
            errors_tx,
            errors_rx,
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
        app.shares.mount_on_startup(ctx);
        thread::spawn(network::sweep_opened_copies);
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
        if self.shares.browsing_host() {
            return;
        }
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

    /// Details of a file or folder: name and path, type, size, dates, an
    /// Executable switch for files, and owner, group and permissions. Read again every frame, so it stays true.
    fn properties_window(&mut self, ctx: &egui::Context) {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let Some(properties) = &mut self.properties else {
            return;
        };
        let path = properties.path.clone();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let meta = std::fs::symlink_metadata(&path);
        let target = std::fs::metadata(&path).ok();
        let mut open = true;
        let mut changed = false;
        let mut open_picker = false;
        egui::Window::new(format!("{name} – Properties"))
            .id(egui::Id::unique("properties"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.set_min_width(480.);
                let Ok(meta) = &meta else {
                    ui.colored_label(ui.visuals().error_fg_color, "This no longer exists.");
                    return;
                };
                let entry = filesystem::entry(path.clone(), name.clone());
                let date = |time: std::io::Result<std::time::SystemTime>| {
                    time.map(|t| {
                        DateTime::<Local>::from(t)
                            .format("%Y-%m-%d %H:%M:%S")
                            .to_string()
                    })
                    .unwrap_or_else(|_| "Unknown".into())
                };
                let info = target.as_ref().unwrap_or(meta);
                let mode = info.permissions().mode();
                let mut new_mode = None;
                // Checkboxes with a visible box on the window background.
                let visuals = ui.visuals_mut();
                visuals.widgets.inactive.bg_fill = visuals.extreme_bg_color;
                visuals.widgets.inactive.bg_stroke =
                    egui::Stroke::new(1., visuals.weak_text_color());
                egui::Grid::new("properties-grid")
                    .num_columns(2)
                    .spacing([16., 8.])
                    .show(ui, |ui| {
                        ui.weak("Name");
                        ui.strong(&name);
                        ui.end_row();
                        ui.weak("Location");
                        // Selectable, to copy it.
                        ui.add(egui::Label::new(path.display().to_string()).wrap());
                        ui.end_row();
                        ui.weak("Type");
                        ui.label(&entry.kind);
                        ui.end_row();
                        if info.is_dir() {
                            ui.weak("Icon");
                            let current = self.folder_icons.get(&path);
                            ui.horizontal(|ui| {
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::Vec2::splat(34.),
                                    egui::Sense::hover(),
                                );
                                tree::paint_folder(ui, rect.center(), 32., &current, false);
                                if ui.button("Choose…").clicked() {
                                    open_picker = true;
                                }
                                ui.weak(icon_label(&current));
                            });
                            ui.end_row();
                        }
                        if info.is_file() {
                            ui.weak("Size");
                            let bytes = info.len();
                            ui.label(format!(
                                "{} ({} bytes)",
                                filesystem::size_label(Some(bytes)),
                                group_digits(bytes)
                            ));
                            ui.end_row();
                        }
                        ui.weak("Created");
                        ui.label(date(info.created()));
                        ui.end_row();
                        ui.weak("Modified");
                        ui.label(date(info.modified()));
                        ui.end_row();
                        if info.is_file() {
                            ui.weak("Program");
                            let mut executable = mode & 0o111 != 0;
                            if ui
                                .checkbox(&mut executable, "Executable")
                                .on_hover_text("Allow running this file as a program")
                                .changed()
                            {
                                // Like chmod +x: execute where reading is
                                // allowed; off for everyone when cleared.
                                new_mode = Some(if executable {
                                    mode | (mode & 0o444) >> 2
                                } else {
                                    mode & !0o111
                                });
                            }
                            ui.end_row();
                        }
                    });

                ui.add_space(6.);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.strong("Permissions");
                    ui.weak(format!(
                        "{}  ({:o})",
                        filesystem::mode_string(mode),
                        mode & 0o7777
                    ));
                });
                ui.add_space(2.);
                let execute = if info.is_dir() { "Open" } else { "Execute" };
                egui::Grid::new("permissions-grid")
                    .num_columns(4)
                    .spacing([20., 6.])
                    .show(ui, |ui| {
                        ui.label("");
                        for title in ["Read", "Write", execute] {
                            ui.weak(title);
                        }
                        ui.end_row();
                        let owner = format!("Owner ({})", filesystem::user_name(meta.uid()));
                        let group = format!("Group ({})", filesystem::group_name(meta.gid()));
                        for (who, shift) in [(owner, 6), (group, 3), ("Others".into(), 0)] {
                            ui.label(who);
                            for bit in [4, 2, 1] {
                                let flag = bit << shift;
                                let mut on = mode & flag != 0;
                                if ui.checkbox(&mut on, "").changed() {
                                    new_mode = Some(mode ^ flag);
                                }
                            }
                            ui.end_row();
                        }
                    });
                if let Some(mode) = new_mode {
                    properties.error =
                        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
                            .err()
                            .map(|e| format!("Can't change this: {e}"));
                    changed = true;
                }
                if let Some(error) = &properties.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            });
        if changed {
            // The Type may now be "Program", or no longer.
            self.refresh();
        }
        if open_picker {
            self.picker = Some(IconPicker {
                folder: path.clone(),
                category: 0,
                search: String::new(),
                browse: None,
                error: None,
            });
        }
        // Esc closes the icon picker first.
        let escape = self.picker.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if !open || escape {
            self.properties = None;
        }
    }

    /// Chooses a folder's icon: iksplorer's own, one of the system theme's
    /// (by category, or searched by name), or an image file.
    fn picker_window(&mut self, ctx: &egui::Context) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        let mut chosen: Option<tree::FolderIcon> = None;
        if let Some(rx) = &picker.browse
            && let Ok(result) = rx.try_recv()
        {
            picker.browse = None;
            match result {
                Ok(Some(path)) => chosen = Some(tree::FolderIcon::File(path)),
                Ok(None) => {}
                Err(error) => picker.error = Some(error),
            }
        }
        let current = self.folder_icons.get(&picker.folder);
        let default = self.folder_icons.default_for(&picker.folder);
        let name = picker
            .folder
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| picker.folder.display().to_string());
        let index = icons::index();
        let mut open = true;
        egui::Window::new(format!("Icon for {name}"))
            .id(egui::Id::unique("icon-picker"))
            .open(&mut open)
            .collapsible(false)
            .default_size([660., 460.])
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    style::search_field(ui, &mut picker.search, 220.);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(picker.browse.is_none(), egui::Button::new("From file…"))
                            .on_hover_text("An image file: PNG, SVG or JPEG")
                            .clicked()
                        {
                            picker.browse = Some(browse_for_image(ui.ctx()));
                        }
                        if ui
                            .add_enabled(current != default, egui::Button::new("Default"))
                            .on_hover_text(icon_label(&default))
                            .clicked()
                        {
                            chosen = Some(default.clone());
                        }
                    });
                });
                if let Some(error) = &picker.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.separator();
                let search = picker.search.trim().to_lowercase();
                ui.horizontal_top(|ui| {
                    // Categories, unless searching (then: everything).
                    ui.vertical(|ui| {
                        ui.set_width(130.);
                        ui.add_enabled_ui(search.is_empty(), |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("picker-categories")
                                .show(ui, |ui| {
                                    if let Some(index) = index {
                                        ui.weak(&index.theme).on_hover_text("Your icon theme");
                                    }
                                    if ui
                                        .selectable_label(picker.category == 0, "iksplorer")
                                        .clicked()
                                    {
                                        picker.category = 0;
                                    }
                                    for (i, (label, icons)) in
                                        index.iter().flat_map(|x| &x.categories).enumerate()
                                    {
                                        if ui
                                            .selectable_label(picker.category == i + 1, label)
                                            .on_hover_text(format!("{} icons", icons.len()))
                                            .clicked()
                                        {
                                            picker.category = i + 1;
                                        }
                                    }
                                    if index.is_none() {
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            ui.weak("Reading theme…");
                                        });
                                    }
                                });
                        });
                    });
                    ui.separator();
                    let mut items: Vec<PickerItem> = Vec::new();
                    let emblems = tree::Emblem::ALL.into_iter().map(PickerItem::Emblem);
                    let theme = index.iter().flat_map(|x| &x.categories);
                    if search.is_empty() {
                        if picker.category == 0 {
                            items.extend(emblems);
                        } else if let Some((_, icons)) = theme.clone().nth(picker.category - 1) {
                            items.extend(icons.iter().map(PickerItem::Theme));
                        }
                    } else {
                        items
                            .extend(emblems.filter(|e| e.label().to_lowercase().contains(&search)));
                        let mut seen = std::collections::HashSet::new();
                        for (_, icons) in theme {
                            items.extend(
                                icons
                                    .iter()
                                    .filter(|i| i.name.contains(&search) && seen.insert(&i.name))
                                    .map(PickerItem::Theme),
                            );
                        }
                    }
                    ui.vertical(|ui| {
                        if items.is_empty() {
                            ui.weak("No icons.");
                            return;
                        }
                        let cell = 64.;
                        let columns = ((ui.available_width() / cell).floor() as usize).max(1);
                        let rows = items.len().div_ceil(columns);
                        egui::ScrollArea::vertical()
                            .id_salt(("picker-grid", picker.category, search.clone()))
                            .auto_shrink(false)
                            .show_rows(ui, cell, rows, |ui, range| {
                                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                                for row in range {
                                    ui.horizontal(|ui| {
                                        for item in items.iter().skip(row * columns).take(columns) {
                                            let (rect, response) = ui.allocate_exact_size(
                                                egui::Vec2::splat(cell),
                                                egui::Sense::click(),
                                            );
                                            let icon = item.icon();
                                            let visuals = ui.visuals();
                                            let fill = if icon == current {
                                                visuals.selection.bg_fill
                                            } else if response.hovered() {
                                                visuals.widgets.hovered.bg_fill
                                            } else {
                                                egui::Color32::TRANSPARENT
                                            };
                                            ui.painter().rect_filled(rect.shrink(2.), 6., fill);
                                            tree::paint_folder(
                                                ui,
                                                rect.center(),
                                                44.,
                                                &icon,
                                                false,
                                            );
                                            if response.on_hover_text(item.label()).clicked() {
                                                chosen = Some(icon);
                                            }
                                        }
                                    });
                                }
                            });
                    });
                });
            });
        if let Some(icon) = chosen {
            let folder = picker.folder.clone();
            match self.folder_icons.set(&folder, icon) {
                Ok(()) => self.picker = None,
                Err(error) => {
                    if let Some(picker) = &mut self.picker {
                        picker.error = Some(error);
                    }
                }
            }
        } else if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.picker = None;
        }
    }

    /// Back, Forward, Up and Refresh, then the actions on the current folder.
    fn navigation_buttons(&mut self, ui: &mut egui::Ui) {
        let browsing_host = self.shares.browsing_host();
        if style::icon_button(
            ui,
            style::BACK,
            browsing_host || self.history_index > 0,
            "Back",
        )
        .clicked()
        {
            self.go_back(ui.ctx());
        }
        let forward = !browsing_host && self.history_index + 1 < self.history.len();
        if style::icon_button(ui, style::FORWARD, forward, "Forward").clicked() {
            self.history_index += 1;
            self.navigate(self.history[self.history_index].clone(), false);
        }
        let parent = self.current.parent().map(Path::to_path_buf);
        let can_go_up = if browsing_host {
            self.shares.host_parent()
        } else {
            parent.is_some()
        };
        if style::icon_button(ui, style::UP, can_go_up, "Parent folder").clicked()
            && !self.shares.go_to_host_parent(ui.ctx())
            && let Some(parent) = parent
        {
            self.navigate(parent, true);
        }
        if style::icon_button(ui, style::REFRESH, true, "Refresh (F5)").clicked()
            && !self.shares.refresh_host(ui.ctx())
        {
            self.refresh();
        }
        ui.separator();
        if style::icon_button(
            ui,
            style::ADD_SHARE,
            self.shares.can_manage_shares(),
            "Add network share or host",
        )
        .clicked()
        {
            self.shares.add_share();
        }
        if style::icon_button(
            ui,
            style::NEW_FOLDER,
            !browsing_host,
            "New folder (Ctrl+Shift+N)",
        )
        .clicked()
        {
            self.new_folder = Some(NewFolder::default());
        }
        if style::icon_button(ui, style::TERMINAL, !browsing_host, "Open a terminal here").clicked()
        {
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
        let info = format!("In {}", self.current.display());
        match name_dialog(
            ctx,
            "New folder",
            &info,
            "Folder name",
            "Create",
            &mut dialog.name,
            &mut dialog.error,
        ) {
            Answer::None => {}
            Answer::Cancel => self.new_folder = None,
            Answer::Confirm => match filesystem::create_directory(&self.current, &dialog.name) {
                Ok(path) => {
                    self.new_folder = None;
                    self.refresh();
                    self.selected = Selection::only(path);
                }
                Err(e) => dialog.error = Some(e),
            },
        }
    }

    fn rename_window(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.rename.take() else {
            return;
        };
        if let Some(rx) = &dialog.pending {
            let result = match rx.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("The rename was interrupted.".into()))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                match result {
                    Ok(()) => {
                        match dialog.target {
                            RenameTarget::Local { path, .. } => {
                                self.refresh_listings();
                                if self.selected.contains(&path) {
                                    self.selected =
                                        Selection::only(path.with_file_name(&dialog.name));
                                }
                            }
                            RenameTarget::Smb(entry) => {
                                self.shares.renamed_entry(&entry.url, &dialog.name, ctx)
                            }
                        }
                        return;
                    }
                    Err(error) => {
                        dialog.pending = None;
                        dialog.error = Some(error);
                        dialog.focus = true;
                    }
                }
            }
        }
        if dialog.show(ctx) {
            self.rename = Some(dialog);
        }
    }

    /// Asks for the zip file's name, then packs the entries into it, in the
    /// open folder, in the background.
    fn zip_window(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.zip else {
            return;
        };
        let info = match &dialog.paths[..] {
            [one] => format!(
                "\"{}\" in {}",
                one.file_name().unwrap_or_default().to_string_lossy(),
                self.current.display()
            ),
            many => format!("{} items in {}", many.len(), self.current.display()),
        };
        match name_dialog(
            ctx,
            "Add to zip",
            &info,
            "File name",
            "Create",
            &mut dialog.name,
            &mut dialog.error,
        ) {
            Answer::None => {}
            Answer::Cancel => self.zip = None,
            Answer::Confirm => {
                let mut name = dialog.name.trim().to_string();
                if !name.to_lowercase().ends_with(".zip") {
                    name.push_str(".zip");
                }
                let target = self.current.join(&name);
                if name.contains('/') || name == ".zip" {
                    dialog.error = Some("A file name can't contain \"/\".".into());
                } else if std::fs::symlink_metadata(&target).is_ok() {
                    dialog.error = Some(format!("\"{name}\" already exists."));
                } else {
                    let paths = std::mem::take(&mut dialog.paths);
                    self.zip = None;
                    self.start_job(ctx, format!("Creating \"{name}\"…"), move || {
                        fileops::zip(&paths, &target).map(|zip| vec![zip])
                    });
                }
            }
        }
    }

    fn expand_current(&mut self) {
        for path in self.current.ancestors() {
            self.expanded.insert(path.into());
        }
    }

    fn go_back(&mut self, ctx: &egui::Context) {
        if self.shares.go_to_host_parent(ctx) {
            return;
        }
        if self.shares.close_host() {
            self.reveal = true;
            return;
        }
        if self.history_index > 0 {
            self.history_index -= 1;
            self.navigate(self.history[self.history_index].clone(), false);
        }
    }

    fn navigate(&mut self, path: PathBuf, record: bool) {
        if self.shares.close_host() {
            self.reveal = true;
        }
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
        self.selected = Selection::default();
        self.message = None;
        self.expand_current();
        self.reveal = true;
        // A search is for the folder it started in.
        self.search_text.clear();
        self.search = None;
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
        self.shares.invalidate_mount_status();
        self.refresh_listings();
    }

    fn refresh_listings(&mut self) {
        self.generation += 1;
        self.cache.clear();
        self.pending.clear();
        // Runs again on the next frame.
        self.search = None;
        // The tree shrinks while it reloads: find the open folder again.
        self.reveal = true;
    }

    /// A root folder in the left pane (favorite or device) and its subtree.
    fn tree_root(&mut self, ui: &mut egui::Ui, path: &Path, label: &str, kind: tree::Kind) {
        self.tree(ui, path, label, kind, 0, &mut Vec::new(), true);
    }

    /// A favorite: a shortcut that opens its folder, which is then shown and
    /// selected in the Devices tree; it never expands itself. Added ones can
    /// be removed from their context menu.
    fn favorite(&mut self, ui: &mut egui::Ui, path: &Path, label: &str, kind: tree::Kind) {
        let row = tree::show(
            ui,
            &tree::Row {
                label,
                kind,
                depth: 0,
                ancestors_last: &[],
                last: true,
                open: false,
                selected: false,
            },
        );
        let clicked = row.navigate || row.toggle;
        let mut remove = false;
        let response = row.response.on_hover_text(path.display().to_string());
        if !self.favorites.is_fixed(path) {
            response.context_menu(|ui| {
                ui.set_min_width(220.);
                if menu_item(ui, style::UNFAVORITE, "Remove from favorites", "").clicked() {
                    remove = true;
                    ui.close();
                }
            });
        }
        if clicked {
            self.navigate(path.into(), true);
        }
        if remove {
            self.set_favorite(path, false);
        }
    }

    /// Adds `path` to the favorites or removes it, and saves them.
    fn set_favorite(&mut self, path: &Path, favorite: bool) {
        let saved = if favorite {
            self.favorites.add(path)
        } else {
            self.favorites.remove(path)
        };
        if let Err(e) = saved {
            self.message = Some(e);
        }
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
        let selected = !self.shares.browsing_host() && self.current == path;
        let row = tree::show(
            ui,
            &tree::Row {
                label,
                kind,
                depth,
                ancestors_last,
                last,
                open,
                selected,
            },
        );
        if selected && self.reveal {
            // Scrolls only as far as needed to show the open folder.
            row.response.scroll_to_me(None);
            self.reveal = false;
        }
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
            // Clicking an open folder opens it and folds it up again.
            if open {
                self.expanded.remove(path);
            }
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
                        tree::Kind::Folder(self.folder_icons.get(&entry.path)),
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

    /// Starts, restarts or stops the search to match the search field, the
    /// open folder and the hidden-files setting, and takes in its results.
    fn update_search(&mut self, ctx: &egui::Context) {
        let query = self.search_text.trim();
        if query.is_empty() {
            self.search = None;
            return;
        }
        let current = self
            .search
            .as_ref()
            .is_some_and(|s| s.query == query && s.dir == self.current && s.hidden == self.hidden);
        if !current {
            self.search = Some(search::Search::start(
                ctx,
                self.current.clone(),
                query.into(),
                self.hidden,
            ));
        }
        if let Some(search) = &mut self.search {
            search.receive();
        }
    }

    /// What a click in the file list does: select the row, open a folder,
    /// open a file on double-click.
    fn table_clicked(&mut self, ctx: &egui::Context, clicked: TableClick) {
        if let Some(selection) = clicked.selection {
            self.selected = selection;
        }
        match clicked.action {
            Some(Action::Copy(paths)) => self.copy(ctx, paths, false),
            Some(Action::Cut(paths)) => self.copy(ctx, paths, true),
            Some(Action::Paste) => {
                if !self.paste_network_entries(ctx) {
                    self.paste(ctx, self.clipboard.clone());
                }
            }
            Some(Action::Delete(paths)) => self.delete(ctx, paths),
            Some(Action::Rename(path, directory)) => {
                self.rename = Some(RenameDialog::new(RenameTarget::Local { path, directory }))
            }
            Some(Action::Zip(paths)) => {
                self.zip = Some(ZipDialog {
                    name: fileops::zip_name(&paths, &self.current),
                    paths,
                    error: None,
                })
            }
            Some(Action::Properties(path)) => {
                self.properties = Some(Properties { path, error: None })
            }
            Some(Action::Extract(path)) => self.extract(ctx, path),
            Some(Action::NewFolder) => self.new_folder = Some(NewFolder::default()),
            Some(Action::Favorite(path, favorite)) => self.set_favorite(&path, favorite),
            None => {}
        }
        if let Some(path) = clicked.navigate {
            self.navigate(path, true);
        }
        if let Some(path) = clicked.open {
            self.open_file(ctx, &path);
        }
    }

    /// Remembers `paths` for Paste (to move them, if `cut`), and puts them
    /// on the system clipboard as text, one per line, for other programs.
    fn copy(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, cut: bool) {
        let text: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        ctx.copy_text(text.join("\n"));
        self.shares.clear_network_clipboard();
        self.clipboard = paths;
        self.cut = cut;
    }

    fn paste_network_entries(&mut self, ctx: &egui::Context) -> bool {
        self.shares
            .copy_to_local(ctx, self.current.clone(), &mut self.transfers)
    }

    /// Copies sources into the open folder, or moves an internal cut.
    fn paste(&mut self, ctx: &egui::Context, sources: Vec<PathBuf>) {
        if sources.is_empty() {
            return;
        }
        let directory = self.current.clone();
        let move_items = self.cut && sources == self.clipboard;
        if move_items {
            self.clipboard.clear();
            self.cut = false;
        }
        let kind = if move_items {
            transfers::Kind::Move
        } else {
            transfers::Kind::Copy
        };
        self.transfers.start(
            ctx,
            kind,
            fileops::transfer_source(&sources),
            transfers::Destination::Local(directory.clone()),
            sources.len(),
            move |progress| {
                if move_items {
                    fileops::move_into(&sources, &directory, progress)
                } else {
                    fileops::copy_into(&sources, &directory, progress)
                }
            },
        );
    }

    fn poll_transfers(&mut self, ctx: &egui::Context) {
        for finished in self.transfers.poll() {
            if matches!(finished.kind, transfers::Kind::Open) {
                // Never run a downloaded file as a program: open it.
                for path in finished.paths.iter().flatten() {
                    self.launch_file(ctx, path, false);
                }
                continue;
            }
            match finished.destination {
                transfers::Destination::Local(directory) => {
                    self.refresh_listings();
                    if !self.shares.browsing_host()
                        && self.current == directory
                        && let Some(paths) = finished.paths
                    {
                        self.selected = Selection::of(paths);
                    }
                }
                transfers::Destination::Smb(url) => {
                    self.shares.refresh_transferred_folder(&url, ctx);
                }
                transfers::Destination::DefaultApp => {}
            }
        }
    }

    /// Moves `paths` to the trash, in the background.
    fn delete(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        self.selected.remove(&paths);
        self.start_job(ctx, "Moving to the trash…".into(), move || {
            fileops::trash(&paths).map(|()| Vec::new())
        });
    }

    /// Extracts an archive into a new folder next to it, in the background.
    fn extract(&mut self, ctx: &egui::Context, path: PathBuf) {
        let label = format!(
            "Extracting \"{}\"…",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
        self.start_job(ctx, label, move || {
            fileops::extract(&path).map(|dir| vec![dir])
        });
    }

    fn start_job(
        &mut self,
        ctx: &egui::Context,
        label: String,
        work: impl FnOnce() -> Result<Vec<PathBuf>, String> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
        self.message = None;
        self.jobs.push((label, rx));
    }

    /// Takes in finished pastes and extractions: shows and selects what they
    /// made, or their error.
    fn poll_jobs(&mut self) {
        while let Ok(error) = self.errors_rx.try_recv() {
            self.message = Some(error);
        }
        let mut finished = Vec::new();
        self.jobs.retain(|(_, rx)| match rx.try_recv() {
            Ok(result) => {
                finished.push(result);
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => false,
        });
        for result in finished {
            self.refresh();
            match result {
                Ok(paths) => self.selected = Selection::of(paths),
                Err(error) => self.message = Some(error),
            }
        }
    }

    /// Ctrl+X, Ctrl+C, Ctrl+V and Delete in the file list (not while typing
    /// in a field).
    fn clipboard_keys(&mut self, ctx: &egui::Context) {
        if self.shares.browsing_host() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let events = ctx.input(|i| i.events.clone());
        for event in events {
            match event {
                egui::Event::Copy | egui::Event::Cut => {
                    let paths = self.selected.paths().to_vec();
                    if !paths.is_empty() {
                        self.copy(ctx, paths, event == egui::Event::Cut);
                    }
                }
                egui::Event::Key {
                    key: egui::Key::Delete,
                    pressed: true,
                    ..
                } => {
                    let paths = self.selected.paths().to_vec();
                    if !paths.is_empty() {
                        self.delete(ctx, paths);
                    }
                }
                // Files copied here, or in another file manager.
                egui::Event::Paste(text) if self.shares.clipboard_matches(&text) => {
                    self.paste_network_entries(ctx);
                }
                egui::Event::Paste(text) => self.paste(ctx, fileops::paths_in(&text)),
                _ => {}
            }
        }
    }

    /// Runs a program (in its own folder), or opens any other file with its
    /// default application. Failures show in the status bar.
    fn open_file(&mut self, ctx: &egui::Context, path: &Path) {
        self.launch_file(ctx, path, filesystem::is_program(path));
    }

    fn launch_file(&mut self, ctx: &egui::Context, path: &Path, program: bool) {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut command = if program {
            let mut command = std::process::Command::new(path);
            if let Some(dir) = path.parent() {
                command.current_dir(dir);
            }
            command
        } else {
            let mut command = std::process::Command::new("xdg-open");
            command.arg(path);
            command
        };
        // Its own process group: it keeps running when iksplorer closes.
        use std::os::unix::process::CommandExt;
        command
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        self.message = None;
        match command.spawn() {
            Ok(mut child) => {
                let errors = self.errors_tx.clone();
                let ctx = ctx.clone();
                let started = std::time::Instant::now();
                thread::spawn(move || {
                    let Ok(status) = child.wait() else {
                        return;
                    };
                    if status.success() {
                        return;
                    }
                    let error = if !program {
                        format!(
                            "Could not open \"{name}\": no application is set for this kind of file."
                        )
                    } else if started.elapsed().as_secs() < 5 {
                        format!("\"{name}\" quit right after starting ({status}).")
                    } else {
                        // It ran for a while: its own business how it ended.
                        return;
                    };
                    let _ = errors.send(error);
                    ctx.request_repaint();
                });
            }
            Err(error) => {
                self.message = Some(format!("Could not open \"{name}\": {error}"));
            }
        }
    }
}

impl eframe::App for Explorer {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        network::remove_opened_copies();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        while let Ok(loaded) = self.rx.try_recv() {
            if loaded.generation == self.generation {
                self.pending.remove(&loaded.path);
                self.cache.insert(loaded.path, loaded.result);
            }
        }
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Extra1)) {
            self.go_back(&ctx);
        }
        self.poll_update(&ctx);
        if let Some(result) = self.shares.poll(&ctx) {
            match result {
                Ok(network::ShareChange::Opened(path)) => {
                    self.refresh();
                    self.navigate(path, true);
                }
                Ok(network::ShareChange::Unmounted {
                    folder,
                    saved_folder,
                }) => {
                    self.refresh();
                    if self.current.starts_with(&folder) || self.current.starts_with(&saved_folder)
                    {
                        let parent = folder.parent().unwrap_or(&self.home).to_path_buf();
                        self.navigate(parent, true);
                    }
                }
                Err(error) => self.error = Some(("Network share", error)),
            }
        }
        self.shares.windows(&ctx);
        self.error_window(&ctx);
        self.new_folder_window(&ctx);
        self.zip_window(&ctx);
        self.usage_window(&ctx);
        self.properties_window(&ctx);
        self.picker_window(&ctx);
        icons::load(&ctx);
        self.poll_jobs();
        self.poll_transfers(&ctx);
        if self.rename.is_none() {
            self.clipboard_keys(&ctx);
            if !self.shares.browsing_host()
                && !ctx.egui_wants_keyboard_input()
                && let [path] = self.selected.paths()
                && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::F2))
            {
                let entries = if let Some(search) = &self.search {
                    Some(&search.results)
                } else {
                    self.cache
                        .get(&self.current)
                        .and_then(|listing| listing.as_ref().ok())
                };
                if let Some(entry) =
                    entries.and_then(|entries| entries.iter().find(|entry| &entry.path == path))
                {
                    self.rename = Some(RenameDialog::new(RenameTarget::Local {
                        path: path.clone(),
                        directory: entry.directory,
                    }));
                }
            }
        }
        if !self.shares.browsing_host()
            && ctx
                .input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::N))
        {
            self.new_folder = Some(NewFolder::default());
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F5)) && !self.shares.refresh_host(&ctx) {
            self.refresh();
        }
        if !self.shares.browsing_host()
            && ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::H))
        {
            self.hidden = !self.hidden;
            self.refresh();
        }
        if let Some(devices) = self.shares.poll_mounts(&ctx)
            && devices != self.devices
        {
            self.devices = devices;
            self.refresh_listings();
        }
        self.request(&self.current.clone(), &ctx);
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(6.);
            ui.horizontal(|ui| {
                self.navigation_buttons(ui);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.right_buttons(ui);
                    if let Some(url) = self.shares.host_location() {
                        let location = ui.add(
                            egui::TextEdit::singleline(&mut url.as_str())
                                .desired_width(ui.available_width())
                                .margin(egui::vec2(8., 6.)),
                        );
                        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::L)) {
                            location.request_focus();
                        }
                        return;
                    }
                    let search = style::search_field(
                        ui,
                        &mut self.search_text,
                        (ui.available_width() / 6.).max(140.),
                    );
                    if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::F)) {
                        search.request_focus();
                    }
                    if search.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                        self.search_text.clear();
                    }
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
        if !self.shares.browsing_host() {
            self.update_search(&ctx);
        }
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                if !self.shares.browsing_host()
                    && let Some(search) = &self.search
                {
                    let count = search.results.len();
                    ui.weak(match count {
                        1 => "1 match".to_string(),
                        _ => format!("{count} matches"),
                    });
                    if count == search::LIMIT {
                        ui.weak(format!("(stopped at {})", search::LIMIT));
                    } else if !search.done {
                        ui.spinner();
                        ui.weak("Searching…");
                    }
                } else if !self.shares.browsing_host()
                    && let Some(Ok(entries)) = self.cache.get(&self.current)
                {
                    let folders = entries.iter().filter(|e| e.directory).count();
                    ui.weak(format!(
                        "{folders} folders · {} files",
                        entries.len() - folders
                    ));
                }
                self.transfers.status_button(ui);
                for (label, _) in &self.jobs {
                    ui.spinner();
                    ui.weak(label);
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
                        self.favorite(ui, &self.home.clone(), "Home", tree::Kind::Home);
                        self.favorite(
                            ui,
                            &self.downloads.clone(),
                            "Downloads",
                            tree::Kind::Folder(self.folder_icons.get(&self.downloads)),
                        );
                        for path in self.favorites.added().to_vec() {
                            let label = path.file_name().map_or_else(
                                || path.display().to_string(),
                                |name| name.to_string_lossy().into(),
                            );
                            let kind = tree::Kind::Folder(self.folder_icons.get(&path));
                            self.favorite(ui, &path, &label, kind);
                        }
                        if self.shares.has_saved_locations() {
                            ui.add_space(16.);
                            if let Err(error) = self.shares.sidebar(ui) {
                                self.error = Some(("Network share", error));
                            }
                        }
                        ui.add_space(16.);
                        tree::heading(ui, "DEVICES");
                        for device in self.devices.clone() {
                            self.tree_root(ui, &device.path, &device.name, tree::Kind::Drive);
                        }
                        ui.add_space(8.);
                    });
            });
        egui::CentralPanel::default().show(ui, |ui| {
            if self.shares.browsing_host() {
                let local_clipboard = if self.cut { &[][..] } else { &self.clipboard };
                match self
                    .shares
                    .host_pane(ui, local_clipboard, &mut self.transfers)
                {
                    Some(network::HostPaneChange::Copied) => {
                        self.clipboard.clear();
                        self.cut = false;
                    }
                    Some(network::HostPaneChange::Rename(entry)) if self.rename.is_none() => {
                        self.rename = Some(RenameDialog::new(RenameTarget::Smb(entry)));
                    }
                    _ => {}
                }
                return;
            }
            // The folder's path is in the location bar: no heading here.
            ui.add_space(4.);
            if let Some(search) = &self.search {
                if search.results.is_empty() {
                    if search.done {
                        ui.weak(format!("Nothing here is named like “{}”.", search.query));
                    } else {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.weak("Searching…");
                        });
                    }
                    return;
                }
                let clicked = file_table(
                    ui,
                    "search-results",
                    &search.results,
                    &self.selected,
                    Some(&search.dir),
                    !self.clipboard.is_empty() || self.shares.has_copied_entries(),
                    &self.folder_icons,
                    &self.favorites,
                );
                self.table_clicked(&ctx, clicked);
                return;
            }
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
                    let clicked = file_table(
                        ui,
                        "file-list",
                        &entries,
                        &self.selected,
                        None,
                        !self.clipboard.is_empty() || self.shares.has_copied_entries(),
                        &self.folder_icons,
                        &self.favorites,
                    );
                    self.table_clicked(&ctx, clicked);
                }
            }
        });
        self.transfers.window(&ctx);
        self.rename_window(&ctx);
    }
}

/// Rows clicked in the file list.
#[derive(Default)]
struct TableClick {
    /// What is selected now.
    selection: Option<Selection>,
    navigate: Option<PathBuf>,
    open: Option<PathBuf>,
    action: Option<Action>,
}

/// A context menu choice.
enum Action {
    Copy(Vec<PathBuf>),
    Cut(Vec<PathBuf>),
    Paste,
    Delete(Vec<PathBuf>),
    Rename(PathBuf, bool),
    /// Ask for a zip file name, then pack these into it.
    Zip(Vec<PathBuf>),
    Properties(PathBuf),
    Extract(PathBuf),
    NewFolder,
    /// Add the folder to the favorites (true) or remove it (false).
    Favorite(PathBuf, bool),
}

/// A context menu entry with an icon and, if given, its shortcut.
fn menu_item(
    ui: &mut egui::Ui,
    icon: egui::ImageSource<'static>,
    text: &str,
    shortcut: &str,
) -> egui::Response {
    ui.add(style::icon_and_text(ui, icon, text).shortcut_text(shortcut))
}

/// The context menu of a file or folder in the list.
fn entry_menu(
    ui: &mut egui::Ui,
    entry: &Entry,
    can_paste: bool,
    favorites: &config::Favorites,
    clicked: &mut TableClick,
) {
    ui.set_min_width(220.);
    let path = || entry.path.clone();
    let (icon, label) = if entry.kind == "Program" {
        (style::RUN, "Run")
    } else {
        (style::OPEN, "Open")
    };
    if menu_item(ui, icon, label, "").clicked() {
        if entry.directory {
            clicked.navigate = Some(path());
        } else {
            clicked.open = Some(path());
        }
        ui.close();
    }
    ui.separator();
    if menu_item(ui, style::CUT, "Cut", "Ctrl+X").clicked() {
        clicked.action = Some(Action::Cut(vec![path()]));
        ui.close();
    }
    if menu_item(ui, style::COPY, "Copy", "Ctrl+C").clicked() {
        clicked.action = Some(Action::Copy(vec![path()]));
        ui.close();
    }
    paste_button(ui, can_paste, clicked);
    // Home and Downloads are always favorites.
    if entry.directory && !favorites.is_fixed(&entry.path) {
        ui.separator();
        let favorite = favorites.contains(&entry.path);
        let (icon, label) = if favorite {
            (style::UNFAVORITE, "Remove from favorites")
        } else {
            (style::FAVORITE, "Add to favorites")
        };
        if menu_item(ui, icon, label, "").clicked() {
            clicked.action = Some(Action::Favorite(path(), !favorite));
            ui.close();
        }
    }
    if !entry.directory
        && let Some((_, folder)) = fileops::archive(&entry.path)
    {
        ui.separator();
        if menu_item(ui, style::EXTRACT, &format!("Extract to \"{folder}/\""), "").clicked() {
            clicked.action = Some(Action::Extract(path()));
            ui.close();
        }
    }
    if menu_item(ui, style::ZIP, "Add to zip…", "").clicked() {
        clicked.action = Some(Action::Zip(vec![path()]));
        ui.close();
    }
    ui.separator();
    if menu_item(ui, style::RENAME, "Rename…", "F2").clicked() {
        clicked.action = Some(Action::Rename(path(), entry.directory));
        ui.close();
    }
    if menu_item(ui, style::DELETE, "Delete", "Del")
        .on_hover_text("Move to the trash")
        .clicked()
    {
        clicked.action = Some(Action::Delete(vec![path()]));
        ui.close();
    }
    ui.separator();
    if menu_item(ui, style::PROPERTIES, "Properties", "").clicked() {
        clicked.action = Some(Action::Properties(path()));
        ui.close();
    }
}

/// The context menu of several selected entries.
fn selection_menu(ui: &mut egui::Ui, paths: &[PathBuf], clicked: &mut TableClick) {
    ui.set_min_width(220.);
    ui.weak(format!("{} items", paths.len()));
    ui.separator();
    if menu_item(ui, style::CUT, "Cut", "Ctrl+X").clicked() {
        clicked.action = Some(Action::Cut(paths.to_vec()));
        ui.close();
    }
    if menu_item(ui, style::COPY, "Copy", "Ctrl+C").clicked() {
        clicked.action = Some(Action::Copy(paths.to_vec()));
        ui.close();
    }
    ui.separator();
    if menu_item(ui, style::ZIP, "Add to zip…", "").clicked() {
        clicked.action = Some(Action::Zip(paths.to_vec()));
        ui.close();
    }
    ui.separator();
    if menu_item(ui, style::DELETE, "Delete", "Del")
        .on_hover_text("Move them to the trash")
        .clicked()
    {
        clicked.action = Some(Action::Delete(paths.to_vec()));
        ui.close();
    }
}

fn paste_button(ui: &mut egui::Ui, can_paste: bool, clicked: &mut TableClick) {
    let button = style::icon_and_text(ui, style::PASTE, "Paste").shortcut_text("Ctrl+V");
    if ui
        .add_enabled(can_paste, button)
        .on_disabled_hover_text("Copy or cut a file or folder first")
        .clicked()
    {
        clicked.action = Some(Action::Paste);
        ui.close();
    }
}

/// The file list. With `root` (search results), a Folder column shows where
/// each entry is, relative to it. `id` keeps column widths apart for the two
/// layouts.
#[allow(clippy::too_many_arguments)]
fn file_table(
    ui: &mut egui::Ui,
    id: &str,
    entries: &[Entry],
    selected: &Selection,
    root: Option<&Path>,
    can_paste: bool,
    folder_icons: &config::FolderIcons,
    favorites: &config::Favorites,
) -> TableClick {
    let mut clicked = TableClick::default();
    // Behind the rows: a click on empty space clears the selection, a right
    // click there offers Paste and New folder.
    let background = ui.interact(
        ui.available_rect_before_wrap(),
        ui.scope_id().with("background"),
        egui::Sense::click(),
    );
    if background.clicked() {
        clicked.selection = Some(Selection::default());
    }
    // In list order, for Shift+click ranges.
    let list: Vec<PathBuf> = entries.iter().map(|e| e.path.clone()).collect();
    let (ctrl, shift) = ui.input(|i| (i.modifiers.command, i.modifiers.shift));
    background.context_menu(|ui| {
        ui.set_min_width(220.);
        paste_button(ui, can_paste, &mut clicked);
        if menu_item(ui, style::NEW_FOLDER, "New folder", "Ctrl+Shift+N").clicked() {
            clicked.action = Some(Action::NewFolder);
            ui.close();
        }
    });
    entry_table(ui, id, root.is_some()).body(|body| {
        body.rows(28., entries.len(), |mut row| {
            let entry = &entries[row.index()];
            row.set_selected(selected.contains(&entry.path));
            row.col(|ui| {
                let kind = if entry.directory {
                    tree::Kind::Folder(folder_icons.get(&entry.path))
                } else {
                    tree::Kind::File(tree::FileType::of(&entry.path))
                };
                entry_name_cell(ui, &entry.name, kind)
                    .on_hover_text(entry.path.display().to_string());
            });
            if let Some(root) = root {
                row.col(|ui| {
                    let folder = entry
                        .path
                        .parent()
                        .and_then(|p| p.strip_prefix(root).ok())
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(|p| format!("./{}", p.display()))
                        .unwrap_or_else(|| ".".into());
                    secondary(ui, folder);
                });
            }
            entry_details_cells(&mut row, entry.size, &entry.kind, entry.modified);
            let response = row.response();
            // Right-clicking one of several selected entries keeps them
            // all; any other entry is selected alone.
            let several = selected.len() > 1 && selected.contains(&entry.path);
            if response.secondary_clicked() && !several {
                clicked.selection = Some(Selection::only(entry.path.clone()));
            }
            response.context_menu(|ui| {
                if several {
                    selection_menu(ui, selected.paths(), &mut clicked)
                } else {
                    entry_menu(ui, entry, can_paste, favorites, &mut clicked)
                }
            });
            if response.clicked() {
                let mut selection = selected.clone();
                if ctrl {
                    selection.toggle(&entry.path);
                } else if shift {
                    selection.extend_to(&list, &entry.path);
                } else {
                    selection = Selection::only(entry.path.clone());
                    if entry.directory {
                        clicked.navigate = Some(entry.path.clone());
                    }
                }
                clicked.selection = Some(selection);
            }
            if response.double_clicked() && !entry.directory {
                clicked.open = Some(entry.path.clone());
            }
        });
    });
    clicked
}

fn entry_table<'a>(ui: &'a mut egui::Ui, id: &str, show_folder: bool) -> egui_extras::Table<'a> {
    // Rows are clicked as a whole: no text selection, and so no text cursor,
    // on their labels.
    ui.style_mut().interaction.selectable_labels = false;
    let mut columns = vec![("Name", false)];
    if show_folder {
        columns.push(("Folder", false));
    }
    columns.extend([("Size", true), ("Type", false), ("Last modified", true)]);
    // A fixed ID keeps column widths consistent across directories.
    let mut table = TableBuilder::new(ui)
        .id_salt(id)
        .sense(egui::Sense::click())
        .striped(true)
        .resizable(true)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::remainder().at_least(180.));
    if show_folder {
        table = table.column(Column::initial(220.).at_least(80.).clip(true));
    }
    table
        .column(Column::initial(90.).at_least(65.))
        .column(Column::initial(200.).at_least(90.).clip(true))
        .column(Column::initial(170.).at_least(150.))
        .header(28., |mut header| {
            for (title, right) in columns {
                header.col(|ui| {
                    if right {
                        right_aligned(ui, |ui| ui.strong(title));
                    } else {
                        ui.strong(title);
                    }
                });
            }
        })
}

fn entry_name_cell(ui: &mut egui::Ui, name: &str, kind: tree::Kind) -> egui::Response {
    ui.add_space(2.);
    tree::icon(ui, kind);
    ui.add_space(4.);
    ui.label(name)
}

fn entry_details_cells(
    row: &mut egui_extras::TableRow<'_, '_>,
    size: Option<u64>,
    kind: &str,
    modified: Option<std::time::SystemTime>,
) {
    row.col(|ui| number(ui, filesystem::size_label(size)));
    row.col(|ui| secondary(ui, kind));
    row.col(|ui| {
        number(
            ui,
            modified
                .map(|time| {
                    DateTime::<Local>::from(time)
                        .format("%Y-%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_else(|| "—".into()),
        );
    });
}

/// 1234567 → "1,234,567".
fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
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
    fn rename_dialog_selects_the_stem_for_files_and_the_full_name_for_folders() {
        for (original, directory, expected) in [
            ("résumé.txt", false, "new name.txt"),
            ("backup.tar.gz", false, "new name.tar.gz"),
            (".profile", false, "new name"),
            ("README", false, "new name"),
            ("folder.old", true, "new name"),
        ] {
            let ctx = egui::Context::default();
            let mut dialog = RenameDialog::new(RenameTarget::Local {
                path: original.into(),
                directory,
            });
            for events in [vec![], vec![egui::Event::Text("new name".into())]] {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |_| {
                        assert!(dialog.show(&ctx));
                    },
                );
                output.textures_delta.clear();
            }
            assert_eq!(dialog.name, expected);
        }
    }

    #[test]
    fn navigation_expands_ancestors_and_handles_history_branches() {
        let mut app = Explorer::new();
        app.navigate(PathBuf::from("/tmp/parent/child"), true);
        for path in ["/", "/tmp", "/tmp/parent", "/tmp/parent/child"] {
            assert!(app.expanded.contains(Path::new(path)));
        }
        app.go_back(&egui::Context::default());
        assert_eq!(app.current, app.home);
        app.go_back(&egui::Context::default());
        assert_eq!(app.history_index, 0);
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
    fn digit_groups() {
        assert_eq!(group_digits(7), "7");
        assert_eq!(group_digits(1234), "1,234");
        assert_eq!(group_digits(33886448), "33,886,448");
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
