//! Local copies of SMB files opened in other apps.
//!
//! A copy that fits comfortably goes into the RAM-backed runtime folder, so
//! nothing of it reaches the disk and logging out removes it. Larger files, or
//! files of unknown size, go to the cache folder on disk. Copies are removed
//! when iksplorer exits, and leftovers from crashes are swept at startup.

use std::{
    ffi::{CString, OsString},
    fs::{self, DirBuilder, Permissions},
    io,
    mem::MaybeUninit,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime},
};

const PREFIX: &str = "iksplorer-smb-";
/// Copies older than this are left over from a run that did not exit cleanly.
const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Folders created by this run, removed on exit.
static CREATED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Creates a private folder for one opened file of `size` bytes.
pub(super) fn create_folder(size: Option<u64>) -> Result<PathBuf, String> {
    let runtime = runtime_root();
    let root = match (&runtime, size) {
        // Leave plenty of headroom: other programs use the runtime folder too.
        (Some(runtime), Some(size)) if free_bytes(runtime).is_some_and(|free| size <= free / 4) => {
            runtime.clone()
        }
        _ => cache_root()
            .or(runtime)
            .ok_or("Cannot find a folder for the temporary copy: HOME is not set.")?,
    };
    if let (Some(size), Some(free)) = (size, free_bytes(&root))
        && size > free
    {
        return Err(format!(
            "Not enough free space in {} to open this file.",
            root.display()
        ));
    }
    let folder = make_temp_dir(&root)
        .map_err(|error| format!("Cannot create a temporary folder for this SMB file: {error}"))?;
    CREATED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(folder.clone());
    Ok(folder)
}

/// Forgets and removes a folder whose download failed.
pub(super) fn discard(folder: &Path) {
    CREATED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|created| created != folder);
    let _ = remove(folder);
}

/// Removes the copies this run opened. Apps that still have one open keep
/// reading it, but cannot open it again.
pub fn remove_this_run() {
    let folders = std::mem::take(
        &mut *CREATED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    for folder in folders {
        let _ = remove(&folder);
    }
}

/// Removes copies left over by runs that ended without cleaning up. Copies
/// another running iksplorer opened recently are kept.
pub fn sweep_stale() {
    let now = SystemTime::now();
    for root in [runtime_root(), cache_root()].into_iter().flatten() {
        sweep(&root, now);
    }
}

fn sweep(root: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let uid = unsafe { libc::getuid() };
    for entry in entries.flatten() {
        if !entry.file_name().as_bytes().starts_with(PREFIX.as_bytes()) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let stale = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_AFTER);
        // Never follow a link or touch someone else's folder.
        if stale && metadata.is_dir() && !metadata.is_symlink() && metadata.uid() == uid {
            let _ = remove(&entry.path());
        }
    }
}

fn remove(folder: &Path) -> io::Result<()> {
    // Opened copies are made read-only; their folder stays writable.
    fs::remove_dir_all(folder)
}

fn runtime_root() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute() && root.is_dir())
}

fn cache_root() -> Option<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    let root = cache.join("iksplorer").join("smb-open");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .ok()?;
    // An existing folder keeps its mode: make sure only this user can read it.
    fs::set_permissions(&root, Permissions::from_mode(0o700)).ok()?;
    Some(root)
}

fn free_bytes(path: &Path) -> Option<u64> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stats = MaybeUninit::<libc::statvfs>::uninit();
    // statvfs fills the struct when it returns 0.
    let stats = unsafe {
        if libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
            return None;
        }
        stats.assume_init()
    };
    // The field types differ between targets; they are u64 on 64-bit Linux.
    #[allow(clippy::useless_conversion)]
    u64::from(stats.f_bavail).checked_mul(u64::from(stats.f_frsize))
}

/// Creates a new folder only this user can access, inside `root`.
fn make_temp_dir(root: &Path) -> io::Result<PathBuf> {
    let mut template = CString::new(root.join(format!("{PREFIX}XXXXXX")).as_os_str().as_bytes())?
        .into_bytes_with_nul();
    // mkdtemp picks a unique owned directory and creates it with mode 0700.
    if unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) }.is_null() {
        return Err(io::Error::last_os_error());
    }
    template.pop();
    Ok(PathBuf::from(OsString::from_vec(template)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_removes_only_stale_copy_folders() {
        let root =
            std::env::temp_dir().join(format!("iksplorer-opened-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        let copy = make_temp_dir(&root).unwrap();
        let file = copy.join("report.pdf");
        fs::write(&file, b"data").unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o400)).unwrap();
        let other = root.join("unrelated");
        fs::create_dir(&other).unwrap();

        sweep(&root, SystemTime::now());
        assert!(copy.is_dir(), "a recent copy is kept");

        sweep(&root, SystemTime::now() + STALE_AFTER);
        assert!(!copy.exists(), "a stale copy is removed");
        assert!(other.is_dir(), "other folders are kept");
        fs::remove_dir_all(root).unwrap();
    }
}
