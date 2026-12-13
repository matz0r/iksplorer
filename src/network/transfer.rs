//! Transfers between local folders and SMB, and moving SMB items to trash.

use super::smb::{self, Entry, Session};
use crate::{fileops, transfers::Progress};
use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
    },
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub(super) struct Folder {
    pub url: String,
    pub username: String,
    pub password: String,
}

#[derive(Clone)]
pub(super) struct Selection {
    pub folder: Folder,
    pub entries: Vec<Entry>,
}

impl Selection {
    pub fn clipboard_text(&self) -> String {
        self.entries
            .iter()
            .map(|entry| child(&self.folder.url, &entry.name))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn description(&self) -> String {
        match self.entries.as_slice() {
            [entry] => format!("“{}”", String::from_utf8_lossy(&entry.name)),
            entries => format!("{} items", entries.len()),
        }
    }

    /// The size for a share listing is known for files. Folders show
    /// transferred bytes and item counts without a second network scan.
    fn total_size(&self) -> Option<u64> {
        self.entries
            .iter()
            .try_fold(0_u64, |total, entry| total.checked_add(entry.size?))
    }

    pub fn download(
        self,
        destination: &Path,
        progress: &mut Progress,
    ) -> Result<Vec<PathBuf>, String> {
        progress
            .check_cancelled()
            .map_err(|error| error.to_string())?;
        progress.begin("Downloading", self.total_size());
        self.folder.session(|session| {
            self.entries
                .iter()
                .map(|entry| {
                    let source = child(&self.folder.url, &entry.name);
                    let copied =
                        download_entry(session, &source, entry, destination, true, progress)
                            .map_err(|error| transfer_error(&entry.name, error))?;
                    progress.item_done();
                    Ok(copied)
                })
                .collect()
        })
    }

    pub fn trash(self) -> Result<(), String> {
        self.folder.session(|session| {
            let trash_error = |error| format!("Could not open the SMB trash folder: {error}");
            let trash = child(&self.folder.url, TRASH);
            // Reuse the trash folder only if it is a real folder: a link could
            // send the items somewhere else on the server.
            let existing = session
                .list(&self.folder.url)
                .map_err(trash_error)?
                .into_iter()
                .find(|entry| same_name(&entry.name, TRASH));
            let created = match existing {
                Some(entry) if entry.directory && !entry.reparse && entry.name == TRASH => false,
                Some(_) => {
                    return Err(format!(
                        "“{}” here is not a usable folder. Rename or remove it to use the SMB trash.",
                        String::from_utf8_lossy(TRASH)
                    ));
                }
                None => {
                    session.create_directory(&trash).map_err(trash_error)?;
                    true
                }
            };
            // The server's rename can replace an item, so pick names that are
            // not in use yet. Shares usually ignore letter case.
            let mut taken: Vec<Vec<u8>> = session
                .list(&trash)
                .map_err(trash_error)?
                .into_iter()
                .map(|entry| entry.name.to_ascii_lowercase())
                .collect();
            let result = self.entries.iter().try_for_each(|entry| {
                let name = (1..)
                    .map(|number| numbered_name(&entry.name, number))
                    .find(|name| !taken.contains(&name.to_ascii_lowercase()))
                    .expect("an unused name");
                let source = child(&self.folder.url, &entry.name);
                session
                    .rename(&source, &child(&trash, &name))
                    .map_err(|error| {
                        format!(
                            "Could not move “{}” to SMB trash: {error}",
                            String::from_utf8_lossy(&entry.name)
                        )
                    })?;
                taken.push(name.to_ascii_lowercase());
                Ok(())
            });
            if result.is_err() && created {
                // Removes the new folder only if nothing was moved into it.
                let _ = session.remove_directory(&trash);
            }
            result
        })
    }
}

impl Folder {
    fn session<T>(
        &self,
        action: impl FnOnce(&Session<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        smb::with_session(&self.username, &self.password, action)
    }

    pub fn upload(self, sources: &[PathBuf], progress: &mut Progress) -> Result<(), String> {
        let total = fileops::total_size(sources, progress).map_err(|error| error.to_string())?;
        progress.begin("Uploading", total);
        self.session(|session| {
            progress
                .check_cancelled()
                .map_err(|error| error.to_string())?;
            for source in sources {
                let name = source
                    .file_name()
                    .ok_or_else(|| format!("Cannot copy {}", source.display()))?;
                upload_entry(session, source, &self.url, name.as_bytes(), true, progress)
                    .map_err(|error| transfer_error(name.as_bytes(), error))?;
                progress.item_done();
            }
            Ok(())
        })
    }

    pub fn copy_from(self, source: Selection, progress: &mut Progress) -> Result<(), String> {
        progress
            .check_cancelled()
            .map_err(|error| error.to_string())?;
        let destination = self.url.to_ascii_lowercase();
        if source.entries.iter().any(|entry| {
            let item = child(&source.folder.url, &entry.name).to_ascii_lowercase();
            entry.directory
                && (destination == item
                    || destination
                        .strip_prefix(&item)
                        .is_some_and(|tail| tail.starts_with('/')))
        }) {
            return Err("A folder cannot be copied into itself.".into());
        }
        // Stream each file from one connection to the other, so the copy needs
        // no local space. Within one share this is safe: the check above
        // rejects copying a folder into itself, a copy into the same folder
        // gets a new numbered name, and each folder is listed before anything
        // is created in its copy.
        progress.begin("Copying", source.total_size());
        source.folder.session(|from| {
            self.session(|to| {
                for entry in &source.entries {
                    let url = child(&source.folder.url, &entry.name);
                    copy_remote_entry(from, to, &url, entry, &self.url, true, progress)
                        .map_err(|error| transfer_error(&entry.name, error))?;
                    progress.item_done();
                }
                Ok(())
            })
        })
    }
}

fn copy_remote_entry(
    from: &Session<'_>,
    to: &Session<'_>,
    source: &str,
    entry: &Entry,
    directory: &str,
    numbered: bool,
    progress: &mut Progress,
) -> io::Result<()> {
    progress.check_cancelled()?;
    progress.current(std::ffi::OsStr::from_bytes(&entry.name));
    if entry.reparse {
        return Err(io::Error::other(
            "Copying SMB links and reparse points is unsupported.",
        ));
    }
    if entry.directory {
        let contents = from.list(source)?;
        let target = create_named(&entry.name, numbered, |name| {
            progress.check_cancelled()?;
            let url = child(directory, name);
            to.create_directory(&url)?;
            Ok(url)
        })?;
        let result = contents.iter().try_for_each(|item| {
            copy_remote_entry(
                from,
                to,
                &child(source, &item.name),
                item,
                &target,
                false,
                progress,
            )
        });
        if result.is_err() {
            let _ = to.remove_directory(&target);
        }
        result
    } else {
        let mut input = from.open_read(source)?;
        create_named(&entry.name, numbered, |name| {
            progress.check_cancelled()?;
            to.create_file(&child(directory, name), &mut input, progress)
        })
    }
}

const TRASH: &[u8] = b".iksplorer-trash";

fn same_name(a: &[u8], b: &[u8]) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// `name` for 1, then "stem (2).ext", "stem (3).ext", and so on.
fn numbered_name(name: &[u8], number: u32) -> Vec<u8> {
    if number == 1 {
        return name.to_vec();
    }
    let (stem, extension) = match std::str::from_utf8(name) {
        Ok(name) => {
            let (stem, extension) = crate::fileops::split_extension(name);
            (stem.as_bytes(), extension.as_bytes())
        }
        Err(_) => (name, b"".as_slice()),
    };
    [stem, format!(" ({number})").as_bytes(), extension].concat()
}

fn transfer_error(name: &[u8], error: io::Error) -> String {
    format!(
        "Could not copy “{}”: {error}",
        String::from_utf8_lossy(name)
    )
}

fn child(folder: &str, name: &[u8]) -> String {
    let mut url = folder.to_owned();
    smb::append_component(&mut url, name);
    url
}

fn download_entry(
    session: &Session<'_>,
    source: &str,
    entry: &Entry,
    directory: &Path,
    numbered: bool,
    progress: &mut Progress,
) -> io::Result<PathBuf> {
    progress.check_cancelled()?;
    progress.current(std::ffi::OsStr::from_bytes(&entry.name));
    if entry.reparse {
        return Err(io::Error::other(
            "Copying SMB links and reparse points is unsupported.",
        ));
    }
    let join = |name| directory.join(OsString::from_vec(name));
    if entry.directory {
        let contents = session.list(source)?;
        let target = create_named(&entry.name, numbered, |name| {
            progress.check_cancelled()?;
            let path = join(name.to_vec());
            fs::create_dir(&path)?;
            Ok(path)
        })?;
        let result = contents.iter().try_for_each(|item| {
            download_entry(
                session,
                &child(source, &item.name),
                item,
                &target,
                false,
                progress,
            )
            .map(|_| ())
        });
        if let Err(error) = result {
            let _ = fs::remove_dir(&target);
            return Err(error);
        }
        Ok(target)
    } else {
        let (target, mut file) = create_named(&entry.name, numbered, |name| {
            progress.check_cancelled()?;
            let path = join(name.to_vec());
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            Ok((path, file))
        })?;
        let written = session.read_to(source, &mut progress.writer(&mut file));
        if let Err(error) = written {
            drop(file);
            let _ = fs::remove_file(&target);
            return Err(error);
        }
        Ok(target)
    }
}

fn upload_entry(
    session: &Session<'_>,
    source: &Path,
    directory: &str,
    name: &[u8],
    numbered: bool,
    progress: &mut Progress,
) -> io::Result<()> {
    progress.check_cancelled()?;
    progress.current(std::ffi::OsStr::from_bytes(name));
    let metadata = fs::symlink_metadata(source)?;
    if metadata.is_dir() {
        let mut children = fs::read_dir(source)?;
        let target = create_named(name, numbered, |name| {
            progress.check_cancelled()?;
            let url = child(directory, name);
            session.create_directory(&url)?;
            Ok(url)
        })?;
        let result = children.try_for_each(|item| {
            let item = item?;
            upload_entry(
                session,
                &item.path(),
                &target,
                item.file_name().as_bytes(),
                false,
                progress,
            )
        });
        if result.is_err() {
            let _ = session.remove_directory(&target);
        }
        result
    } else if metadata.is_file() {
        create_named(name, numbered, |name| {
            progress.check_cancelled()?;
            let mut input = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(source)?;
            if !input.metadata()?.is_file() {
                return Err(io::Error::other(
                    "The source changed and is no longer a regular file.",
                ));
            }
            session.create_file(&child(directory, name), &mut input, progress)
        })
    } else {
        Err(io::Error::other(
            "Copying symbolic links and special files to SMB is unsupported.",
        ))
    }
}

fn create_named<T>(
    name: &[u8],
    numbered: bool,
    mut create: impl FnMut(&[u8]) -> io::Result<T>,
) -> io::Result<T> {
    if !smb::valid_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid destination filename.",
        ));
    }
    match create(name) {
        Err(error) if numbered && error.kind() == io::ErrorKind::AlreadyExists => {}
        result => return result,
    }
    for number in 2.. {
        let candidate = numbered_name(name, number);
        match create(&candidate) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            result => return result,
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smb_copy_retries_only_name_collisions() {
        let mut tried = Vec::new();
        let name = create_named(b"pack.tar.gz", true, |name| {
            tried.push(name.to_vec());
            if tried.len() < 3 {
                Err(io::Error::from(io::ErrorKind::AlreadyExists))
            } else {
                Ok(name.to_vec())
            }
        })
        .unwrap();
        assert_eq!(tried[1], b"pack (2).tar.gz");
        assert_eq!(name, b"pack (3).tar.gz");

        let mut attempts = 0;
        let error = create_named(b"file.txt", true, |_| {
            attempts += 1;
            Err::<(), _>(io::Error::from(io::ErrorKind::PermissionDenied))
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(attempts, 1);
    }

    #[test]
    fn numbered_names_keep_extensions() {
        assert_eq!(numbered_name(b"report.pdf", 1), b"report.pdf");
        assert_eq!(numbered_name(b"report.pdf", 2), b"report (2).pdf");
        assert_eq!(numbered_name(b"pack.tar.gz", 3), b"pack (3).tar.gz");
        assert_eq!(numbered_name(b"Folder", 2), b"Folder (2)");
        assert!(same_name(b".IKSPLORER-Trash", TRASH));
    }
}
