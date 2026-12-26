//! Transfers between local folders and SMB, and moving SMB items to trash.

use super::smb::{self, Entry, Session};
use crate::{fileops, transfers::Progress};
use std::{
    ffi::OsStr,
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
                    let item = (child(&self.folder.url, &entry.name), entry.clone());
                    let copied = copy_item(
                        session,
                        &Local,
                        &item,
                        &destination.to_path_buf(),
                        true,
                        progress,
                    )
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
                let item = (source.clone(), name.as_bytes().to_vec());
                copy_item(&Local, session, &item, &self.url, true, progress)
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
                    let item = (child(&source.folder.url, &entry.name), entry.clone());
                    copy_item(from, to, &item, &self.url, true, progress)
                        .map_err(|error| transfer_error(&entry.name, error))?;
                    progress.item_done();
                }
                Ok(())
            })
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

/// Where a copy reads from: local files, or an SMB session.
trait Source {
    type Item;
    fn name<'a>(&self, item: &'a Self::Item) -> &'a [u8];
    /// Whether the item is a folder; an error for what cannot be copied.
    fn is_folder(&self, item: &Self::Item) -> io::Result<bool>;
    fn children(&self, folder: &Self::Item) -> io::Result<Vec<Self::Item>>;
    fn open(&self, file: &Self::Item) -> io::Result<Box<dyn io::Read + '_>>;
}

/// Where a copy writes to. Nothing is ever replaced: creating an item whose
/// name is taken fails with `AlreadyExists`.
trait Target {
    /// A local path or an SMB URL.
    type Location;
    fn create_folder(&self, parent: &Self::Location, name: &[u8]) -> io::Result<Self::Location>;
    fn create_file(
        &self,
        parent: &Self::Location,
        name: &[u8],
    ) -> io::Result<(Self::Location, Box<dyn Output + '_>)>;
    /// Removes a folder this copy created, if it is still empty.
    fn remove_folder(&self, folder: &Self::Location);
    /// Removes a file this copy created.
    fn remove_file(&self, file: &Self::Location);
}

/// A file being written, which reports errors when it is closed.
trait Output: io::Write {
    fn finish(self: Box<Self>) -> io::Result<()>;
}

impl Output for fs::File {
    fn finish(self: Box<Self>) -> io::Result<()> {
        Ok(())
    }
}

impl Output for smb::RemoteHandle<'_> {
    fn finish(self: Box<Self>) -> io::Result<()> {
        self.close()
    }
}

/// The local filesystem. An item is its path and its name.
struct Local;

impl Source for Local {
    type Item = (PathBuf, Vec<u8>);

    fn name<'a>(&self, item: &'a Self::Item) -> &'a [u8] {
        &item.1
    }

    fn is_folder(&self, (path, _): &Self::Item) -> io::Result<bool> {
        let metadata = fs::symlink_metadata(path)?;
        if metadata.is_dir() || metadata.is_file() {
            Ok(metadata.is_dir())
        } else {
            Err(io::Error::other(
                "Copying symbolic links and special files to SMB is unsupported.",
            ))
        }
    }

    fn children(&self, (path, _): &Self::Item) -> io::Result<Vec<Self::Item>> {
        fs::read_dir(path)?
            .map(|entry| {
                let entry = entry?;
                Ok((entry.path(), entry.file_name().into_vec()))
            })
            .collect()
    }

    fn open(&self, (path, _): &Self::Item) -> io::Result<Box<dyn io::Read + '_>> {
        // Do not follow a link or wait on a pipe put there since the check.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other(
                "The source changed and is no longer a regular file.",
            ));
        }
        Ok(Box::new(file))
    }
}

impl Target for Local {
    type Location = PathBuf;

    fn create_folder(&self, parent: &PathBuf, name: &[u8]) -> io::Result<PathBuf> {
        let path = parent.join(OsStr::from_bytes(name));
        fs::create_dir(&path)?;
        Ok(path)
    }

    fn create_file(
        &self,
        parent: &PathBuf,
        name: &[u8],
    ) -> io::Result<(PathBuf, Box<dyn Output + '_>)> {
        let path = parent.join(OsStr::from_bytes(name));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok((path, Box::new(file)))
    }

    fn remove_folder(&self, folder: &PathBuf) {
        let _ = fs::remove_dir(folder);
    }

    fn remove_file(&self, file: &PathBuf) {
        let _ = fs::remove_file(file);
    }
}

