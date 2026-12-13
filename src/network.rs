//! Saved SMB shares and on-demand CIFS mounts.

mod hosts;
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
use std::{
    io::{ErrorKind, Write, pipe},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

const KEY: &str = "network-share";
const STDIN_CREDENTIALS: &str = "credentials=/proc/self/fd/0";
/// mount.cifs signs in without a password for a share without a username.
const GUEST: &str = "guest";
/// How often to look for mount changes if the kernel cannot report them.
const MOUNT_FALLBACK_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Default, PartialEq, Eq)]
struct Share {
    name: String,
    source: String,
    username: String,
    folder: String,
    mount_at_startup: bool,
}

impl Share {
    fn validate(&self) -> Result<(), String> {
        if self.name.is_empty() {
            return Err("Enter a name for the share.".into());
        }
        let address = self
            .source
            .strip_prefix("//")
            .and_then(|s| s.split_once('/'));
        if !address.is_some_and(|(host, share)| {
            !host.is_empty()
                && !host.contains(char::is_whitespace)
                && !share.is_empty()
                && !share.contains('/')
        }) || self.source.contains([',', '\\'])
        {
            return Err("Enter an SMB address like //192.168.0.19/VOL1.".into());
        }
        if self.username.contains([',', '=']) || self.username.len() > 256 {
            return Err(
                "Enter an SMB username of up to 256 bytes without commas or equals signs.".into(),
            );
        }
        if !Path::new(&self.folder).is_absolute() {
            return Err("Enter an absolute path to the local mount folder.".into());
        }
        if [&self.name, &self.source, &self.username, &self.folder]
            .iter()
            .any(|value| value.contains(char::is_control))
        {
            return Err("Share fields cannot contain control characters.".into());
        }
        Ok(())
    }

    fn from_config(value: &str) -> Option<Self> {
        let fields: Vec<_> = value.split('\t').collect();
        let (name, source, username, folder, mount_at_startup) = match *fields.as_slice() {
            [name, source, username, folder] => (name, source, username, folder, false),
            [name, source, username, folder, "startup"] => (name, source, username, folder, true),
            _ => return None,
        };
        let share = Self {
            name: name.into(),
            source: source.into(),
            username: username.into(),
            folder: folder.into(),
            mount_at_startup,
        };
        share.validate().ok()?;
        Some(share)
    }

    fn config_line(&self) -> String {
        let startup = if self.mount_at_startup {
            "\tstartup"
        } else {
            ""
        };
        format!(
            "{KEY} = {}\t{}\t{}\t{}{startup}",
            self.name, self.source, self.username, self.folder
        )
    }

