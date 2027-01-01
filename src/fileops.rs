//! Copying files and folders, and extracting archives. Both can take a
//! while, so they are meant to run on a background thread.

use crate::transfers::Progress;
use std::{
    ffi::CString,
    fs, io,
    os::fd::AsRawFd,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

pub fn rename(source: &Path, name: &str) -> Result<(), String> {
    if name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\0']) {
        return Err("Enter a valid file or folder name.".into());
    }
    let target = source.with_file_name(name);
    let result = match rename_no_replace(source, &target) {
        // A case-insensitive filesystem, such as an SMB share, finds the item
        // itself under a name that differs only in case.
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists
                && case_only_change(source, &target) =>
        {
            fs::rename(source, &target)
        }
        result => result,
    };
    result.map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            format!("“{name}” already exists.")
        } else {
            format!("Could not rename the item: {error}")
        }
    })
}

/// Renames within one folder without replacing anything at `target`,
/// including a dangling symbolic link.
fn rename_no_replace(source: &Path, target: &Path) -> io::Result<()> {
    let c_source = CString::new(source.as_os_str().as_bytes())?;
    let c_target = CString::new(target.as_os_str().as_bytes())?;
    let status = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            c_source.as_ptr(),
            libc::AT_FDCWD,
            c_target.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if status == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // NFS, most FUSE filesystems (such as sshfs) and some kernels or
    // sandboxes do not support the flag. Anything else is a real failure.
    match error.raw_os_error() {
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => rename_checked(source, target),
        _ => Err(error),
    }
}

/// The fallback when the filesystem cannot refuse an existing name itself.
fn rename_checked(source: &Path, target: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(source)?.is_dir() {
        // A hard link fails atomically if the name is taken. It links a
        // symbolic link itself, not what it points to.
        match fs::hard_link(source, target) {
            Ok(()) => {
                return fs::remove_file(source).inspect_err(|_| {
                    let _ = fs::remove_file(target);
                });
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(error),
            // The filesystem has no hard links: check, then rename.
            Err(_) => {}
        }
    }
    // Not atomic: an item created at `target` in between could be replaced
    // (for a folder, only an empty one). This is the best these filesystems allow.
    match fs::symlink_metadata(target) {
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::rename(source, target),
        Err(error) => Err(error),
    }
}

/// Whether `target` differs from `source` only in letter case and names the
/// same item, as it does on a case-insensitive filesystem.
fn case_only_change(source: &Path, target: &Path) -> bool {
    let (Some(old), Some(new)) = (
        source.file_name().and_then(|name| name.to_str()),
        target.file_name().and_then(|name| name.to_str()),
    ) else {
        return false;
    };
    old != new
        && old.to_lowercase() == new.to_lowercase()
        && fs::symlink_metadata(source)
            .ok()
            .zip(fs::symlink_metadata(target).ok())
            .is_some_and(|(a, b)| a.dev() == b.dev() && a.ino() == b.ino())
}

/// Copies `sources` (files, folders with everything in them, symbolic links
/// as links) into `dir`. A name that is taken there gets a number, as
/// "name (2).txt". Returns the new paths.
pub fn copy_into(
    sources: &[PathBuf],
    dir: &Path,
    progress: &mut Progress,
) -> Result<Vec<PathBuf>, String> {
    let total = total_size(sources, progress).map_err(|error| error.to_string())?;
    progress.begin("Copying", total);
    let mut copied = Vec::new();
    for source in sources {
        progress
            .check_cancelled()
            .map_err(|error| error.to_string())?;
        let name = source
            .file_name()
            .ok_or_else(|| format!("Can't copy {}", source.display()))?;
        if dir.starts_with(source) {
            return Err(format!(
                "Can't copy \"{}\" into itself.",
                name.to_string_lossy()
            ));
        }
        let target = free_name(dir, &name.to_string_lossy());
        copy(source, &target, progress)
            .map_err(|e| format!("Copying \"{}\" failed: {e}", name.to_string_lossy()))?;
        copied.push(target);
        progress.item_done();
    }
    Ok(copied)
}

/// Moves `sources` into `dir`, numbering taken names like [`copy_into`].
/// Across file systems it copies, then removes the original. Returns the new
/// paths; something already in `dir` stays where it is.
pub fn move_into(
    sources: &[PathBuf],
    dir: &Path,
    progress: &mut Progress,
) -> Result<Vec<PathBuf>, String> {
    // Renames on the same filesystem move entries without copying bytes.
    progress.begin("Moving", None);
    let mut moved = Vec::new();
    for source in sources {
        progress
            .check_cancelled()
            .map_err(|error| error.to_string())?;
        let name = source
            .file_name()
            .ok_or_else(|| format!("Can't move {}", source.display()))?;
        progress.current(name);
        let failed = |e: io::Error| format!("Moving \"{}\" failed: {e}", name.to_string_lossy());
        if source.parent() == Some(dir) {
            moved.push(source.clone());
            progress.item_done();
            continue;
        }
        if dir.starts_with(source) {
            return Err(format!(
                "Can't move \"{}\" into itself.",
                name.to_string_lossy()
            ));
        }
        let target = free_name(dir, &name.to_string_lossy());
        progress.check_cancelled().map_err(failed)?;
        match fs::rename(source, &target) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                copy(source, &target, progress).map_err(failed)?;
                let directory = fs::symlink_metadata(source).map_err(failed)?.is_dir();
                progress.check_cancelled().map_err(failed)?;
                let removed = if directory {
                    fs::remove_dir_all(source)
                } else {
                    fs::remove_file(source)
                };
                removed.map_err(failed)?;
            }
            Err(e) => return Err(failed(e)),
        }
        moved.push(target);
        progress.item_done();
    }
    Ok(moved)
}

