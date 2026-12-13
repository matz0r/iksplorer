//! Saved SMB servers and share discovery through smbclient.

use super::{Share, field, secret_input, smb, transfer, valid_password};
use crate::{
    config, entry_details_cells, entry_name_cell, entry_table, filesystem, selection::Selection,
    transfers::Progress, tree,
};
use eframe::egui;
use std::{
    collections::HashMap,
    ffi::OsStr,
    net::Ipv6Addr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
};

const KEY: &str = "network-host";

#[derive(Clone, Default)]
struct Host {
    name: String,
    address: String,
    username: String,
}

impl Host {
    fn parse(address: &str, username: &str, name: &str) -> Result<Self, String> {
        if name.contains(char::is_control) {
            return Err("Host names cannot contain control characters.".into());
        }
        let address = address.trim();
        let address = address
            .strip_prefix("smb://")
            .or_else(|| address.strip_prefix("//"))
            .unwrap_or(address)
            .trim_end_matches('/');
        let ipv6 = address
            .strip_prefix('[')
            .and_then(|address| address.strip_suffix(']'))
            .unwrap_or(address)
            .parse::<Ipv6Addr>();
        let hostname = address.starts_with(|c: char| c.is_ascii_alphanumeric())
            && address
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'));
        let address = match ipv6 {
            Ok(ip) => ip.to_string(),
            Err(_) if hostname => address.to_ascii_lowercase(),
            Err(_) => {
                return Err(
                    "Enter a server address like smb://192.168.178.4, without a share name.".into(),
                );
            }
        };
        let username = username.trim();
        if username.len() > 256
            || username.contains([',', '='])
            || username.contains(char::is_control)
        {
            return Err("Enter an SMB username of up to 256 bytes without commas, equals signs, or control characters.".into());
        }
        Ok(Self {
            name: name.trim().into(),
            address,
            username: username.into(),
        })
    }

    fn account(&self) -> (String, String) {
        (self.address.clone(), self.username.clone())
    }

    fn url(&self) -> String {
        if self.address.contains(':') {
            format!("smb://[{}]", self.address)
        } else {
            format!("smb://{}", self.address)
        }
    }

    fn label(&self) -> String {
        if self.name.is_empty() {
            self.url()
        } else {
            self.name.clone()
        }
    }

    fn from_config(value: &str) -> Option<Self> {
        let mut fields = value.splitn(3, '\t');
        Self::parse(
            fields.next()?,
            fields.next()?,
            fields.next().unwrap_or_default(),
        )
        .ok()
    }

    fn config_line(&self) -> String {
        format!("{KEY} = {}\t{}\t{}", self.url(), self.username, self.name)
    }

    fn client(&self, password: &str) -> Result<Command, String> {
        let mut command = Command::new("smbclient");
        command
            .arg("--timeout=10")
            .env_remove("PASSWD")
            .env_remove("PASSWD_FD")
            .env_remove("PASSWD_FILE");
        if self.username.is_empty() {
            command.args(["--user=%", "--no-pass"]);
        } else {
            // The authentication file trims leading spaces from a password, so
            // only the username goes there. smbclient takes the password from
            // PASSWD unchanged; like the pipe, only this user and root can read
            // a process's environment.
            let credentials = format!("username = {}\n", self.username);
            command
                .arg("--authentication-file=/proc/self/fd/0")
                .env("PASSWD", password)
                .stdin(secret_input(credentials.as_bytes())?);
        }
        Ok(command)
    }