    fn open(&self, request: MountRequest) -> Result<Connection, String> {
        let folder = match std::fs::canonicalize(&self.folder) {
            Ok(folder) => folder,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return if matches!(request, MountRequest::Startup) {
                    Err(format!("The mount folder {} does not exist.", self.folder))
                } else {
                    Ok(Connection::MissingFolder(self.clone()))
                };
            }
            Err(error) => return Err(format!("Cannot access {}: {error}", self.folder)),
        };
        if self.is_mounted_at(&folder, &read_mounts()?)? {
            return Ok(Connection::Opened(folder, None));
        }
        if !folder.is_dir() {
            return Err(format!("{} is not a directory.", folder.display()));
        }
        let warning = match request {
            MountRequest::Open if self.guest() => {
                self.mount(&folder, "")?;
                None
            }
            MountRequest::Open => match self.mount_with_remembered_password(&folder) {
                Ok(true) => None,
                Ok(false) => return Ok(Connection::Password(self.clone(), None)),
                // A canceled or failed approval is not a problem with the password.
                Err(MountError::Approval(error)) => return Err(error),
                Err(MountError::Other(error)) => {
                    return Ok(Connection::Password(self.clone(), Some(error)));
                }
            },
            MountRequest::Startup => {
                self.mount_from_fstab(&folder)?;
                None
            }
            MountRequest::Password(login) => {
                self.mount(&folder, &login.password)?;
                if login.remember {
                    self.store_password(&login.password).err()
                } else {
                    None
                }
            }
        };
        Ok(Connection::Opened(folder, warning))
    }

    fn guest(&self) -> bool {
        self.username.is_empty()
    }

    /// The mount option that tells mount.cifs how to sign in.
    fn credentials_option(&self) -> &'static str {
        if self.guest() {
            GUEST
        } else {
            STDIN_CREDENTIALS
        }
    }

    fn mount_with_remembered_password(&self, folder: &Path) -> Result<bool, MountError> {
        let Some(password) = self.saved_password()? else {
            return Ok(false);
        };
        self.mount(folder, &password)?;
        Ok(true)
    }

    fn is_mounted_at(&self, folder: &Path, contents: &str) -> Result<bool, String> {
        let mut mounts = crate::filesystem::mounts(contents).filter(|(path, _, _)| path == folder);
        let Some((_, kind, source)) = mounts.next() else {
            return Ok(false);
        };
        if mounts.next().is_some() {
            return Err(format!("{} has overlapping mounts.", folder.display()));
        }
        if !matches!(kind, "cifs" | "smb3")
            || crate::filesystem::unescape_mount(source) != Path::new(&self.source)
        {
            return Err(format!(
                "{} is already used by another mount.",
                folder.display()
            ));
        }
        Ok(true)
    }

    fn unmount(&self) -> Result<Connection, String> {
        let folder = std::fs::canonicalize(&self.folder)
            .map_err(|error| format!("Cannot access {}: {error}", self.folder))?;
        if self.is_mounted_at(&folder, &read_mounts()?)? {
            let umount = [
                "/usr/bin/umount",
                "/bin/umount",
                "/run/current-system/sw/bin/umount",
            ]
            .into_iter()
            .find(|path| Path::new(path).is_file())
            .ok_or("Cannot find the system umount command.")?;
            let output = Command::new("pkexec")
                .args(["--disable-internal-agent", umount, "--"])
                .arg(&folder)
                .output()
                .map_err(|error| {
                    format!("Cannot start pkexec for administrator approval: {error}")
                })?;
            privileged_result(output, &format!("Could not unmount {}", folder.display()))?;
        }
        Ok(Connection::Unmounted(folder, PathBuf::from(&self.folder)))
    }

    fn keyring(&self, action: &str) -> Command {
        let mut command = Command::new("secret-tool");
        command.arg(action);
        if action == "store" {
            command.args([
                "--label",
                &format!("iksplorer SMB: {} ({})", self.source, self.username),
            ]);
        }
        command.args([
            "--",
            "application",
            "iksplorer-smb",
            "share",
            &self.source,
            "username",
            &self.username,
        ]);
        command
    }

    fn saved_password(&self) -> Result<Option<String>, String> {
        let output = match self.keyring("lookup").output() {
            Ok(output) => output,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("Cannot access the desktop keyring: {error}")),
        };
        if !keyring_matched(&output)? {
            return Ok(None);
        }
        String::from_utf8(output.stdout)
            .ok()
            .filter(|password| valid_password(password))
            .map(Some)
            .ok_or_else(|| "The password in the desktop keyring is invalid.".into())
    }

    fn store_password(&self, password: &str) -> Result<(), String> {
        let input = secret_input(password.as_bytes())?;
        let output = self
            .keyring("store")
            .stdin(input)
            .output()
            .map_err(keyring_start_error)?;
        if output.status.success() {
            Ok(())
        } else {
            Err("Could not save the password. Check that the desktop keyring is running and unlocked.".into())
        }
    }

    fn forget_password(&self) -> Result<Connection, String> {
        let output = self
            .keyring("clear")
            .output()
            .map_err(keyring_start_error)?;
        let cleared = keyring_matched(&output)?;
        Ok(Connection::Notice(if cleared {
            "The remembered password was removed."
        } else {
            "There was no remembered password for this SMB address and username."
        }))
    }

    fn fstab_entry(&self) -> Result<String, String> {
        let folder = std::fs::canonicalize(&self.folder)
            .map_err(|error| format!("Cannot access {}: {error}", self.folder))?;
        let folder = folder
            .to_str()
            .ok_or("The mount folder must be a UTF-8 path.")?;
        if !Path::new(folder).is_dir() || folder.chars().any(char::is_control) {
            return Err(
                "Choose an existing mount folder without control characters in its path.".into(),
            );
        }

        let source = escape_fstab(&self.source);
        let folder = escape_fstab(folder);
        let (uid, gid) = user_ids();
        let credentials = self.credentials_option();
        Ok(format!(
            "{source} {folder} cifs noauto,user,{credentials},uid={uid},gid={gid},nosuid,nodev,noexec 0 0"
        ))
    }

    /// Whether /etc/fstab lets this user mount the share without approval.
    fn fstab_allows_user_mount(&self, folder: &Path, contents: &str) -> bool {
        contents
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_ascii_whitespace();
                let source = fields.next()?;
                if source.starts_with('#') {
                    return None;
                }
                let target = filesystem::unescape_mount(fields.next()?);
                Some((source, target, fields.next()?, fields.next()?))
            })
            .find(|(_, target, _, _)| target == folder)
            .is_some_and(|(source, _, kind, options)| {
                let options = options.split(',');
                kind == "cifs"
                    && filesystem::unescape_mount(source) == Path::new(&self.source)
                    && options
                        .clone()
                        .any(|option| matches!(option, "user" | "users"))
                    && options
                        .filter(|option| {
                            option.starts_with("credentials=")
                                || option.starts_with("cred=")
                                || *option == GUEST
                        })
                        .eq([self.credentials_option()])
            })
    }

    fn mount_from_fstab(&self, folder: &Path) -> Result<(), String> {
        let contents = std::fs::read_to_string("/etc/fstab")
            .map_err(|error| format!("Cannot read /etc/fstab: {error}"))?;
        if !self.fstab_allows_user_mount(folder, &contents) {
            return Err("Authorize this share once in /etc/fstab. In Edit network share, use Copy /etc/fstab entry.".into());
        }
        let password = if self.guest() {
            String::new()
        } else {
            self.saved_password()?
                .ok_or("Open the share and select Remember password before the next startup.")?
        };
        self.user_mount(folder, &password)
    }

    fn mount_credentials(&self, password: &str) -> Result<Stdio, String> {
        secret_input(format!("username={}\npassword={password}\n", self.username).as_bytes())
    }

    /// Mounts with the options from /etc/fstab, as the user, without approval.
    fn user_mount(&self, folder: &Path, password: &str) -> Result<(), String> {
        // The helper uses /etc/fstab options when invoked by a non-root user.
        let mut command = Command::new(cifs_helper()?);
        command.env_clear().arg(&self.source).arg(folder);
        if !self.guest() {
            command.stdin(self.mount_credentials(password)?);
        }
        let output = command
            .output()
            .map_err(|error| format!("Cannot start mount.cifs: {error}"))?;
        command_result(output, &format!("Could not mount {}", self.source))
    }

    fn mount(&self, folder: &Path, password: &str) -> Result<(), MountError> {
        // A share authorized in /etc/fstab needs no administrator approval.
        let fstab = std::fs::read_to_string("/etc/fstab").unwrap_or_default();
        if self.fstab_allows_user_mount(folder, &fstab) {
            return Ok(self.user_mount(folder, password)?);
        }
        let helper = cifs_helper()?;
        let (uid, gid) = user_ids();
        let mut command = Command::new("pkexec");
        command
            .args(["--disable-internal-agent", helper, self.source.as_str()])
            .arg(folder)
            .args([
                "-o",
                &format!(
                    "{},uid={uid},gid={gid},nosuid,nodev",
                    self.credentials_option()
                ),
            ]);
        if !self.guest() {
            command.stdin(self.mount_credentials(password)?);
        }
        let output = command
            .output()
            .map_err(|e| format!("Cannot start pkexec for administrator approval: {e}"))?;
        privileged_result(output, &format!("Could not mount {}", self.source))
    }
}

