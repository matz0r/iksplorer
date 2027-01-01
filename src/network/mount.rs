//! Saved SMB shares mounted with CIFS: validation, mounting through Polkit or
//! /etc/fstab, the desktop keyring, and the mount status.

use crate::filesystem;
use eframe::egui;
use std::{
    io::{ErrorKind, Write, pipe},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

pub(super) const KEY: &str = "network-share";
const STDIN_CREDENTIALS: &str = "credentials=/proc/self/fd/0";
/// mount.cifs signs in without a password for a share without a username.
const GUEST: &str = "guest";
/// How often to look for mount changes if the kernel cannot report them.
const MOUNT_FALLBACK_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Share {
    pub(super) name: String,
    pub(super) source: String,
    pub(super) username: String,
    pub(super) folder: String,
    pub(super) mount_at_startup: bool,
}

impl Share {
    pub(super) fn validate(&self) -> Result<(), String> {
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

    pub(super) fn from_config(value: &str) -> Option<Self> {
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

    pub(super) fn config_line(&self) -> String {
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

    pub(super) fn open(&self, request: MountRequest) -> Result<Opened, String> {
        let folder = match std::fs::canonicalize(&self.folder) {
            Ok(folder) => folder,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return if matches!(request, MountRequest::Startup) {
                    Err(format!("The mount folder {} does not exist.", self.folder))
                } else {
                    Ok(Opened::MissingFolder)
                };
            }
            Err(error) => return Err(format!("Cannot access {}: {error}", self.folder)),
        };
        if self.is_mounted_at(&folder, &read_mounts()?)? {
            return Ok(Opened::Mounted(folder, None));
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
                Ok(false) => return Ok(Opened::Password(None)),
                // A canceled or failed approval is not a problem with the password.
                Err(MountError::Approval(error)) => return Err(error),
                Err(MountError::Other(error)) => return Ok(Opened::Password(Some(error))),
            },
            MountRequest::Startup => {
                self.mount_from_fstab(&folder)?;
                None
            }
            MountRequest::Password(login) => {
                // Ask again after a failed sign-in, with the reason.
                match self.mount(&folder, &login.password) {
                    Ok(()) => {}
                    Err(MountError::Approval(error)) => return Err(error),
                    Err(MountError::Other(error)) => return Ok(Opened::Password(Some(error))),
                }
                if login.remember {
                    self.store_password(&login.password).err()
                } else {
                    None
                }
            }
        };
        Ok(Opened::Mounted(folder, warning))
    }

    pub(super) fn guest(&self) -> bool {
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

    pub(super) fn is_mounted_at(&self, folder: &Path, contents: &str) -> Result<bool, String> {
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

    /// Unmounts the share and returns its mount folder.
    pub(super) fn unmount(&self) -> Result<PathBuf, String> {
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
        Ok(folder)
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

    /// Removes the remembered password; false if there was none.
    pub(super) fn forget_password(&self) -> Result<bool, String> {
        let output = self
            .keyring("clear")
            .output()
            .map_err(keyring_start_error)?;
        keyring_matched(&output)
    }

    pub(super) fn fstab_entry(&self) -> Result<String, String> {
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
    pub(super) fn fstab_allows_user_mount(&self, folder: &Path, contents: &str) -> bool {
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
                    "{},uid={uid},gid={gid},nosuid,nodev,noexec",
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

/// Sets `changed` whenever the kernel reports a change to this process's mount
/// table, so the app only rereads it then.
pub(super) fn watch_mounts(ctx: &egui::Context, changed: Arc<AtomicBool>) {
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

pub(super) fn read_mounts() -> Result<String, String> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|error| format!("Cannot read current mounts: {error}"))
}

pub(super) fn valid_password(password: &str) -> bool {
    password.len() <= 512 && !password.contains(['\n', '\r', '\0'])
}

pub(super) fn secret_input(bytes: &[u8]) -> Result<Stdio, String> {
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

pub(super) fn mount_folder(text: &str) -> Result<&Path, String> {
    let path = Path::new(text.trim());
    if !path.is_absolute() || text.chars().any(char::is_control) {
        return Err("Enter an absolute path to the local mount folder.".into());
    }
    Ok(path)
}

pub(super) fn create_mount_folder(text: &str) -> Result<(), String> {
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

/// What opening a share led to.
pub(super) enum Opened {
    /// Mounted at this folder, with a warning such as a failure to remember
    /// the password.
    Mounted(PathBuf, Option<String>),
    /// A password is needed, with the reason the last attempt failed.
    Password(Option<String>),
    /// The mount folder does not exist yet.
    MissingFolder,
}

pub(super) enum MountRequest {
    Open,
    Password(Credentials),
    Startup,
}

pub(super) struct Credentials {
    pub(super) password: String,
    pub(super) remember: bool,
}

pub(super) struct MountSnapshot {
    pub(super) contents: String,
    pub(super) devices: Vec<filesystem::Device>,
    pub(super) mounted: Vec<Share>,
}

impl MountSnapshot {
    pub(super) fn new(contents: String, saved: Vec<Share>) -> Self {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;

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
            Ok(Opened::MissingFolder)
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