    fn shares(&self, password: &str) -> Result<Vec<String>, String> {
        let mut command = self.client(password)?;
        command
            .arg(format!("--list={}", self.address))
            .arg("--grepable");
        let output = command.output().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                "Install smbclient to browse shares on an SMB host.".into()
            } else {
                format!("Cannot start smbclient: {error}")
            }
        })?;
        let listing = String::from_utf8_lossy(&output.stdout);
        let shares = disk_shares(&listing);
        // Some smbclient versions return an error after listing IPv6 shares
        // because IPv6 has no SMB1 workgroup listing.
        if output.status.success() || !shares.is_empty() {
            return Ok(shares);
        }
        let error = String::from_utf8_lossy(&output.stderr);
        let detail = if error.trim().is_empty() {
            listing.trim()
        } else {
            error.trim()
        };
        if detail.is_empty() {
            Err(format!(
                "Cannot list shares on {} ({})",
                self.url(),
                output.status
            ))
        } else {
            Err(format!("Cannot list shares on {}: {detail}", self.url()))
        }
    }
}

fn disk_shares(output: &str) -> Vec<String> {
    let mut shares: Vec<_> = output
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '|');
            if fields.next()? != "Disk" {
                return None;
            }
            let name = fields.next()?;
            (!name.trim().is_empty()
                && !name.contains(['/', '\\', ','])
                && !name.contains(char::is_control))
            .then(|| name.to_owned())
        })
        .collect();
    shares.sort_unstable();
    shares.dedup();
    shares
}

struct EditHost {
    index: Option<usize>,
    name: String,
    address: String,
    username: String,
    error: Option<String>,
}

type Listing = Result<Vec<smb::Entry>, String>;
type SessionPasswords = HashMap<(String, String), String>;

struct BrowseHost {
    index: usize,
    host: Host,
    path: Vec<Vec<u8>>,
    selected: Selection,
    password: String,
    session_password: Option<String>,
    result: Option<Listing>,
    pending: Option<mpsc::Receiver<Listing>>,
}

impl BrowseHost {
    fn open(index: usize, host: Host, passwords: &SessionPasswords, ctx: &egui::Context) -> Self {
        let session_password = if host.username.is_empty() {
            Some(String::new())
        } else {
            passwords.get(&host.account()).cloned()
        };
        let mut browser = Self {
            index,
            host,
            path: Vec::new(),
            selected: Selection::default(),
            password: String::new(),
            session_password,
            result: None,
            pending: None,
        };
        browser.refresh(ctx);
        browser
    }

    fn location(&self) -> String {
        self.url(false)
    }

    fn url(&self, for_client: bool) -> String {
        let mut url = if for_client && self.host.address.contains(':') {
            // libsmbclient parses a literal colon before decoding the hostname.
            format!("smb://{}", self.host.address.replace(':', "%3A"))
        } else {
            self.host.url()
        };
        for component in &self.path {
            smb::append_component(&mut url, component);
        }
        url
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        if self.pending.is_some() {
            return;
        }
        let Some(password) = self.session_password.clone() else {
            self.result = None;
            return;
        };
        self.result = None;
        self.selected = Selection::default();
        let (tx, rx) = mpsc::channel();
        let host = self.host.clone();
        let folder = (!self.path.is_empty()).then(|| self.url(true));
        let ctx = ctx.clone();
        thread::spawn(move || {
            let listing = if let Some(folder) = folder {
                smb::list_directory(&folder, &host.username, &password)
            } else {
                host.shares(&password).map(|shares| {
                    shares
                        .into_iter()
                        .map(|name| smb::Entry {
                            name: name.into_bytes(),
                            reparse: false,
                            directory: true,
                            size: None,
                            modified: None,
                        })
                        .collect()
                })
            };
            let _ = tx.send(listing);
            ctx.request_repaint();
        });
        self.pending = Some(rx);
    }

    fn submit(&mut self, ctx: &egui::Context) {
        let password = std::mem::take(&mut self.password);
        if !valid_password(&password) {
            self.result = Some(Err(
                "Use a password of up to 512 bytes without line breaks or NUL characters.".into(),
            ));
            return;
        }
        self.session_password = Some(password);
        self.refresh(ctx);
    }

    fn enter(&mut self, name: Vec<u8>, ctx: &egui::Context) {
        self.path.push(name);
        self.refresh(ctx);
    }

