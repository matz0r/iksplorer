//! SMB in the app: the saved shares and hosts in the sidebar, their dialogs,
//! the host pane, and the background operations they start. The mounting
//! itself is in `mount`.

mod hosts;
mod mount;
mod opened;
mod smb;
mod transfer;

pub use hosts::RenameEntry;
pub use opened::{remove_this_run as remove_opened_copies, sweep_stale as sweep_opened_copies};

use crate::{
    config, fileops, filesystem,
    transfers::{Destination, Kind, Transfers},
};
use eframe::egui;
use mount::{
    Credentials, KEY, MountRequest, MountSnapshot, Opened, Share, create_mount_folder,
    mount_folder, read_mounts, secret_input, valid_password, watch_mounts,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

/// The result of a background operation, applied on the UI thread.
enum Connection {
    Password(Share, Option<String>, bool),
    Opened(PathBuf, Option<String>),
    RemoteMutation(Result<(), String>),
    Unmounted(PathBuf, PathBuf),
    MissingFolder(Share),
    EditorFolder(Result<(), String>),
    EditorStartupEntry(Result<String, String>),
    Notice(&'static str),
    StartupFinished(Vec<String>),
}

pub enum ShareChange {
    Opened(PathBuf),
    Unmounted {
        folder: PathBuf,
        saved_folder: PathBuf,
    },
}

pub enum HostPaneChange {
    Copied,
    Rename(RenameEntry),
}

struct Editor {
    index: Option<usize>,
    share: Share,
    error: Option<String>,
    folder_created: bool,
    startup_entry_copied: bool,
}

struct Login {
    share: Share,
    credentials: Credentials,
    error: Option<String>,
}

/// A running background operation. Only the shares it works on, or the share
/// editor, wait for it; the rest of the network UI stays usable.
struct Task {
    shares: Vec<Share>,
    editor: bool,
    /// Shown next to the shares, such as "Mounting…".
    activity: &'static str,
    rx: mpsc::Receiver<Result<Connection, String>>,
}

/// Opens `share` and turns the outcome into the reply for the UI.
fn open_share(share: Share, request: MountRequest) -> Result<Connection, String> {
    let remember = matches!(&request, MountRequest::Password(login) if login.remember);
    Ok(match share.open(request)? {
        Opened::Mounted(path, warning) => Connection::Opened(path, warning),
        Opened::Password(error) => Connection::Password(share, error, remember),
        Opened::MissingFolder => Connection::MissingFolder(share),
    })
}

fn same_share(a: &Share, b: &Share) -> bool {
    a.source == b.source && a.folder == b.folder
}

pub struct Shares {
    saved: Vec<Share>,
    hosts: hosts::Hosts,
    copied: Option<transfer::Selection>,
    delete_confirmation: Option<transfer::Selection>,
    editor: Option<Editor>,
    /// Shares waiting for a password; the first one is shown.
    logins: Vec<Login>,
    /// Shares whose mount folder is missing; the first one is shown.
    missing_folders: Vec<Share>,
    notice: Option<String>,
    tasks: Vec<Task>,
    /// The share editor, kept while the add-host dialog it opened is shown.
    suspended_editor: Option<Editor>,
    mounted: Vec<Share>,
    /// Set when the mount table may have changed.
    mounts_changed: Arc<AtomicBool>,
    watching_mounts: bool,
    mount_table: Option<String>,
    mount_status_rx: Option<mpsc::Receiver<Option<MountSnapshot>>>,
}

impl Shares {
    pub fn load() -> Self {
        Self::new(
            config::values(&config::read(), KEY)
                .filter_map(Share::from_config)
                .collect(),
            hosts::Hosts::load(),
        )
    }

    fn new(saved: Vec<Share>, hosts: hosts::Hosts) -> Self {
        Self {
            saved,
            hosts,
            copied: None,
            delete_confirmation: None,
            editor: None,
            logins: Vec::new(),
            missing_folders: Vec::new(),
            notice: None,
            tasks: Vec::new(),
            suspended_editor: None,
            mounted: Vec::new(),
            mounts_changed: Arc::new(AtomicBool::new(true)),
            watching_mounts: false,
            mount_table: None,
            mount_status_rx: None,
        }
    }

    fn save(&mut self, shares: Vec<Share>) -> Result<(), String> {
        config::write(&[KEY], shares.iter().map(Share::config_line).collect())?;
        self.saved = shares;
        self.invalidate_mount_status();
        Ok(())
    }

    pub fn invalidate_mount_status(&mut self) {
        self.mounts_changed.store(true, Ordering::Relaxed);
        self.mount_table = None;
        self.mount_status_rx = None;
    }

    pub fn poll_mounts(&mut self, ctx: &egui::Context) -> Option<Vec<filesystem::Device>> {
        if !self.watching_mounts {
            self.watching_mounts = true;
            watch_mounts(ctx, Arc::clone(&self.mounts_changed));
        }
        let mut devices = None;
        if let Some(rx) = &self.mount_status_rx {
            let snapshot = match rx.try_recv() {
                Ok(snapshot) => snapshot,
                Err(mpsc::TryRecvError::Disconnected) => None,
                Err(mpsc::TryRecvError::Empty) => return None,
            };
            self.mount_status_rx = None;
            if let Some(snapshot) = snapshot {
                self.mounted = snapshot.mounted;
                self.mount_table = Some(snapshot.contents);
                devices = Some(snapshot.devices);
            }
        }

        // A change during a scan sets the flag again and starts another scan.
        if self.mount_status_rx.is_none() && self.mounts_changed.swap(false, Ordering::Relaxed) {
            let (tx, rx) = mpsc::channel();
            let saved = self.saved.clone();
            let previous = self.mount_table.clone();
            let repaint = ctx.clone();
            thread::spawn(move || {
                let snapshot = read_mounts()
                    .ok()
                    .filter(|contents| Some(contents) != previous.as_ref())
                    .map(|contents| MountSnapshot::new(contents, saved));
                let _ = tx.send(snapshot);
                repaint.request_repaint();
            });
            self.mount_status_rx = Some(rx);
        }
        devices
    }

    /// Runs `action` in the background for `shares`, or for the share editor.
    fn start(
        &mut self,
        ctx: &egui::Context,
        shares: Vec<Share>,
        editor: bool,
        activity: &'static str,
        action: impl FnOnce() -> Result<Connection, String> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(action());
            repaint.request_repaint();
        });
        self.tasks.push(Task {
            shares,
            editor,
            activity,
            rx,
        });
    }

    /// What is running for `share`, if anything.
    fn activity(&self, share: &Share) -> Option<&'static str> {
        self.tasks
            .iter()
            .find(|task| task.shares.iter().any(|busy| same_share(busy, share)))
            .map(|task| task.activity)
    }

    fn editor_busy(&self) -> bool {
        self.tasks.iter().any(|task| task.editor)
    }

    pub fn mount_on_startup(&mut self, ctx: &egui::Context) {
        let shares: Vec<_> = self
            .saved
            .iter()
            .filter(|share| share.mount_at_startup)
            .cloned()
            .collect();
        if shares.is_empty() {
            return;
        }
        self.start(ctx, shares.clone(), false, "Mounting…", move || {
            let failures = shares
                .into_iter()
                .filter_map(|share| {
                    share
                        .open(MountRequest::Startup)
                        .err()
                        .map(|error| format!("{}: {error}", share.name))
                })
                .collect();
            Ok(Connection::StartupFinished(failures))
        });
    }

    /// Applies finished background operations, returning what the app must
    /// act on.
    pub fn poll(&mut self, ctx: &egui::Context) -> Vec<Result<ShareChange, String>> {
        self.hosts.poll();
        let mut changes = Vec::new();
        let mut index = 0;
        while index < self.tasks.len() {
            let result = match self.tasks[index].rx.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => {
                    index += 1;
                    continue;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err("The network share operation was interrupted.".into())
                }
            };
            self.tasks.remove(index);
            changes.extend(self.apply(result, ctx));
        }
        changes
    }

    fn apply(
        &mut self,
        result: Result<Connection, String>,
        ctx: &egui::Context,
    ) -> Option<Result<ShareChange, String>> {
        match result {
            Ok(Connection::Password(share, error, remember)) => {
                self.logins
                    .retain(|login| !same_share(&login.share, &share));
                self.logins.push(Login {
                    share,
                    credentials: Credentials {
                        password: String::new(),
                        remember,
                    },
                    error,
                });
                None
            }
            Ok(Connection::Opened(path, warning)) => {
                self.notice = warning;
                Some(Ok(ShareChange::Opened(path)))
            }
            Ok(Connection::RemoteMutation(result)) => {
                self.hosts.refresh(ctx);
                result.err().map(Err)
            }
            Ok(Connection::Unmounted(folder, saved_folder)) => {
                self.mounted
                    .retain(|share| Path::new(&share.folder) != saved_folder);
                Some(Ok(ShareChange::Unmounted {
                    folder,
                    saved_folder,
                }))
            }
            Ok(Connection::MissingFolder(share)) => {
                if !self
                    .missing_folders
                    .iter()
                    .any(|missing| same_share(missing, &share))
                {
                    self.missing_folders.push(share);
                }
                None
            }
            Ok(Connection::EditorFolder(result)) => {
                if let Some(editor) = &mut self.editor {
                    editor.folder_created = result.is_ok();
                    editor.error = result.err();
                }
                None
            }
            Ok(Connection::EditorStartupEntry(result)) => {
                if let Some(editor) = &mut self.editor {
                    match result {
                        Ok(entry) => {
                            ctx.copy_text(entry);
                            editor.startup_entry_copied = true;
                            editor.error = None;
                        }
                        Err(error) => editor.error = Some(error),
                    }
                }
                None
            }
            Ok(Connection::Notice(notice)) => {
                self.notice = Some(notice.into());
                None
            }
            Ok(Connection::StartupFinished(failures)) => {
                self.invalidate_mount_status();
                if failures.is_empty() {
                    None
                } else {
                    Some(Err(format!(
                        "Could not mount at startup:\n{}",
                        failures.join("\n")
                    )))
                }
            }
            Err(error) => {
                self.invalidate_mount_status();
                Some(Err(error))
            }
        }
    }

    pub fn has_saved_locations(&self) -> bool {
        !self.saved.is_empty() || self.hosts.has_saved()
    }

    pub fn browsing_host(&self) -> bool {
        self.hosts.browsing()
    }

    pub fn host_location(&self) -> Option<String> {
        self.hosts.location()
    }

    pub fn close_host(&mut self) -> bool {
        self.hosts.close()
    }

    pub fn host_parent(&self) -> bool {
        self.hosts.has_parent()
    }

    pub fn go_to_host_parent(&mut self, ctx: &egui::Context) -> bool {
        self.hosts.go_to_parent(ctx)
    }

    pub fn refresh_host(&mut self, ctx: &egui::Context) -> bool {
        self.hosts.refresh(ctx)
    }

    pub fn clear_network_clipboard(&mut self) {
        self.copied = None;
    }

    pub fn has_copied_entries(&self) -> bool {
        self.copied.is_some()
    }

    pub fn clipboard_matches(&self, text: &str) -> bool {
        self.copied
            .as_ref()
            .is_some_and(|selection| selection.clipboard_text() == text.trim_end())
    }

    pub fn copy_to_local(
        &self,
        ctx: &egui::Context,
        directory: PathBuf,
        transfers: &mut Transfers,
    ) -> bool {
        let Some(selection) = self.copied.clone() else {
            return false;
        };
        transfers.start(
            ctx,
            Kind::Copy,
            selection.folder.url.clone(),
            Destination::Local(directory.clone()),
            selection.entries.len(),
            move |progress| selection.download(&directory, progress),
        );
        true
    }

    pub fn refresh_transferred_folder(&mut self, url: &str, ctx: &egui::Context) {
        self.hosts.refresh_transferred_folder(url, ctx);
    }

    pub fn renamed_entry(&mut self, url: &str, name: &str, ctx: &egui::Context) {
        self.hosts.renamed_entry(url, name, ctx);
    }

    pub fn host_pane(
        &mut self,
        ui: &mut egui::Ui,
        local_clipboard: &[PathBuf],
        transfers: &mut Transfers,
    ) -> Option<HostPaneChange> {
        if self
            .tasks
            .iter()
            .any(|task| task.shares.is_empty() && !task.editor)
        {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Working…");
            });
        }
        let enabled = self.can_manage_shares();
        let clipboard = self
            .copied
            .as_ref()
            .map(transfer::Selection::clipboard_text)
            .or_else(|| {
                (!local_clipboard.is_empty()).then(|| {
                    local_clipboard
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            });
        match self.hosts.pane(ui, enabled, clipboard.as_deref()) {
            Some(hosts::PaneAction::Mount(share)) => {
                if let Some(saved) = self
                    .saved
                    .iter()
                    .find(|saved| saved.source == share.source && saved.username == share.username)
                {
                    let saved = saved.clone();
                    if let Some(activity) = self.activity(&saved) {
                        self.notice = Some(format!("“{}” is busy: {activity}", saved.name));
                        return None;
                    }
                    self.start(
                        ui.ctx(),
                        vec![saved.clone()],
                        false,
                        "Mounting…",
                        move || open_share(saved, MountRequest::Open),
                    );
                } else {
                    self.new_share_editor(share);
                }
            }
            Some(hosts::PaneAction::Open(file)) => {
                transfers.start(
                    ui.ctx(),
                    Kind::Open,
                    file.url().to_owned(),
                    Destination::DefaultApp,
                    1,
                    move |progress| file.download(progress).map(|path| vec![path]),
                );
            }
            Some(hosts::PaneAction::Copy(entries)) => {
                ui.ctx().copy_text(entries.clipboard_text());
                self.copied = Some(entries);
                return Some(HostPaneChange::Copied);
            }
            Some(hosts::PaneAction::Paste(folder)) => {
                let destination = Destination::Smb(folder.url.clone());
                if let Some(source) = self.copied.clone() {
                    transfers.start(
                        ui.ctx(),
                        Kind::Copy,
                        source.folder.url.clone(),
                        destination,
                        source.entries.len(),
                        move |progress| folder.copy_from(source, progress).map(|()| Vec::new()),
                    );
                } else {
                    let paths = local_clipboard.to_vec();
                    transfers.start(
                        ui.ctx(),
                        Kind::Copy,
                        fileops::transfer_source(&paths),
                        destination,
                        paths.len(),
                        move |progress| folder.upload(&paths, progress).map(|()| Vec::new()),
                    );
                }
            }
            Some(hosts::PaneAction::Delete(entries)) => self.delete_confirmation = Some(entries),
            Some(hosts::PaneAction::Rename(entry)) => return Some(HostPaneChange::Rename(entry)),
            None => {}
        }
        None
    }

    /// False while a network dialog is open. Running operations do not
    /// block the UI; only the shares they work on wait.
    pub fn can_manage_shares(&self) -> bool {
        self.logins.is_empty()
            && self.editor.is_none()
            && self.missing_folders.is_empty()
            && self.delete_confirmation.is_none()
            && !self.hosts.dialog_open()
    }

    pub fn add_share(&mut self) {
        self.new_share_editor(Share::default());
    }

    fn new_share_editor(&mut self, share: Share) {
        self.editor = Some(Editor {
            index: None,
            share,
            error: None,
            folder_created: false,
            startup_entry_copied: false,
        });
    }

    pub fn sidebar(&mut self, ui: &mut egui::Ui) -> Result<(), String> {
        self.hosts.sidebar(ui, self.can_manage_shares())?;
        if self.saved.is_empty() {
            return Ok(());
        }
        if self.hosts.has_saved() {
            ui.add_space(16.);
        }
        crate::tree::heading(ui, "NETWORK SHARES");
        let mut connect = None;
        let mut unmount = None;
        let mut remove = None;
        let mut forget = None;
        let mut edit = None;
        ui.add_enabled_ui(self.can_manage_shares(), |ui| {
            for (index, share) in self.saved.iter().enumerate() {
                let activity = self.activity(share);
                let mounted = self.mounted.contains(share);
                ui.push_id(index, |ui| {
                    // A share waits for its own operation; the others stay usable.
                    ui.add_enabled_ui(activity.is_none(), |ui| {
                        let label = if let Some(activity) = activity {
                            format!("{} · {activity}", share.name)
                        } else if mounted {
                            format!("{} · Mounted", share.name)
                        } else {
                            share.name.clone()
                        };
                        let row = ui.selectable_label(false, label).on_hover_text(format!(
                            "{}\n{}\nClick to open or connect",
                            share.source, share.folder
                        ));
                        if row.clicked() {
                            connect = Some(share.clone());
                        }
                        crate::style::context_menu(&row, |ui| {
                            if ui
                                .add_enabled(mounted, egui::Button::new("Unmount"))
                                .clicked()
                            {
                                unmount = Some(share.clone());
                                ui.close();
                            }
                            if ui.button("Edit…").clicked() {
                                edit = Some(index);
                                ui.close();
                            }
                            if ui
                                .add_enabled(!share.guest(), egui::Button::new("Forget password"))
                                .clicked()
                            {
                                forget = Some(share.clone());
                                ui.close();
                            }
                            if ui.button("Remove saved share").clicked() {
                                remove = Some(index);
                                ui.close();
                            }
                        });
                    });
                });
            }
        });
        let ctx = ui.ctx();
        if let Some(share) = connect {
            self.start(ctx, vec![share.clone()], false, "Mounting…", move || {
                open_share(share, MountRequest::Open)
            });
        }
        if let Some(share) = unmount {
            self.start(
                ctx,
                vec![share.clone()],
                false,
                "Unmounting…",
                move || {
                    let folder = share.unmount()?;
                    Ok(Connection::Unmounted(folder, PathBuf::from(&share.folder)))
                },
            );
        }
        if let Some(share) = forget {
            self.start(ctx, vec![share.clone()], false, "Working…", move || {
                Ok(Connection::Notice(if share.forget_password()? {
                    "The remembered password was removed."
                } else {
                    "There was no remembered password for this SMB address and username."
                }))
            });
        }
        if let Some(index) = edit {
            self.editor = Some(Editor {
                index: Some(index),
                share: self.saved[index].clone(),
                error: None,
                folder_created: false,
                startup_entry_copied: false,
            });
        }
        if let Some(index) = remove {
            let mut shares = self.saved.clone();
            shares.remove(index);
            self.save(shares)?;
        }
        Ok(())
    }

    pub fn windows(&mut self, ctx: &egui::Context) {
        if let Some(entries) = self.delete_confirmation.take() {
            let mut open = true;
            let mut confirm = false;
            let mut cancel = false;
            egui::Window::new("Move to SMB trash")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(format!("Move {} to SMB trash?", entries.description()));
                    ui.label("The items will be moved into a .iksplorer-trash folder here.");
                    ui.weak(&entries.folder.url);
                    ui.horizontal(|ui| {
                        cancel = ui.button("Cancel").clicked();
                        confirm = ui.button("Move to trash").clicked();
                    });
                });
            if open && !cancel && !ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
                if confirm {
                    self.start(ctx, Vec::new(), false, "Working…", move || {
                        Ok(Connection::RemoteMutation(entries.trash()))
                    });
                } else {
                    self.delete_confirmation = Some(entries);
                }
            }
        }
        self.hosts.window(ctx);
        if !self.hosts.dialog_open() && self.editor.is_none() {
            self.editor = self.suspended_editor.take();
        }
        if let Some(notice) = &self.notice {
            let mut open = true;
            egui::Window::new("Network share")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(notice);
                });
            if !open {
                self.notice = None;
            }
        }
        self.missing_folder_window(ctx);
        self.editor_window(ctx);
        self.login_window(ctx);
    }

    fn missing_folder_window(&mut self, ctx: &egui::Context) {
        let Some(share) = self.missing_folders.first() else {
            return;
        };
        let mut open = true;
        let mut create = false;
        let mut cancel = false;
        egui::Window::new("Create mount folder")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(format!("The mount folder {} does not exist.", share.folder));
                ui.horizontal(|ui| {
                    create = ui.button("Create folder").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if create {
            let share = self.missing_folders.remove(0);
            self.start(ctx, vec![share.clone()], false, "Mounting…", move || {
                create_mount_folder(&share.folder)?;
                open_share(share, MountRequest::Open)
            });
        } else if !open || cancel {
            self.missing_folders.remove(0);
        }
    }

    fn editor_window(&mut self, ctx: &egui::Context) {
        let Some(mut editor) = self.editor.take() else {
            return;
        };
        let mut open = true;
        let mut save = false;
        let mut create = false;
        let mut copy_startup_entry = false;
        let mut add_host = false;
        let busy = self.editor_busy();
        let mut cancel = false;
        egui::Window::new(if editor.index.is_some() {
            "Edit network share"
        } else {
            "Add network share"
        })
        .open(&mut open)
        .enabled(!busy)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            if editor.index.is_none() {
                add_host = ui.button("Add SMB host…").clicked();
            }
            egui::Grid::new("share-fields").show(ui, |ui| {
                field(ui, "Name", &mut editor.share.name, "Office files");
                if field(
                    ui,
                    "SMB address",
                    &mut editor.share.source,
                    "//192.168.0.19/VOL1",
                ) {
                    editor.startup_entry_copied = false;
                }
                field(
                    ui,
                    "Username",
                    &mut editor.share.username,
                    "Empty for guest access",
                );
                if field(
                    ui,
                    "Local mount folder",
                    &mut editor.share.folder,
                    "/media/s",
                ) {
                    editor.folder_created = false;
                    editor.startup_entry_copied = false;
                    editor.error = None;
                }
            });
            ui.checkbox(&mut editor.share.mount_at_startup, "Mount at startup");
            if editor.share.mount_at_startup {
                ui.weak("Authorize the mount once in /etc/fstab. Startup uses the remembered SMB password.");
                copy_startup_entry = ui.button("Copy /etc/fstab entry").clicked();
                if editor.startup_entry_copied {
                    ui.label("Entry copied. An administrator can add it with sudoedit /etc/fstab.");
                }
            }
            if editor.folder_created {
                ui.label("The mount folder is ready.");
            } else {
                ui.weak("If the local mount folder is missing, create it here.");
            }
            create = ui
                .add_enabled(
                    mount_folder(&editor.share.folder).is_ok() && !editor.folder_created,
                    egui::Button::new("Create folder"),
                )
                .clicked();
            if let Some(error) = &editor.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.horizontal(|ui| {
                save = ui.button("Save").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if add_host {
            // Bring the share back, as entered, once the host is saved.
            self.hosts.add();
            self.suspended_editor = Some(editor);
            return;
        }
        if create {
            editor.error = None;
            let folder = editor.share.folder.clone();
            self.start(ctx, Vec::new(), true, "Working…", move || {
                Ok(Connection::EditorFolder(create_mount_folder(&folder)))
            });
        }
        if copy_startup_entry {
            editor.startup_entry_copied = false;
            match editor.validated_share() {
                Ok(share) => self.start(ctx, Vec::new(), true, "Working…", move || {
                    Ok(Connection::EditorStartupEntry(share.fstab_entry()))
                }),
                Err(error) => editor.error = Some(error),
            }
        }
        if open && !cancel {
            if save {
                match self.save_edit(&editor) {
                    Ok(()) => return,
                    Err(error) => editor.error = Some(error),
                }
            }
            self.editor = Some(editor);
        }
    }

    fn login_window(&mut self, ctx: &egui::Context) {
        let Some(login) = self.logins.first_mut() else {
            return;
        };
        let mut open = true;
        let mut connect = false;
        let mut cancel = false;
        egui::Window::new("Connect to network share")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(format!("{} · {}", login.share.source, login.share.username));
                let password = ui.add(
                    egui::TextEdit::singleline(&mut login.credentials.password)
                        .password(true)
                        .hint_text("SMB password")
                        .desired_width(270.),
                );
                ui.checkbox(&mut login.credentials.remember, "Remember password")
                    .on_hover_text(
                        "Save the SMB password in your desktop keyring. Requires secret-tool.",
                    );
                if let Some(error) = &login.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.horizontal(|ui| {
                    connect = ui.button("Connect").clicked()
                        || (password.lost_focus()
                            && ctx.input(|i| i.key_pressed(egui::Key::Enter)));
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if !open || cancel {
            self.logins.remove(0);
        } else if connect {
            if valid_password(&login.credentials.password) {
                let login = self.logins.remove(0);
                let share = login.share;
                self.start(ctx, vec![share.clone()], false, "Mounting…", move || {
                    open_share(share, MountRequest::Password(login.credentials))
                });
            } else {
                login.error = Some(
                    "Use a password of up to 512 bytes without line breaks or NUL characters."
                        .into(),
                );
            }
        }
    }

    fn save_edit(&mut self, editor: &Editor) -> Result<(), String> {
        let share = editor.validated_share()?;
        let mut shares = self.saved.clone();
        if let Some(index) = editor.index {
            shares[index] = share;
        } else {
            shares.push(share);
        }
        self.save(shares)
    }
}

impl Editor {
    fn validated_share(&self) -> Result<Share, String> {
        let draft = &self.share;
        let share = Share {
            name: draft.name.trim().into(),
            source: draft.source.trim().trim_end_matches('/').into(),
            username: draft.username.trim().into(),
            folder: draft.folder.trim().into(),
            mount_at_startup: draft.mount_at_startup,
        };
        share.validate()?;
        Ok(share)
    }
}

fn field(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str) -> bool {
    let label = ui.label(label);
    let response = ui
        .add(
            egui::TextEdit::singleline(value)
                .hint_text(hint)
                .min_size(egui::vec2(250., 0.)),
        )
        .labelled_by(label.id);
    ui.end_row();
    response.changed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn startup_mounts_attempt_only_opted_in_shares() {
        let root = std::env::temp_dir().join(format!(
            "iksplorer-network-startup-test-{}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        let mut shares = Shares::new(Vec::new(), hosts::Hosts::empty());
        shares.saved = vec![
            Share {
                name: "Manual".into(),
                folder: root.join("manual").to_str().unwrap().into(),
                ..Share::default()
            },
            Share {
                name: "Automatic".into(),
                folder: root.join("automatic").to_str().unwrap().into(),
                mount_at_startup: true,
                ..Share::default()
            },
        ];

        shares.mount_on_startup(&egui::Context::default());
        // The startup mount runs as its own task, and marks its shares busy.
        assert_eq!(shares.tasks.len(), 1);
        assert!(shares.activity(&shares.saved[1]).is_some());
        let reply = shares
            .tasks
            .pop()
            .unwrap()
            .rx
            .recv_timeout(Duration::from_secs(2));
        std::fs::remove_dir(root).unwrap();
        let Ok(Ok(Connection::StartupFinished(failures))) = reply else {
            panic!("expected startup mount results");
        };
        assert_eq!(failures.len(), 1);
        assert!(failures[0].starts_with("Automatic: The mount folder"));
    }

    #[test]
    fn mount_snapshots_update_saved_shares_and_devices() {
        let share = Share {
            source: "//server/Office".into(),
            folder: "/tmp".into(),
            ..Share::default()
        };
        let mut shares = Shares::new(Vec::new(), hosts::Hosts::empty());
        let ctx = egui::Context::default();
        for (contents, mounted) in [
            ("31 19 0:44 / /tmp rw - cifs //server/Office rw", true),
            ("", false),
        ] {
            let (tx, rx) = mpsc::channel();
            let snapshot = MountSnapshot::new(contents.into(), vec![share.clone()]);
            assert!(tx.send(Some(snapshot)).is_ok());
            shares.mount_status_rx = Some(rx);

            let devices = shares.poll_mounts(&ctx).unwrap();
            assert_eq!(shares.mounted.contains(&share), mounted);
            assert_eq!(
                devices
                    .iter()
                    .any(|device| device.path == Path::new("/tmp")),
                mounted
            );
        }
    }
}
