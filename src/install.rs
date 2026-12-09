//! Per-user installation ("Install" button and `--install`): copies this
//! binary to ~/.local/bin/iksplorer and adds a menu entry (also offered under
//! "Open with" for folders) and icon below $XDG_DATA_HOME, so the download can
//! be deleted. No administrator rights needed.
//!
//! Never executes an installed binary to ask its version; the version is kept
//! in a `.version` file next to it instead.

use std::path::{Path, PathBuf};

const DESKTOP_FILE: &str = "applications/iksplorer.desktop";
const ICON_FILE: &str = "icons/hicolor/scalable/apps/iksplorer.svg";
const ICON_SVG: &[u8] = include_bytes!("../assets/icon.svg");

fn data_dir() -> Result<PathBuf, String> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .ok_or_else(|| "Can't find the user data folder.".into())
}

fn exe_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("$HOME is not set.")?;
    Ok(PathBuf::from(home).join(".local/bin/iksplorer"))
}

fn integration_exists() -> bool {
    data_dir().is_ok_and(|dir| dir.join(DESKTOP_FILE).is_file() && dir.join(ICON_FILE).is_file())
}

/// Whether an installed copy exists (to word the button's tooltip).
pub fn has_installed_copy() -> bool {
    exe_path().is_ok_and(|p| p.is_file())
}

/// Path of the installed copy (it may not exist yet).
pub fn installed_exe() -> Result<PathBuf, String> {
    exe_path()
}

/// Running from the installed location (the only copy that updates itself).
pub fn is_installed_copy() -> bool {
    let (Ok(target), Ok(exe)) = (exe_path(), std::env::current_exe()) else {
        return false;
    };
    target.is_file() && std::fs::canonicalize(exe).ok() == std::fs::canonicalize(target).ok()
}

/// Whether to offer the Install button: not installed yet, menu entry missing,
/// or this binary is a newer version / a different build of the same version.
pub fn available() -> bool {
    let (Ok(target), Ok(exe)) = (exe_path(), std::env::current_exe()) else {
        return false;
    };
    needs_install(&exe, &target, integration_exists())
}

fn needs_install(exe: &Path, target: &Path, integrated: bool) -> bool {
    if !target.is_file() {
        return true;
    }
    if let Ok(version) = std::fs::read_to_string(target.with_extension("version"))
        && let Ok(installed) = semver::Version::parse(version.trim())
        && installed > semver::Version::parse(env!("CARGO_PKG_VERSION")).unwrap()
    {
        return false;
    }
    if !integrated {
        return true;
    }
    if std::fs::canonicalize(exe).ok() == std::fs::canonicalize(target).ok() {
        return false;
    }
    // Also offer installation for a rebuilt binary with the same package version.
    match (std::fs::read(exe), std::fs::read(target)) {
        (Ok(a), Ok(b)) => a != b,
        _ => true,
    }
}

/// Installs this binary and returns the installed path.
pub fn install() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Can't find this program: {e}"))?;
    let target = exe_path()?;
    let dir = target.parent().expect("path has a parent");
    std::fs::create_dir_all(dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    if std::fs::canonicalize(&exe).ok() != std::fs::canonicalize(&target).ok() {
        replace(&exe, &target)?;
    }
    integrate(&target)?;
    std::fs::write(target.with_extension("version"), env!("CARGO_PKG_VERSION"))
        .map_err(|e| format!("Can't save the installed version: {e}"))?;
    Ok(target)
}

/// Copies to a temporary file first, then renames it over the target: a
/// running executable (an open installed copy) can't be overwritten in place,
/// but it can be replaced.
fn replace(exe: &Path, target: &Path) -> Result<(), String> {
    let staged = target.with_extension(format!("new-{}", std::process::id()));
    std::fs::copy(exe, &staged).map_err(|e| format!("Can't copy the program: {e}"))?;
    if let Err(e) = std::fs::rename(&staged, target) {
        let _ = std::fs::remove_file(&staged);
        return Err(format!("Can't install {}: {e}", target.display()));
    }
    Ok(())
}