    fn go_to_parent(&mut self, ctx: &egui::Context) -> bool {
        if self.path.pop().is_none() {
            return false;
        }
        // An in-flight reply belongs to the folder being left.
        self.pending = None;
        self.refresh(ctx);
        true
    }

    fn transfer_folder(&self) -> Option<transfer::Folder> {
        Some(transfer::Folder {
            url: self.url(true),
            username: self.host.username.clone(),
            password: self.session_password.clone()?,
        })
    }

    fn poll(&mut self, passwords: &mut SessionPasswords) {
        if let Some(rx) = &self.pending {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err("The SMB listing was interrupted.".into())
                }
            };
            // Only a successful sign-in can replace a remembered password.
            // Failure to reach a host can also be a transient network error.
            if result.is_ok()
                && !self.host.username.is_empty()
                && let Some(password) = &self.session_password
            {
                let account = self.host.account();
                if passwords.get(&account) != Some(password) {
                    passwords.insert(account, password.clone());
                }
            }
            self.result = Some(result);
            self.pending = None;
        }
    }
}

pub(super) enum PaneAction {
    Mount(Share),
    Open(RemoteFile),
    Copy(transfer::Selection),
    Paste(transfer::Folder),
    Delete(transfer::Selection),
    Rename(RenameEntry),
}

#[derive(Clone)]
pub struct RenameEntry {
    host: Host,
    password: String,
    folder: Vec<Vec<u8>>,
    pub url: String,
    pub name: Vec<u8>,
    pub directory: bool,
}

impl RenameEntry {
    pub fn rename(&self, name: &str) -> Result<(), String> {
        let old =
            std::str::from_utf8(&self.name).map_err(|_| "This SMB name is not valid UTF-8.")?;
        let folder: Vec<_> = self
            .folder
            .iter()
            .map(|component| {
                std::str::from_utf8(component)
                    .ok()
                    .filter(|part| smb::valid_name(part.as_bytes()))
                    .ok_or("This SMB folder path contains an unsupported name.")
            })
            .collect::<Result<_, _>>()?;
        let (share, parents) = folder.split_first().ok_or("Open an SMB share first.")?;
        let command = rename_command(old, name)?;
        // smbclient sends a server-side rename with replacement disabled.
        // libsmbclient's rename API can replace a destination file.
        let output = self
            .host
            .client(&self.password)?
            .arg(format!("//{}/{share}", self.host.address))
            .args(["-D", &parents.join("\\"), "-c", &command])
            .output()
            .map_err(|error| format!("Cannot start smbclient: {error}"))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        if detail.contains("NT_STATUS_OBJECT_NAME_COLLISION") {
            Err(format!("“{name}” already exists."))
        } else if detail.is_empty() {
            Err(format!("Could not rename the SMB item ({})", output.status))
        } else {
            Err(format!("Could not rename the SMB item: {detail}"))
        }
    }
}

fn rename_command(old: &str, new: &str) -> Result<String, String> {
    // smbclient splits -c on semicolons before parsing double-quoted arguments.
    for name in [old, new] {
        if !smb::valid_name(name.as_bytes())
            || name.contains(['"', ';', ':', '*', '?', '<', '>', '|'])
            || name.contains(char::is_control)
        {
            return Err(
                "SMB rename cannot use slashes, \" ; : * ? < > |, or control characters.".into(),
            );
        }
    }
    Ok(format!("rename \"{old}\" \"{new}\""))
}

pub(super) struct RemoteFile {
    url: String,
    name: Vec<u8>,
    size: Option<u64>,
    username: String,
    password: String,
}

impl RemoteFile {
    pub(super) fn url(&self) -> &str {
        &self.url
    }

    pub(super) fn download(self, progress: &mut Progress) -> Result<PathBuf, String> {
        smb::temporary_copy(
            &self.url,
            self.name,
            self.size,
            &self.username,
            &self.password,
            progress,
        )
    }
}