/// Why a privileged command failed: approval, or the command itself.
enum MountError {
    Approval(String),
    Other(String),
}

impl From<String> for MountError {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}

impl From<MountError> for String {
    fn from(error: MountError) -> Self {
        match error {
            MountError::Approval(error) | MountError::Other(error) => error,
        }
    }
}

fn is_starting(starting: &[Share], share: &Share) -> bool {
    starting
        .iter()
        .any(|starting| starting.source == share.source && starting.folder == share.folder)
}

const STILL_STARTING: &str = "This share is still being mounted at startup.";

fn spawn_work(
    ctx: &egui::Context,
    action: impl FnOnce() -> Result<Connection, String> + Send + 'static,
) -> mpsc::Receiver<Result<Connection, String>> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    thread::spawn(move || {
        let _ = tx.send(action());
        ctx.request_repaint();
    });
    rx
}

fn receive<T>(
    slot: &mut Option<mpsc::Receiver<Result<T, String>>>,
    interrupted: &str,
) -> Option<Result<T, String>> {
    let result = match slot.as_ref()?.try_recv() {
        Ok(result) => result,
        Err(mpsc::TryRecvError::Empty) => return None,
        Err(mpsc::TryRecvError::Disconnected) => Err(interrupted.into()),
    };
    *slot = None;
    Some(result)
}