fn integrate(target: &Path) -> Result<(), String> {
    let data = data_dir()?;
    let desktop = data.join(DESKTOP_FILE);
    let icon = data.join(ICON_FILE);
    for path in [&desktop, &icon] {
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    }
    std::fs::write(&icon, ICON_SVG).map_err(|e| format!("Can't write the icon: {e}"))?;
    let entry = format!(
        "[Desktop Entry]\nName=iksplorer\nComment=Browse files and folders\n\
         Exec={} %f\nIcon=iksplorer\nType=Application\nCategories=System;FileManager;Utility;\n\
         MimeType=inode/directory;\nStartupWMClass=iksplorer\nStartupNotify=true\n",
        exec_quote(&target.to_string_lossy())
    );
    std::fs::write(&desktop, entry).map_err(|e| format!("Can't write the menu entry: {e}"))?;
    refresh_icon_cache(&data.join("icons/hicolor"));
    // Makes "Open with" pick up the MimeType list; harmless if missing.
    let _ = std::process::Command::new("update-desktop-database")
        .arg(data.join("applications"))
        .output();
    Ok(())
}

/// Menus and taskbars (GTK) trust an existing icon-theme.cache and don't see
/// an icon added after it was made: rebuild it, or remove it if that fails,
/// so they look in the folders again.
fn refresh_icon_cache(theme: &Path) {
    let cache = theme.join("icon-theme.cache");
    if !cache.exists() {
        return;
    }
    let rebuilt = std::process::Command::new("gtk-update-icon-cache")
        .args(["-f", "-t", "-q"])
        .arg(theme)
        .status()
        .is_ok_and(|s| s.success());
    if !rebuilt {
        let _ = std::fs::remove_file(cache);
    }
}

/// Quotes a path for a desktop entry's Exec key: quoted-argument escaping
/// first, then the general string escaping of the value.
fn exec_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '`' | '$' => out.push_str(&format!("\\{c}")),
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Starts the installed copy at the folder `open`. Errors if it can't be
/// started or exits right away, so the caller keeps its window open.
pub fn launch(target: &Path, open: &Path) -> Result<(), String> {
    let mut child = std::process::Command::new(target)
        .arg(open)
        .spawn()
        .map_err(|e| format!("Installed, but can't start {}: {e}", target.display()))?;
    std::thread::sleep(std::time::Duration::from_millis(500));
    match child.try_wait() {
        Ok(Some(status)) => Err(format!(
            "Installed, but the installed copy exited right away ({status})."
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_missing_equal_rebuilt_newer_and_incomplete_installations() {
        let dir =
            std::env::temp_dir().join(format!("iksplorer-install-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("download");
        let target = dir.join("iksplorer");
        std::fs::write(&exe, b"new").unwrap();
        assert!(needs_install(&exe, &target, true));
        std::fs::write(&target, b"new").unwrap();
        assert!(!needs_install(&exe, &target, true));
        assert!(needs_install(&exe, &target, false));
        std::fs::write(&target, b"old").unwrap();
        assert!(needs_install(&exe, &target, true));
        std::fs::write(target.with_extension("version"), env!("CARGO_PKG_VERSION")).unwrap();
        assert!(needs_install(&exe, &target, true));
        std::fs::write(target.with_extension("version"), "999.0.0").unwrap();
        assert!(!needs_install(&exe, &target, true));
        assert!(!needs_install(&target, &target, true));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replaces_target() {
        let dir =
            std::env::temp_dir().join(format!("iksplorer-replace-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("download");
        let target = dir.join("iksplorer");
        std::fs::write(&exe, b"new").unwrap();
        std::fs::write(&target, b"old").unwrap();
        replace(&exe, &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exec_quote_escapes() {
        assert_eq!(exec_quote("/home/a b/x"), "\"/home/a b/x\"");
        assert_eq!(exec_quote("/a$\"%"), "\"/a\\$\\\"%%\"");
    }
}