enum RowAction {
    Open(usize),
    Mount(usize),
    Copy,
    Paste,
    Delete,
    Rename(usize),
}

pub(super) struct Hosts {
    saved: Vec<Host>,
    editor: Option<EditHost>,
    browser: Option<BrowseHost>,
    session_passwords: SessionPasswords,
}

impl Hosts {
    pub(super) fn load() -> Self {
        Self::new(
            config::values(&config::read(), KEY)
                .filter_map(Host::from_config)
                .collect(),
        )
    }

    /// No saved hosts, without reading the config file.
    #[cfg(test)]
    pub(super) fn empty() -> Self {
        Self::new(Vec::new())
    }

    fn new(saved: Vec<Host>) -> Self {
        Self {
            saved,
            editor: None,
            browser: None,
            session_passwords: SessionPasswords::new(),
        }
    }

    pub(super) fn has_saved(&self) -> bool {
        !self.saved.is_empty()
    }

    pub(super) fn dialog_open(&self) -> bool {
        self.editor.is_some()
    }

    pub(super) fn browsing(&self) -> bool {
        self.browser.is_some()
    }

    pub(super) fn location(&self) -> Option<String> {
        self.browser.as_ref().map(BrowseHost::location)
    }

    pub(super) fn poll(&mut self) {
        if let Some(browser) = &mut self.browser {
            browser.poll(&mut self.session_passwords);
        }
    }

    pub(super) fn close(&mut self) -> bool {
        self.poll();
        self.browser.take().is_some()
    }

    pub(super) fn has_parent(&self) -> bool {
        self.browser
            .as_ref()
            .is_some_and(|browser| !browser.path.is_empty())
    }

    pub(super) fn go_to_parent(&mut self, ctx: &egui::Context) -> bool {
        self.browser
            .as_mut()
            .is_some_and(|browser| browser.go_to_parent(ctx))
    }

    pub(super) fn refresh(&mut self, ctx: &egui::Context) -> bool {
        if let Some(browser) = &mut self.browser {
            browser.refresh(ctx);
            return true;
        }
        false
    }

    pub(super) fn refresh_transferred_folder(&mut self, url: &str, ctx: &egui::Context) {
        if let Some(browser) = &mut self.browser
            && browser.url(true) == url
        {
            browser.pending = None;
            browser.refresh(ctx);
        }
    }

    pub(super) fn renamed_entry(&mut self, url: &str, name: &str, ctx: &egui::Context) {
        self.refresh_transferred_folder(url, ctx);
        if let Some(browser) = &mut self.browser
            && browser.url(true) == url
        {
            browser.selected = Selection::only(PathBuf::from(name));
        }
    }

    pub(super) fn add(&mut self) {
        self.editor = Some(EditHost {
            index: None,
            name: String::new(),
            address: String::new(),
            username: String::new(),
            error: None,
        });
    }

    fn save(&mut self, hosts: Vec<Host>) -> Result<(), String> {
        config::write(&[KEY], hosts.iter().map(Host::config_line).collect())?;
        self.saved = hosts;
        self.session_passwords.retain(|(address, username), _| {
            self.saved
                .iter()
                .any(|host| &host.address == address && &host.username == username)
        });
        Ok(())
    }