/// Sets `changed` whenever the kernel reports a change to this process's mount
/// table, so the app only rereads it then.
fn watch_mounts(ctx: &egui::Context, changed: Arc<AtomicBool>) {
    let ctx = ctx.clone();
    thread::spawn(move || {
        let notify = || {
            changed.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        };
        if let Ok(file) = std::fs::File::open("/proc/self/mountinfo") {
            let mut watched = libc::pollfd {
                fd: file.as_raw_fd(),
                events: libc::POLLPRI,
                revents: 0,
            };
            loop {
                // mountinfo reports POLLPRI | POLLERR after each mount or unmount.
                let ready = unsafe { libc::poll(&raw mut watched, 1, -1) };
                if ready > 0 {
                    notify();
                } else if ready < 0
                    && ErrorKind::Interrupted != std::io::Error::last_os_error().kind()
                {
                    break;
                }
            }
        }
        // Without notifications, check regularly instead.
        loop {
            thread::sleep(MOUNT_FALLBACK_INTERVAL);
            notify();
        }
    });
}

fn escape_fstab(field: &str) -> String {
    field.replace('\\', "\\134").replace(' ', "\\040")
}

fn cifs_helper() -> Result<&'static str, String> {
    [
        "/usr/sbin/mount.cifs",
        "/sbin/mount.cifs",
        "/usr/bin/mount.cifs",
        "/run/current-system/sw/bin/mount.cifs",
    ]
    .into_iter()
    .find(|path| Path::new(path).is_file())
    .ok_or_else(|| "Install cifs-utils to mount SMB shares.".into())
}

fn read_mounts() -> Result<String, String> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|error| format!("Cannot read current mounts: {error}"))
}

fn valid_password(password: &str) -> bool {
    password.len() <= 512 && !password.contains(['\n', '\r', '\0'])
}

fn secret_input(bytes: &[u8]) -> Result<Stdio, String> {
    let (reader, mut writer) =
        pipe().map_err(|e| format!("Cannot create credentials pipe: {e}"))?;
    writer
        .write_all(bytes)
        .map_err(|e| format!("Cannot send credentials: {e}"))?;
    drop(writer);
    Ok(Stdio::from(reader))
}

fn keyring_start_error(error: std::io::Error) -> String {
    if error.kind() == ErrorKind::NotFound {
        "Install secret-tool and run a Secret Service desktop keyring to remember passwords.".into()
    } else {
        format!("Cannot start secret-tool: {error}")
    }
}

fn keyring_matched(output: &Output) -> Result<bool, String> {
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) if output.stderr.is_empty() => Ok(false),
        _ => {
            Err("Cannot access the desktop keyring. Check that it is running and unlocked.".into())
        }
    }
}

fn mount_folder(text: &str) -> Result<&Path, String> {
    let path = Path::new(text.trim());
    if !path.is_absolute() || text.chars().any(char::is_control) {
        return Err("Enter an absolute path to the local mount folder.".into());
    }
    Ok(path)
}