/// An SMB session. An item is its URL and its listing entry.
impl Source for Session<'_> {
    type Item = (String, Entry);

    fn name<'a>(&self, item: &'a Self::Item) -> &'a [u8] {
        &item.1.name
    }

    fn is_folder(&self, (_, entry): &Self::Item) -> io::Result<bool> {
        if entry.reparse {
            return Err(io::Error::other(
                "Copying SMB links and reparse points is unsupported.",
            ));
        }
        Ok(entry.directory)
    }

    fn children(&self, (url, _): &Self::Item) -> io::Result<Vec<Self::Item>> {
        Ok(self
            .list(url)?
            .into_iter()
            .map(|entry| (child(url, &entry.name), entry))
            .collect())
    }

    fn open(&self, (url, _): &Self::Item) -> io::Result<Box<dyn io::Read + '_>> {
        Ok(Box::new(self.open_read(url)?))
    }
}

impl Target for Session<'_> {
    type Location = String;

    fn create_folder(&self, parent: &String, name: &[u8]) -> io::Result<String> {
        let url = child(parent, name);
        self.create_directory(&url)?;
        Ok(url)
    }

    fn create_file(
        &self,
        parent: &String,
        name: &[u8],
    ) -> io::Result<(String, Box<dyn Output + '_>)> {
        let url = child(parent, name);
        let file = self.create_new(&url)?;
        Ok((url, Box::new(file)))
    }

    fn remove_folder(&self, folder: &String) {
        let _ = self.remove_directory(folder);
    }

    fn remove_file(&self, file: &String) {
        let _ = Session::remove_file(self, file);
    }
}

/// Copies `item` into `parent`, folders with everything in them. A taken name
/// at the top gets a number when `numbered`; inside a new folder nothing is
/// taken. On failure or cancel, what was copied completely stays, and the
/// partial file is removed. Returns where the copy is.
fn copy_item<S: Source, T: Target>(
    source: &S,
    target: &T,
    item: &S::Item,
    parent: &T::Location,
    numbered: bool,
    progress: &mut Progress,
) -> io::Result<T::Location> {
    progress.check_cancelled()?;
    let name = source.name(item);
    progress.current(OsStr::from_bytes(name));
    if source.is_folder(item)? {
        // List before creating the copy, so a copy into the same folder never
        // lists itself.
        let children = source.children(item)?;
        let folder = create_named(name, numbered, |name| {
            progress.check_cancelled()?;
            target.create_folder(parent, name)
        })?;
        let result = children.iter().try_for_each(|child| {
            copy_item(source, target, child, &folder, false, progress).map(drop)
        });
        if let Err(error) = result {
            target.remove_folder(&folder);
            return Err(error);
        }
        Ok(folder)
    } else {
        let mut input = source.open(item)?;
        let (file, mut output) = create_named(name, numbered, |name| {
            progress.check_cancelled()?;
            target.create_file(parent, name)
        })?;
        let result = progress
            .copy(&mut input, &mut output)
            .and_then(|_| output.finish());
        if let Err(error) = result {
            target.remove_file(&file);
            return Err(error);
        }
        Ok(file)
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
    fn copies_trees_with_numbered_names_and_cleans_up_failures() {
        let root =
            std::env::temp_dir().join(format!("iksplorer-transfer-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src/sub")).unwrap();
        fs::write(root.join("src/sub/file.txt"), b"hello").unwrap();
        let item = (root.join("src"), b"src".to_vec());

        // A copy into the same folder gets a new name and never copies itself.
        let copy = copy_item(&Local, &Local, &item, &root, true, &mut Progress::silent()).unwrap();
        assert_eq!(copy, root.join("src (2)"));
        assert_eq!(
            fs::read(root.join("src (2)/sub/file.txt")).unwrap(),
            b"hello"
        );
        assert!(!root.join("src (2)/src (2)").exists());

        // Links are refused, and the empty folder made for them is removed.
        fs::create_dir(root.join("links")).unwrap();
        std::os::unix::fs::symlink("src", root.join("links/link")).unwrap();
        let links = (root.join("links"), b"links".to_vec());
        let target = root.join("target");
        fs::create_dir(&target).unwrap();
        assert!(
            copy_item(
                &Local,
                &Local,
                &links,
                &target,
                true,
                &mut Progress::silent()
            )
            .is_err()
        );
        assert!(!target.join("links").exists());
        fs::remove_dir_all(root).unwrap();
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