    pub(super) fn sidebar(&mut self, ui: &mut egui::Ui, enabled: bool) -> Result<(), String> {
        if !self.has_saved() {
            return Ok(());
        }
        crate::tree::heading(ui, "NETWORK HOSTS");
        let mut remove = None;
        ui.add_enabled_ui(enabled, |ui| {
            for (index, host) in self.saved.iter().enumerate() {
                ui.push_id(("smb-host", index), |ui| {
                    let selected = self
                        .browser
                        .as_ref()
                        .is_some_and(|browser| browser.index == index);
                    let row = tree::show(
                        ui,
                        &tree::Row {
                            label: &host.label(),
                            kind: tree::Kind::Drive,
                            depth: 0,
                            ancestors_last: &[],
                            last: true,
                            open: false,
                            selected,
                        },
                    );
                    let response = row.response.on_hover_text(if host.username.is_empty() {
                        host.url()
                    } else {
                        format!("{} · {}", host.url(), host.username)
                    });
                    if response.clicked() && !selected {
                        self.browser = Some(BrowseHost::open(
                            index,
                            host.clone(),
                            &self.session_passwords,
                            ui.ctx(),
                        ));
                    }
                    response.context_menu(|ui| {
                        if ui.button("Edit…").clicked() {
                            self.editor = Some(EditHost {
                                index: Some(index),
                                name: host.name.clone(),
                                address: host.url(),
                                username: host.username.clone(),
                                error: None,
                            });
                            ui.close();
                        }
                        if ui.button("Remove saved host").clicked() {
                            remove = Some(index);
                            ui.close();
                        }
                    });
                });
            }
        });
        if let Some(index) = remove {
            let mut hosts = self.saved.clone();
            hosts.remove(index);
            self.save(hosts)?;
            if self
                .browser
                .as_ref()
                .is_some_and(|browser| browser.index == index)
            {
                self.close();
            } else if let Some(browser) = &mut self.browser
                && browser.index > index
            {
                browser.index -= 1;
            }
        }
        Ok(())
    }

    pub(super) fn window(&mut self, ctx: &egui::Context) {
        if let Some(mut editor) = self.editor.take()
            && self.edit_window(ctx, &mut editor)
        {
            self.editor = Some(editor);
        }
    }