fn create_mount_folder(text: &str) -> Result<(), String> {
    let folder = mount_folder(text)?;
    let failure = format!("Could not create {}", folder.display());
    match std::fs::create_dir_all(folder) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            let mkdir = [
                "/usr/bin/mkdir",
                "/bin/mkdir",
                "/run/current-system/sw/bin/mkdir",
            ]
            .into_iter()
            .find(|path| Path::new(path).is_file())
            .ok_or("Cannot find the system mkdir command.")?;
            let output = Command::new("pkexec")
                .args(["--disable-internal-agent", mkdir, "-p", "--"])
                .arg(folder)
                .output()
                .map_err(|e| format!("Cannot start pkexec for administrator approval: {e}"))?;
            Ok(privileged_result(output, &failure)?)
        }
        Err(error) => Err(format!("{failure}: {error}")),
    }
}

fn privileged_result(output: Output, failure: &str) -> Result<(), MountError> {
    match output.status.code() {
        Some(126) => Err(MountError::Approval("Administrator approval was canceled.".into())),
        Some(127) => Err(MountError::Approval("Administrator approval failed. Check that a desktop Polkit authentication agent is running and that you have administrator access.".into())),
        _ => Ok(command_result(output, failure)?),
    }
}

fn command_result(output: Output, failure: &str) -> Result<(), String> {
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr);
    let detail = detail.trim();
    if detail.is_empty() {
        Err(format!("{failure} ({})", output.status))
    } else {
        Err(format!("{failure}: {detail}"))
    }
}

fn user_ids() -> (libc::uid_t, libc::gid_t) {
    // These calls cannot fail.
    unsafe { (libc::getuid(), libc::getgid()) }
}

enum MountRequest {
    Open,
    Password(Credentials),
    Startup,
}

enum Connection {
    Password(Share, Option<String>),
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

struct Credentials {
    password: String,
    remember: bool,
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

struct MountSnapshot {
    contents: String,
    devices: Vec<filesystem::Device>,
    mounted: Vec<Share>,
}

impl MountSnapshot {
    fn new(contents: String, saved: Vec<Share>) -> Self {
        let devices = filesystem::parse_devices(&contents);
        let mounted = saved
            .into_iter()
            .filter(|share| {
                std::fs::canonicalize(&share.folder)
                    .is_ok_and(|folder| share.is_mounted_at(&folder, &contents) == Ok(true))
            })
            .collect();
        Self {
            contents,
            devices,
            mounted,
        }
    }
}

pub struct Shares {
    saved: Vec<Share>,
    hosts: hosts::Hosts,
    copied: Option<transfer::Selection>,
    delete_confirmation: Option<transfer::Selection>,
    editor: Option<Editor>,
    login: Option<Login>,
    missing_folder: Option<Share>,
    notice: Option<String>,
    pending: Option<mpsc::Receiver<Result<Connection, String>>>,
    startup: Option<mpsc::Receiver<Result<Connection, String>>>,
    /// Shares the startup mount is still working on.
    starting: Vec<Share>,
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
            login: None,
            missing_folder: None,
            notice: None,
            pending: None,
            startup: None,
            starting: Vec::new(),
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

    fn work(
        &mut self,
        ctx: &egui::Context,
        action: impl FnOnce() -> Result<Connection, String> + Send + 'static,
    ) {
        self.pending = Some(spawn_work(ctx, action));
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
        // Startup mounts use their own slot, so the rest of the network UI
        // stays usable while they wait for slow or unreachable servers.
        self.starting.clone_from(&shares);
        self.startup = Some(spawn_work(ctx, move || {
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
        }));
    }

    pub fn poll(&mut self, ctx: &egui::Context) -> Option<Result<ShareChange, String>> {
        self.hosts.poll();
        if let Some(result) = receive(&mut self.startup, "Mounting at startup was interrupted.") {
            self.starting.clear();
            // A reply to another operation may be waiting for the next frame.
            ctx.request_repaint();
            return self.apply(result, ctx);
        }
        let result = receive(
            &mut self.pending,
            "The network share operation was interrupted.",
        )?;
        self.apply(result, ctx)
    }