/// Moves `paths` to the trash, where they can be restored from.
pub fn trash(paths: &[PathBuf]) -> Result<(), String> {
    run(Command::new("gio").arg("trash").arg("--").args(paths))
        .map_err(|e| format!("Moving to the trash failed: {e}"))
}

pub fn transfer_source(paths: &[PathBuf]) -> String {
    let first = paths.first().and_then(|path| path.parent());
    match first {
        Some(parent) if paths.iter().all(|path| path.parent() == Some(parent)) => {
            parent.display().to_string()
        }
        _ => "Multiple folders".into(),
    }
}

pub fn total_size(paths: &[PathBuf], progress: &mut Progress) -> io::Result<Option<u64>> {
    let total = paths.iter().try_fold(0_u64, |total, path| {
        total.checked_add(tree_size(path, progress)?)
    });
    progress.check_cancelled()?;
    Ok(total)
}

fn tree_size(path: &Path, progress: &mut Progress) -> Option<u64> {
    progress.check_cancelled().ok()?;
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.is_dir() {
        fs::read_dir(path).ok()?.try_fold(0_u64, |total, entry| {
            total.checked_add(tree_size(&entry.ok()?.path(), progress)?)
        })
    } else {
        Some(if metadata.is_file() {
            metadata.len()
        } else {
            0
        })
    }
}

fn copy(source: &Path, target: &Path, progress: &mut Progress) -> io::Result<()> {
    progress.check_cancelled()?;
    let meta = fs::symlink_metadata(source)?;
    progress.current(source.file_name().unwrap_or(source.as_os_str()));
    if meta.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(source)?, target)
    } else if meta.is_dir() {
        fs::create_dir(target)?;
        let result = (|| {
            for entry in fs::read_dir(source)? {
                let entry = entry?;
                copy(&entry.path(), &target.join(entry.file_name()), progress)?;
            }
            fs::set_permissions(target, meta.permissions())
        })();
        if result.is_err() {
            let _ = fs::remove_dir(target);
        }
        result
    } else if meta.is_file() {
        let mut input = fs::File::open(source)?;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?;
        let result = copy_data(&mut input, &mut output, progress)
            .and_then(|()| output.set_permissions(meta.permissions()));
        if result.is_err() {
            drop(output);
            let _ = fs::remove_file(target);
        }
        result
    } else {
        fs::copy(source, target).map(|amount| progress.bytes_written(amount))
    }
}

fn copy_data(
    input: &mut fs::File,
    output: &mut fs::File,
    progress: &mut Progress,
) -> io::Result<()> {
    if input.metadata()?.dev() != output.metadata()?.dev() {
        return progress.copy(input, output).map(|_| ());
    }
    const CHUNK: usize = 8 * 1024 * 1024;
    loop {
        progress.check_cancelled()?;
        // Null offset pointers advance the offsets of the two owned files,
        // so the streaming fallback can continue at exactly the same point.
        let count = unsafe {
            libc::copy_file_range(
                input.as_raw_fd(),
                std::ptr::null_mut(),
                output.as_raw_fd(),
                std::ptr::null_mut(),
                CHUNK,
                0,
            )
        };
        if count > 0 {
            progress.bytes_written(count as u64);
            continue;
        }
        if count == 0 {
            // Some virtual files report a zero size but still provide data.
            return progress.copy(input, output).map(|_| ());
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::ENOSYS | libc::EXDEV | libc::EOPNOTSUPP | libc::EINVAL | libc::EPERM) => {
                return progress.copy(input, output).map(|_| ());
            }
            _ => return Err(error),
        }
    }
}