    pub(super) fn pane(
        &mut self,
        ui: &mut egui::Ui,
        enabled: bool,
        clipboard_text: Option<&str>,
    ) -> Option<PaneAction> {
        let browser = self.browser.as_mut()?;
        let can_paste = clipboard_text.is_some();
        let at_host = browser.path.is_empty();
        ui.add_space(4.);
        if at_host {
            ui.heading(browser.host.label());
            ui.add_space(6.);
        }
        if browser.pending.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(if at_host {
                    "Listing shares…"
                } else {
                    "Reading folder…"
                });
            });
            return None;
        }

        match &browser.result {
            Some(Ok(entries)) => {
                let mut action = None;
                let paths: Vec<_> = entries
                    .iter()
                    .map(|entry| PathBuf::from(OsStr::from_bytes(&entry.name)))
                    .collect();
                let (ctrl, shift) =
                    ui.input(|input| (input.modifiers.command, input.modifiers.shift));
                ui.add_enabled_ui(enabled, |ui| {
                    let background = ui.interact(
                        ui.available_rect_before_wrap(),
                        ui.scope_id().with("smb-background"),
                        egui::Sense::click(),
                    );
                    if background.clicked() {
                        browser.selected = Selection::default();
                    }
                    if !at_host {
                        background.context_menu(|ui| {
                            let paste =
                                crate::style::icon_and_text(ui, crate::style::PASTE, "Paste");
                            if ui.add_enabled(can_paste, paste).clicked() {
                                action = Some(RowAction::Paste);
                                ui.close();
                            }
                        });
                        if enabled && !ui.ctx().egui_wants_keyboard_input() {
                            ui.input(|input| {
                                for event in &input.events {
                                    match event {
                                        egui::Event::Copy
                                            if !browser.selected.paths().is_empty() =>
                                        {
                                            action = Some(RowAction::Copy)
                                        }
                                        egui::Event::Paste(text)
                                            if clipboard_text == Some(text.trim_end()) =>
                                        {
                                            action = Some(RowAction::Paste)
                                        }
                                        egui::Event::Key {
                                            key: egui::Key::Delete,
                                            pressed: true,
                                            repeat: false,
                                            ..
                                        } if !browser.selected.paths().is_empty() => {
                                            action = Some(RowAction::Delete)
                                        }
                                        egui::Event::Key {
                                            key: egui::Key::F2,
                                            pressed: true,
                                            repeat: false,
                                            modifiers: egui::Modifiers::NONE,
                                            ..
                                        } if let [selected] = browser.selected.paths() => {
                                            if let Some(index) =
                                                paths.iter().position(|path| path == selected)
                                            {
                                                action = Some(RowAction::Rename(index));
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            });
                        }
                    }
                    if entries.is_empty() {
                        ui.weak(if at_host {
                            "This host returned no file shares."
                        } else {
                            "This folder is empty."
                        });
                    }
                    entry_table(ui, "smb-file-list", false).body(|body| {
                        body.rows(28., entries.len(), |mut row| {
                            let index = row.index();
                            let entry = &entries[index];
                            let path = &paths[index];
                            let name = String::from_utf8_lossy(&entry.name);
                            let icon = if entry.directory {
                                tree::Kind::Folder(tree::FolderIcon::PLAIN)
                            } else {
                                tree::Kind::File(tree::FileType::of(Path::new(name.as_ref())))
                            };
                            let kind = if at_host {
                                "SMB share".into()
                            } else if entry.directory {
                                "Folder".into()
                            } else {
                                filesystem::file_kind(&name)
                            };
                            row.set_selected(browser.selected.contains(path));
                            row.col(|ui| {
                                entry_name_cell(ui, &name, icon);
                            });
                            entry_details_cells(&mut row, entry.size, &kind, entry.modified);
                            let response = row.response();
                            if response.secondary_clicked() && !browser.selected.contains(path) {
                                browser.selected = Selection::only(path.clone());
                            }
                            if response.clicked() {
                                if ctrl && !at_host {
                                    browser.selected.toggle(path);
                                } else if shift && !at_host {
                                    browser.selected.extend_to(&paths, path);
                                } else {
                                    browser.selected = Selection::only(path.clone());
                                    if entry.directory {
                                        action = Some(RowAction::Open(index));
                                    }
                                }
                            }
                            if response.double_clicked() && !entry.directory && !ctrl && !shift {
                                action = Some(RowAction::Open(index));
                            }
                            response.context_menu(|ui| {
                                if crate::menu_item(ui, crate::style::OPEN, "Open", "").clicked() {
                                    action = Some(RowAction::Open(index));
                                    ui.close();
                                }
                                if at_host {
                                    if ui.button("Set up local mount…").clicked() {
                                        action = Some(RowAction::Mount(index));
                                        ui.close();
                                    }
                                } else {
                                    ui.separator();
                                    if browser.selected.paths().len() <= 1
                                        && crate::menu_item(
                                            ui,
                                            crate::style::RENAME,
                                            "Rename…",
                                            "F2",
                                        )
                                        .clicked()
                                    {
                                        action = Some(RowAction::Rename(index));
                                        ui.close();
                                    }
                                    for (icon, label, key, command) in [
                                        (crate::style::COPY, "Copy", "Ctrl+C", RowAction::Copy),
                                        (
                                            crate::style::DELETE,
                                            "Delete…",
                                            "Delete",
                                            RowAction::Delete,
                                        ),
                                    ] {
                                        if crate::menu_item(ui, icon, label, key).clicked() {
                                            action = Some(command);
                                            ui.close();
                                        }
                                    }
                                    let paste = crate::style::icon_and_text(
                                        ui,
                                        crate::style::PASTE,
                                        "Paste here",
                                    );
                                    if ui.add_enabled(can_paste, paste).clicked() {
                                        action = Some(RowAction::Paste);
                                        ui.close();
                                    }
                                }
                            });
                        });
                    });
                });
                let action = action?;
                return match action {
                    RowAction::Open(index) => {
                        let entry = &entries[index];
                        if entry.directory {
                            browser.enter(entry.name.clone(), ui.ctx());
                            None
                        } else {
                            let mut url = browser.url(true);
                            smb::append_component(&mut url, &entry.name);
                            Some(PaneAction::Open(RemoteFile {
                                url,
                                name: entry.name.clone(),
                                size: entry.size,
                                username: browser.host.username.clone(),
                                password: browser.session_password.clone()?,
                            }))
                        }
                    }
                    RowAction::Paste => Some(PaneAction::Paste(browser.transfer_folder()?)),
                    RowAction::Rename(index) => Some(PaneAction::Rename(RenameEntry {
                        host: browser.host.clone(),
                        password: browser.session_password.clone()?,
                        folder: browser.path.clone(),
                        url: browser.url(true),
                        name: entries[index].name.clone(),
                        directory: entries[index].directory,
                    })),
                    RowAction::Copy | RowAction::Delete => {
                        let folder = browser.transfer_folder()?;
                        let entries: Vec<_> = paths
                            .iter()
                            .zip(entries)
                            .filter(|(path, _)| browser.selected.contains(path))
                            .map(|(_, entry)| entry.clone())
                            .collect();
                        if entries.is_empty() {
                            return None;
                        }
                        let selection = transfer::Selection { folder, entries };
                        if matches!(action, RowAction::Copy) {
                            Some(PaneAction::Copy(selection))
                        } else {
                            Some(PaneAction::Delete(selection))
                        }
                    }
                    RowAction::Mount(index) => {
                        let name = String::from_utf8_lossy(&entries[index].name);
                        Some(PaneAction::Mount(Share {
                            name: name.to_string(),
                            source: format!("//{}/{name}", browser.host.address),
                            username: browser.host.username.clone(),
                            ..Share::default()
                        }))
                    }
                };
            }
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
                if browser.host.username.is_empty() {
                    ui.weak("If the host requires a login, right-click it and add a username.");
                }
            }
            None => {}
        }

        let mut list = false;
        ui.add_enabled_ui(enabled, |ui| {
            if !browser.host.username.is_empty() {
                ui.label(format!("SMB account: {}", browser.host.username));
                ui.weak("Your password is kept until iksplorer closes.");
                let password = ui.add(
                    egui::TextEdit::singleline(&mut browser.password)
                        .password(true)
                        .hint_text("SMB password")
                        .desired_width(260.),
                );
                list = password.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            }
            list |= ui
                .button(if at_host {
                    "List shares"
                } else {
                    "List folder"
                })
                .clicked();
        });
        if list {
            browser.submit(ui.ctx());
        }
        None
    }

    fn edit_window(&mut self, ctx: &egui::Context, editor: &mut EditHost) -> bool {
        let mut open = true;
        let mut save = false;
        let mut cancel = false;
        egui::Window::new(if editor.index.is_some() {
            "Edit SMB host"
        } else {
            "Add SMB host"
        })
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            egui::Grid::new("host-fields").show(ui, |ui| {
                field(ui, "Name", &mut editor.name, "Optional display name");
                field(
                    ui,
                    "Host address",
                    &mut editor.address,
                    "smb://192.168.178.4",
                );
                field(
                    ui,
                    "Username",
                    &mut editor.username,
                    "Optional for guest browsing",
                );
            });
            if let Some(error) = &editor.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.horizontal(|ui| {
                save = ui.button("Save").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if open && !cancel && save {
            let result =
                Host::parse(&editor.address, &editor.username, &editor.name).and_then(|host| {
                    if self.saved.iter().enumerate().any(|(index, saved)| {
                        Some(index) != editor.index
                            && saved.address == host.address
                            && saved.username == host.username
                    }) {
                        return Err("This host and username are already saved.".into());
                    }
                    let mut hosts = self.saved.clone();
                    if let Some(index) = editor.index {
                        hosts[index] = host;
                    } else {
                        hosts.push(host);
                    }
                    self.save(hosts)
                });
            match result {
                Ok(()) => {
                    if let Some(index) = editor.index
                        && let Some(browser) = &mut self.browser
                        && browser.index == index
                    {
                        let host = &self.saved[index];
                        if browser.host.address == host.address
                            && browser.host.username == host.username
                        {
                            browser.host.name.clone_from(&host.name);
                        } else {
                            *browser =
                                BrowseHost::open(index, host.clone(), &self.session_passwords, ctx);
                        }
                    }
                    return false;
                }
                Err(error) => editor.error = Some(error),
            }
        }
        open && !cancel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smb_rename_quotes_file_names_and_rejects_command_separators() {
        assert_eq!(
            rename_command("draft one.txt", "résumé (final).txt").unwrap(),
            "rename \"draft one.txt\" \"résumé (final).txt\""
        );
        for invalid in ["", "..", "a/b", "a\\b", "a;b", "a\"b", "a\nb", "*.txt"] {
            assert!(rename_command(invalid, "new").is_err());
            assert!(rename_command("old", invalid).is_err());
        }
    }

    #[test]
    fn host_addresses_normalize_without_accepting_share_paths() {
        let host = Host::parse("smb://192.168.178.4/", " demo ", "").unwrap();
        assert_eq!(host.address, "192.168.178.4");
        assert_eq!(host.username, "demo");
        assert_eq!(host.url(), "smb://192.168.178.4");
        assert_eq!(
            Host::parse("smb://[::1]", "", "").unwrap().url(),
            "smb://[::1]"
        );
        for invalid in [
            "smb://server/Projects",
            "smb://user@server",
            "--help",
            "https://server",
        ] {
            assert!(Host::parse(invalid, "", "").is_err());
        }
    }

    #[test]
    fn guest_and_authenticated_hosts_round_trip() {
        for username in ["", "demo"] {
            let host = Host::parse("smb://files.example", username, "Project server").unwrap();
            let text = host.config_line();
            let loaded = Host::from_config(config::values(&text, KEY).next().unwrap()).unwrap();
            assert_eq!(loaded.address, host.address);
            assert_eq!(loaded.username, username);
            assert_eq!(loaded.label(), "Project server");
        }
    }

    #[test]
    fn old_host_entries_use_their_addresses_as_labels() {
        let host = Host::from_config("smb://files.example\t").unwrap();
        assert_eq!(host.label(), "smb://files.example");
        assert!(Host::parse("files.example", "", "Two\tfields").is_err());
    }

    #[test]
    fn only_successful_sign_ins_update_the_password_for_that_account() {
        let host = Host::parse("smb://files.example", "demo", "").unwrap();
        let other_user = Host::parse("smb://files.example", "other", "").unwrap();
        let ctx = egui::Context::default();
        let mut passwords = SessionPasswords::new();
        let mut browser = BrowseHost::open(0, host.clone(), &passwords, &ctx);
        for (password, result) in [
            ("valid-test-password", Ok(Vec::new())),
            ("invalid-test-password", Err("Sign-in failed.".into())),
        ] {
            let (tx, rx) = mpsc::channel();
            assert!(tx.send(result).is_ok());
            browser.session_password = Some(password.into());
            browser.pending = Some(rx);
            browser.poll(&mut passwords);
        }
        assert_eq!(
            passwords.get(&host.account()).map(String::as_str),
            Some("valid-test-password"),
        );
        assert!(!passwords.contains_key(&other_user.account()));
        assert!(!host.config_line().contains("valid-test-password"));
    }

    #[test]
    fn discovery_lists_file_shares_without_printers_or_ipc() {
        let output = "Disk|Team Projects|Comment\nPrinter|Office Printer|\nIPC|IPC$|\nDisk|Home|\nDisk|Home|\n";
        assert_eq!(disk_shares(output), ["Home", "Team Projects"]);
    }
}