    fn apply(
        &mut self,
        result: Result<Connection, String>,
        ctx: &egui::Context,
    ) -> Option<Result<ShareChange, String>> {
        match result {
            Ok(Connection::Password(share, error)) => {
                self.login = Some(Login {
                    share,
                    credentials: Credentials {
                        password: String::new(),
                        remember: false,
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
                self.missing_folder = Some(share);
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
        if self.pending.is_some() {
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
                    if is_starting(&self.starting, saved) {
                        self.notice = Some(STILL_STARTING.into());
                        return None;
                    }
                    let saved = saved.clone();
                    self.work(ui.ctx(), move || saved.open(MountRequest::Open));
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

    pub fn can_manage_shares(&self) -> bool {
        self.pending.is_none()
            && self.login.is_none()
            && self.editor.is_none()
            && self.missing_folder.is_none()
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
        ui.add_enabled_ui(self.can_manage_shares(), |ui| {
            for (index, share) in self.saved.iter().enumerate() {
                ui.push_id(index, |ui| {
                    let mounted = self.mounted.contains(share);
                    let starting = is_starting(&self.starting, share);
                    let label = if starting {
                        format!("{} · Mounting…", share.name)
                    } else if mounted {
                        format!("{} · Mounted", share.name)
                    } else {
                        share.name.clone()
                    };
                    let row = ui.selectable_label(false, label).on_hover_text(format!(
                        "{}\n{}\nClick to open or connect",
                        share.source, share.folder
                    ));
                    if row.clicked() && !starting {
                        connect = Some(share.clone());
                    }
                    row.context_menu(|ui| {
                        if ui
                            .add_enabled(mounted && !starting, egui::Button::new("Unmount"))
                            .clicked()
                        {
                            unmount = Some(share.clone());
                            ui.close();
                        }
                        if ui.button("Edit…").clicked() {
                            self.editor = Some(Editor {
                                index: Some(index),
                                share: share.clone(),
                                error: None,
                                folder_created: false,
                                startup_entry_copied: false,
                            });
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
            }
        });
        if self.pending.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Working…");
            });
        }
        if let Some(share) = connect {
            self.work(ui.ctx(), move || share.open(MountRequest::Open));
        }
        if let Some(share) = unmount {
            self.work(ui.ctx(), move || share.unmount());
        }
        if let Some(share) = forget {
            self.work(ui.ctx(), move || share.forget_password());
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
                    self.work(ctx, move || Ok(Connection::RemoteMutation(entries.trash())));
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
            egui::Window::new("Network share password")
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

        if let Some(share) = self.missing_folder.take() {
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
                self.work(ctx, move || {
                    create_mount_folder(&share.folder)?;
                    share.open(MountRequest::Open)
                });
            } else if open && !cancel {
                self.missing_folder = Some(share);
            }
        }

        if let Some(mut editor) = self.editor.take() {
            let mut open = true;
            let mut save = false;
            let mut create = false;
            let mut copy_startup_entry = false;
            let mut add_host = false;
            let busy = self.pending.is_some();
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
                self.work(ctx, move || {
                    Ok(Connection::EditorFolder(create_mount_folder(&folder)))
                });
            }
            if copy_startup_entry {
                editor.startup_entry_copied = false;
                match editor.validated_share() {
                    Ok(share) => self.work(ctx, move || {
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

        if let Some(mut login) = self.login.take() {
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
            if open && !cancel {
                if connect {
                    if valid_password(&login.credentials.password) {
                        self.work(ctx, move || {
                            login.share.open(MountRequest::Password(login.credentials))
                        });
                        return;
                    }
                    login.error = Some(
                        "Use a password of up to 512 bytes without line breaks or NUL characters."
                            .into(),
                    );
                }
                self.login = Some(login);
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

    #[test]
    fn share_settings_round_trip_with_spaces() {
        for mount_at_startup in [false, true] {
            let share = Share {
                name: "Office files".into(),
                source: "//192.168.0.19/Team Files".into(),
                username: "mahu".into(),
                folder: "/media/Office Files".into(),
                mount_at_startup,
            };
            let text = share.config_line();
            let value = config::values(&text, KEY).next().unwrap();
            assert_eq!(
                value.split('\t').count(),
                if mount_at_startup { 5 } else { 4 }
            );
            assert!(Share::from_config(value).is_some_and(|loaded| loaded == share));
        }
    }

    #[test]
    fn startup_requires_the_configured_share_folder_and_credentials_pipe() {
        let share = Share {
            source: "//server/Office files".into(),
            username: "demo".into(),
            ..Share::default()
        };
        let folder = Path::new("/media/Share files");
        let entry = format!(
            "{} {} cifs noauto,user,{STDIN_CREDENTIALS},nosuid,nodev,noexec 0 0",
            escape_fstab(&share.source),
            escape_fstab(folder.to_str().unwrap()),
        );
        assert!(share.fstab_allows_user_mount(folder, &entry));
        for invalid in [
            format!("# {entry}"),
            entry.replace("//server/", "//other/"),
            entry.replace("/media/", "/mnt/"),
            entry.replace("cifs", "nfs"),
            entry.replace(",user,", ","),
            entry.replace(STDIN_CREDENTIALS, "credentials=/root/password"),
            entry.replace(
                STDIN_CREDENTIALS,
                &format!("{STDIN_CREDENTIALS},cred=/tmp/wrong"),
            ),
        ] {
            assert!(!share.fstab_allows_user_mount(folder, &invalid));
        }

        // A guest share needs the guest option instead of the password pipe.
        let guest = Share {
            username: String::new(),
            ..share.clone()
        };
        let guest_entry = entry.replace(STDIN_CREDENTIALS, GUEST);
        assert!(guest.fstab_allows_user_mount(folder, &guest_entry));
        assert!(!guest.fstab_allows_user_mount(folder, &entry));
        assert!(!share.fstab_allows_user_mount(folder, &guest_entry));
        assert!(!guest.fstab_allows_user_mount(
            folder,
            &entry.replace(STDIN_CREDENTIALS, &format!("{GUEST},{STDIN_CREDENTIALS}"))
        ));
    }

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
        let reply = shares
            .startup
            .take()
            .unwrap()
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

    #[test]
    fn mount_status_requires_a_matching_source_and_folder() {
        let share = Share {
            source: "//server/Shared files".into(),
            ..Share::default()
        };
        let folder = Path::new("/media/Shared files");
        let matching =
            "31 19 0:44 / /media/Shared\\040files rw - cifs //server/Shared\\040files rw";
        let unrelated = "32 19 0:45 / /media/Shared\\040files rw - ext4 /dev/sdb1 rw";
        assert_eq!(share.is_mounted_at(folder, matching), Ok(true));
        assert_eq!(share.is_mounted_at(Path::new("/mnt"), matching), Ok(false));
        assert!(share.is_mounted_at(folder, unrelated).is_err());
        let different_share = Share {
            source: "//server/Other files".into(),
            ..Share::default()
        };
        assert!(different_share.is_mounted_at(folder, matching).is_err());
        assert!(
            share
                .is_mounted_at(folder, &format!("{matching}\n{unrelated}"))
                .is_err()
        );
    }

    #[test]
    fn missing_mount_folder_can_be_created_with_parents() {
        let root = std::env::temp_dir().join(format!(
            "iksplorer-network-folder-test-{}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        let folder = root.join("parent").join("Shared files");
        let share = Share {
            folder: folder.to_str().unwrap().into(),
            ..Share::default()
        };
        assert!(matches!(
            share.open(MountRequest::Open),
            Ok(Connection::MissingFolder(_))
        ));
        assert!(share.open(MountRequest::Startup).is_err());
        assert!(!folder.exists());
        create_mount_folder(&share.folder).unwrap();
        assert!(folder.is_dir());

        let file = root.join("file");
        std::fs::write(&file, "keep").unwrap();
        assert!(create_mount_folder(file.to_str().unwrap()).is_err());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "keep");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn credentials_pipe_preserves_password_bytes() {
        let password = " spaces,= and café ";
        let output = Command::new("cat")
            .stdin(secret_input(password.as_bytes()).unwrap())
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, password.as_bytes());
    }

    #[test]
    fn share_settings_reject_extra_options_and_relative_mount_folders() {
        for (source, folder) in [
            ("//server/share,noperm", "/mnt/shared"),
            ("//server/share/subfolder", "/mnt/shared"),
            ("//server/share", "relative/path"),
        ] {
            let share = Share {
                name: "Shared".into(),
                source: source.into(),
                username: "mahu".into(),
                folder: folder.into(),
                mount_at_startup: false,
            };
            assert!(share.validate().is_err());
        }
    }
}