/// `name` in `dir`, or if that is taken "name (2)", "name (3)" and so on,
/// numbered before the extension: "photo (2).jpg", "backup (2).tar.gz".
pub fn free_name(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    if fs::symlink_metadata(&path).is_err() {
        return path;
    }
    let (stem, ext) = split_extension(name);
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| fs::symlink_metadata(p).is_err())
        .unwrap()
}

/// "a.tar.gz" → ("a", ".tar.gz"); "a.txt" → ("a", ".txt"); ".bashrc" and
/// "folder" have no extension.
pub(crate) fn split_extension(name: &str) -> (&str, &str) {
    let lower = name.to_lowercase();
    for double in [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"] {
        if lower.ends_with(double) && name.len() > double.len() {
            return name.split_at(name.len() - double.len());
        }
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

/// Kinds of archive this can extract.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Archive {
    Zip,
    /// Any tar, compressed or not: tar finds out which.
    Tar,
}

/// The archive kind and the name of the folder to extract into ("photos"
/// for "photos.tar.gz"), or `None` if `path` is no archive this handles.
pub fn archive(path: &Path) -> Option<(Archive, String)> {
    let name = path.file_name()?.to_string_lossy();
    let lower = name.to_lowercase();
    let kinds = [
        (".zip", Archive::Zip),
        (".tar", Archive::Tar),
        (".tar.gz", Archive::Tar),
        (".tgz", Archive::Tar),
        (".tar.bz2", Archive::Tar),
        (".tbz2", Archive::Tar),
        (".tar.xz", Archive::Tar),
        (".txz", Archive::Tar),
        (".tar.zst", Archive::Tar),
        (".tzst", Archive::Tar),
    ];
    kinds.iter().find_map(|&(ext, kind)| {
        (lower.ends_with(ext) && name.len() > ext.len())
            .then(|| (kind, name[..name.len() - ext.len()].to_string()))
    })
}

/// Extracts `path` into a new folder next to it, named after it. Returns
/// that folder.
pub fn extract(path: &Path) -> Result<PathBuf, String> {
    let (kind, folder) = archive(path).ok_or("This is not an archive.")?;
    let dir = path.parent().ok_or("This is not an archive.")?;
    let target = free_name(dir, &folder);
    fs::create_dir(&target).map_err(|e| format!("Can't create {}: {e}", target.display()))?;
    let result = match kind {
        Archive::Zip => run(Command::new("unzip")
            .arg("-q")
            .arg(path)
            .arg("-d")
            .arg(&target))
        .or_else(|_| {
            // Without unzip: Python's zipfile, usually there.
            run(Command::new("python3")
                .args(["-m", "zipfile", "-e"])
                .arg(path)
                .arg(&target))
        }),
        Archive::Tar => run(Command::new("tar")
            .arg("-xf")
            .arg(path)
            .arg("-C")
            .arg(&target)),
    };
    match result {
        Ok(()) => Ok(target),
        Err(e) => {
            let _ = fs::remove_dir_all(&target);
            Err(format!(
                "Extracting \"{}\" failed: {e}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ))
        }
    }
}

/// The zip file name offered for packing `paths` into a zip in `dir`: a
/// single entry's own name, as "Photos.zip" for a folder and "notes.zip"
/// for "notes.txt", otherwise the name of `dir`. Numbered if that is taken.
pub fn zip_name(paths: &[PathBuf], dir: &Path) -> String {
    let stem = match paths {
        [one] => {
            let name = one.file_name().unwrap_or_default().to_string_lossy();
            if fs::metadata(one).is_ok_and(|m| m.is_dir()) {
                name.into_owned()
            } else {
                split_extension(&name).0.to_string()
            }
        }
        _ => dir
            .file_name()
            .map_or("archive".into(), |n| n.to_string_lossy().into_owned()),
    };
    free_name(dir, &format!("{stem}.zip"))
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// Packs `paths` (files, and folders with everything in them) into the new
/// zip file `target`. They are stored relative to the folder they share, so
/// entries of one folder are at the top of the archive.
pub fn zip(paths: &[PathBuf], target: &Path) -> Result<PathBuf, String> {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    if fs::symlink_metadata(target).is_ok() {
        return Err(format!("\"{name}\" already exists."));
    }
    let base = common_parent(paths).ok_or("Nothing to zip.")?;
    // "./" so names starting with "-" aren't taken for options; both tools
    // leave it out of the archive.
    let relative: Vec<PathBuf> = paths
        .iter()
        .map(|p| Path::new(".").join(p.strip_prefix(&base).unwrap_or(p)))
        .collect();
    let mut zip = Command::new("zip");
    zip.current_dir(&base)
        .args(["-q", "-r", "-y"])
        .arg(target)
        .args(&relative);
    let result = match zip.output() {
        // Without zip: Python's zipfile, usually there.
        Err(e) if e.kind() == io::ErrorKind::NotFound => run(Command::new("python3")
            .current_dir(&base)
            .args(["-c", ZIP_PY])
            .arg(target)
            .args(&relative)),
        output => finish(output),
    };
    result.map(|()| target.to_path_buf()).map_err(|e| {
        let _ = fs::remove_file(target);
        format!("Creating \"{name}\" failed: {e}")
    })
}

/// Python's `zipfile -c` would store only the last part of each path.
const ZIP_PY: &str = "import os, sys, zipfile
target, *names = sys.argv[1:]
with zipfile.ZipFile(target, 'x', zipfile.ZIP_DEFLATED) as z:
    for name in names:
        z.write(name)
        if os.path.isdir(name) and not os.path.islink(name):
            for root, dirs, files in os.walk(name):
                for entry in dirs + files:
                    z.write(os.path.join(root, entry))
";

/// The folder that contains all of `paths`.
fn common_parent(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut base = paths.first()?.parent()?.to_path_buf();
    for path in paths {
        while !path.starts_with(&base) || *path == base {
            base = base.parent()?.to_path_buf();
        }
    }
    Some(base)
}

fn run(command: &mut Command) -> Result<(), String> {
    finish(command.output())
}

/// Success, or the last line the program wrote to stderr.
fn finish(output: io::Result<std::process::Output>) -> Result<(), String> {
    let output = output.map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        let error = String::from_utf8_lossy(&output.stderr);
        Err(error
            .lines()
            .last()
            .unwrap_or("unknown error")
            .trim()
            .into())
    }
}

/// Files in clipboard text, as other file managers and terminals put them
/// there: one per line, absolute paths or file:// URIs, maybe after a line
/// "copy" or "cut". Empty unless every line is a file that exists.
pub fn paths_in(text: &str) -> Vec<PathBuf> {
    let mut lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if matches!(lines.first(), Some(&"copy" | &"cut")) {
        lines.remove(0);
    }
    let paths: Vec<PathBuf> = lines
        .iter()
        .filter_map(|line| match line.strip_prefix("file://") {
            Some(uri) => Some(PathBuf::from(std::ffi::OsStr::from_bytes(&percent_decode(
                uri,
            )))),
            None => line.starts_with('/').then(|| PathBuf::from(line)),
        })
        .collect();
    if paths.len() == lines.len() && paths.iter().all(|p| fs::symlink_metadata(p).is_ok()) {
        paths
    } else {
        Vec::new()
    }
}

fn percent_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(byte) = s
                .get(i + 1..i + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renames_without_replacing_files_or_dangling_links() {
        let root = temp("rename");
        let original = root.join("original.txt");
        let existing = root.join("existing.txt");
        fs::write(&original, b"source").unwrap();
        fs::write(&existing, b"target").unwrap();
        std::os::unix::fs::symlink("missing", root.join("link")).unwrap();
        for invalid in ["existing.txt", "link", "", "..", "nested/name", "nul\0name"] {
            assert!(rename(&original, invalid).is_err(), "{invalid:?}");
        }
        assert_eq!(fs::read(&existing).unwrap(), b"target");
        rename(&original, "renamed file.txt").unwrap();
        assert!(!original.exists());
        assert_eq!(fs::read(root.join("renamed file.txt")).unwrap(), b"source");
        fs::create_dir(root.join("directory")).unwrap();
        rename(&root.join("directory"), "renamed directory").unwrap();
        assert!(root.join("renamed directory").is_dir());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fallback_rename_refuses_existing_names() {
        let root = temp("rename-fallback");
        let original = root.join("original.txt");
        fs::write(&original, b"source").unwrap();
        fs::write(root.join("existing.txt"), b"target").unwrap();
        std::os::unix::fs::symlink("missing", root.join("link")).unwrap();
        for taken in ["existing.txt", "link"] {
            let error = rename_checked(&original, &root.join(taken)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{taken}");
        }
        assert_eq!(fs::read(root.join("existing.txt")).unwrap(), b"target");

        rename_checked(&original, &root.join("renamed.txt")).unwrap();
        assert!(!original.exists());
        assert_eq!(fs::read(root.join("renamed.txt")).unwrap(), b"source");

        std::os::unix::fs::symlink("renamed.txt", root.join("pointer")).unwrap();
        rename_checked(&root.join("pointer"), &root.join("moved pointer")).unwrap();
        assert!(
            fs::symlink_metadata(root.join("moved pointer"))
                .unwrap()
                .is_symlink()
        );
        assert!(!root.join("pointer").exists());

        fs::create_dir(root.join("folder")).unwrap();
        fs::create_dir(root.join("taken folder")).unwrap();
        assert!(rename_checked(&root.join("folder"), &root.join("taken folder")).is_err());
        rename_checked(&root.join("folder"), &root.join("new folder")).unwrap();
        assert!(root.join("new folder").is_dir());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn case_only_renames_need_the_same_item() {
        let root = temp("rename-case");
        fs::write(root.join("a.txt"), b"a").unwrap();
        fs::write(root.join("A.txt"), b"b").unwrap();
        // Two different files on a case-sensitive filesystem.
        assert!(!case_only_change(&root.join("a.txt"), &root.join("A.txt")));
        fs::hard_link(root.join("a.txt"), root.join("x.txt")).unwrap();
        // The same file, but the names differ by more than case.
        assert!(!case_only_change(&root.join("a.txt"), &root.join("x.txt")));
        fs::remove_dir_all(root).unwrap();
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("iksplorer-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn archives_and_their_folders() {
        let folder = |name: &str| archive(Path::new(name));
        assert_eq!(folder("a.zip"), Some((Archive::Zip, "a".into())));
        assert_eq!(
            folder("Photos 2025.TAR.GZ"),
            Some((Archive::Tar, "Photos 2025".into()))
        );
        assert_eq!(folder("x.tgz"), Some((Archive::Tar, "x".into())));
        assert_eq!(folder("notes.txt"), None);
        assert_eq!(folder(".zip"), None);
    }

    /// Lists a zip file's entries, with Python's zipfile.
    fn zip_entries(file: &Path) -> Vec<String> {
        let output = Command::new("python3")
            .args(["-c", "import sys, zipfile; print('\\n'.join(sorted(zipfile.ZipFile(sys.argv[1]).namelist())))"])
            .arg(file)
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn zips_entries_relative_to_their_folder() {
        let dir = temp("zip");
        fs::create_dir_all(dir.join("in/sub/deeper")).unwrap();
        fs::write(dir.join("in/sub/deeper/a.txt"), "a").unwrap();
        fs::write(dir.join("in/-b"), "b").unwrap();
        fs::write(dir.join("in/c"), "c").unwrap();
        let paths = [dir.join("in/sub"), dir.join("in/-b")];
        assert_eq!(zip_name(&paths, &dir.join("in")), "in.zip");
        assert_eq!(zip_name(&paths[..1], &dir.join("in")), "sub.zip");
        assert_eq!(zip_name(&[dir.join("in/c")], &dir.join("in")), "c.zip");
        assert_eq!(
            zip_name(&[dir.join("in/backup.tar.gz")], &dir.join("in")),
            "backup.zip"
        );
        let target = dir.join("in/in.zip");
        assert_eq!(zip(&paths, &target).unwrap(), target);
        let expected = ["-b", "sub/", "sub/deeper/", "sub/deeper/a.txt"];
        assert_eq!(zip_entries(&target), expected);
        assert_eq!(zip_name(&paths, &dir.join("in")), "in (2).zip");
        assert!(zip(&paths, &target).unwrap_err().contains("already exists"));
        // The Python fallback stores the same paths.
        let fallback = dir.join("fallback.zip");
        run(Command::new("python3")
            .current_dir(dir.join("in"))
            .args(["-c", ZIP_PY])
            .arg(&fallback)
            .args(["./sub", "./-b"]))
        .unwrap();
        assert_eq!(zip_entries(&fallback), expected);
        // From different folders: relative to the one they share.
        let target = dir.join("mixed.zip");
        zip(
            &[dir.join("in/sub/deeper/a.txt"), dir.join("in/c")],
            &target,
        )
        .unwrap();
        assert_eq!(zip_entries(&target), ["c", "sub/deeper/a.txt"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn numbered_names_keep_the_extension() {
        let dir = temp("names");
        fs::write(dir.join("photo.jpg"), "").unwrap();
        fs::write(dir.join("backup.tar.gz"), "").unwrap();
        fs::create_dir(dir.join("folder")).unwrap();
        assert_eq!(free_name(&dir, "new.txt"), dir.join("new.txt"));
        assert_eq!(free_name(&dir, "photo.jpg"), dir.join("photo (2).jpg"));
        assert_eq!(
            free_name(&dir, "backup.tar.gz"),
            dir.join("backup (2).tar.gz")
        );
        assert_eq!(free_name(&dir, "folder"), dir.join("folder (2)"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn copies_folders_and_refuses_to_copy_into_themselves() {
        let dir = temp("copy");
        fs::create_dir_all(dir.join("src/sub")).unwrap();
        fs::write(dir.join("src/sub/file.txt"), "hello").unwrap();
        std::os::unix::fs::symlink("sub/file.txt", dir.join("src/link")).unwrap();
        let copied = copy_into(&[dir.join("src")], &dir, &mut Progress::silent()).unwrap();
        assert_eq!(copied, [dir.join("src (2)")]);
        assert_eq!(
            fs::read_to_string(dir.join("src (2)/sub/file.txt")).unwrap(),
            "hello"
        );
        assert!(
            fs::symlink_metadata(dir.join("src (2)/link"))
                .unwrap()
                .is_symlink()
        );
        assert!(
            copy_into(
                &[dir.join("src")],
                &dir.join("src/sub"),
                &mut Progress::silent()
            )
            .is_err()
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn moves_and_numbers_taken_names() {
        let dir = temp("move");
        fs::create_dir_all(dir.join("from")).unwrap();
        fs::create_dir_all(dir.join("to")).unwrap();
        fs::write(dir.join("from/a.txt"), "new").unwrap();
        fs::write(dir.join("to/a.txt"), "old").unwrap();
        let moved = move_into(
            &[dir.join("from/a.txt")],
            &dir.join("to"),
            &mut Progress::silent(),
        )
        .unwrap();
        assert_eq!(moved, [dir.join("to/a (2).txt")]);
        assert!(!dir.join("from/a.txt").exists());
        assert_eq!(fs::read_to_string(dir.join("to/a.txt")).unwrap(), "old");
        // Into its own folder: nothing happens.
        let same = move_into(
            &[dir.join("to/a.txt")],
            &dir.join("to"),
            &mut Progress::silent(),
        )
        .unwrap();
        assert_eq!(same, [dir.join("to/a.txt")]);
        assert!(move_into(&[dir.join("to")], &dir.join("to"), &mut Progress::silent()).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn extracts_a_tar_next_to_it() {
        let dir = temp("extract");
        fs::create_dir(dir.join("content")).unwrap();
        fs::write(dir.join("content/a.txt"), "a").unwrap();
        let status = Command::new("tar")
            .arg("-czf")
            .arg(dir.join("pack.tar.gz"))
            .arg("-C")
            .arg(dir.join("content"))
            .arg("a.txt")
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(extract(&dir.join("pack.tar.gz")).unwrap(), dir.join("pack"));
        assert_eq!(fs::read_to_string(dir.join("pack/a.txt")).unwrap(), "a");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clipboard_paths() {
        let dir = temp("clip");
        fs::write(dir.join("a b.txt"), "").unwrap();
        let file = dir.join("a b.txt");
        let uri = format!("file://{}", file.display()).replace(' ', "%20");
        assert_eq!(
            paths_in(&format!("copy\n{uri}\n")),
            std::slice::from_ref(&file)
        );
        assert_eq!(
            paths_in(&file.display().to_string()),
            std::slice::from_ref(&file)
        );
        assert!(paths_in("hello world").is_empty());
        assert!(paths_in(&format!("{}\n/does/not/exist", file.display())).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }
}
