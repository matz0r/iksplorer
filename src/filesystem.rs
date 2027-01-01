use std::os::unix::ffi::OsStringExt;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub directory: bool,
    pub size: Option<u64>,
    pub kind: String,
    pub modified: Option<SystemTime>,
}

pub fn read_directory(path: &Path, hidden: bool) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(path)? {
        let item = item?;
        let name = item.file_name().to_string_lossy().into_owned();
        if !hidden && name.starts_with('.') {
            continue;
        }
        entries.push(entry(item.path(), name));
    }
    entries.sort_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(entries)
}

/// An entry's details: what it is, its size and when it changed.
pub fn entry(path: PathBuf, name: String) -> Entry {
    let link_metadata = fs::symlink_metadata(&path).ok();
    let is_link = link_metadata.as_ref().is_some_and(|m| m.is_symlink());
    let metadata = fs::metadata(&path).ok();
    let directory = metadata.as_ref().is_some_and(|m| m.is_dir());
    let kind = if directory {
        if is_link { "Folder (link)" } else { "Folder" }.into()
    } else if is_link {
        if metadata.is_some() {
            "Symbolic link"
        } else {
            "Broken symbolic link"
        }
        .into()
    } else if metadata.as_ref().is_some_and(|m| !m.is_file()) {
        "Special file".into()
    } else if is_program(&path) {
        "Program".into()
    } else {
        crate::mime::description(&name).unwrap_or_else(|| {
            path.extension()
                .map(|ext| format!("{} file", ext.to_string_lossy().to_uppercase()))
                .unwrap_or_else(|| "File".into())
        })
    };
    Entry {
        path,
        name,
        directory,
        size: metadata.as_ref().filter(|m| m.is_file()).map(|m| m.len()),
        modified: metadata
            .as_ref()
            .or(link_metadata.as_ref())
            .and_then(|m| m.modified().ok()),
        kind,
    }
}

/// An executable file that is a program: a binary (ELF) or a script with a
/// "#!" line. Other files marked executable, as everything on some drives
/// is, are opened like any file.
pub fn is_program(path: &Path) -> bool {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    let executable =
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    let mut start = [0; 4];
    executable
        && fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut start))
            .is_ok()
        && (start == *b"\x7fELF" || start.starts_with(b"#!"))
}

/// Permissions as `ls -l` shows them: "rwxr-xr-x", with s, S, t and T for
/// setuid, setgid and sticky.
pub fn mode_string(mode: u32) -> String {
    let mut out = String::new();
    for (shift, special, mark) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = mode >> shift;
        out.push(if bits & 4 != 0 { 'r' } else { '-' });
        out.push(if bits & 2 != 0 { 'w' } else { '-' });
        out.push(match (bits & 1 != 0, mode & special != 0) {
            (true, true) => mark,
            (false, true) => mark.to_ascii_uppercase(),
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    out
}

/// The name for a user id, from /etc/passwd, or the number.
pub fn user_name(uid: u32) -> String {
    id_name("/etc/passwd", uid)
}

/// The name for a group id, from /etc/group, or the number.
pub fn group_name(gid: u32) -> String {
    id_name("/etc/group", gid)
}

/// "name:x:id:..." lines: the name whose third field is `id`.
fn id_name(file: &str, id: u32) -> String {
    fs::read_to_string(file)
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                let mut fields = line.split(':');
                let name = fields.next()?;
                (fields.nth(1)?.parse() == Ok(id)).then(|| name.to_string())
            })
        })
        .unwrap_or_else(|| id.to_string())
}

pub fn downloads(home: &Path) -> PathBuf {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let contents = fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
    parse_downloads(&contents, home).unwrap_or_else(|| home.join("Downloads"))
}

fn parse_downloads(contents: &str, home: &Path) -> Option<PathBuf> {
    for line in contents.lines() {
        if let Some(value) = line.trim().strip_prefix("XDG_DOWNLOAD_DIR=") {
            let value = value.trim().strip_prefix('"')?.strip_suffix('"')?;
            if value == "$HOME" {
                return Some(home.into());
            }
            if let Some(relative) = value.strip_prefix("$HOME/") {
                return Some(home.join(relative));
            }
            let path = PathBuf::from(value);
            if path.is_absolute() {
                return Some(path);
            }
        }
    }
    None
}

#[derive(Clone, Debug)]
pub struct Device {
    pub name: String,
    pub path: PathBuf,
}

fn unescape_mount(value: &str) -> PathBuf {
    let bytes = value.as_bytes();
    let mut decoded = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|c| (b'0'..=b'7').contains(c))
        {
            let value = (bytes[i + 1] - b'0') as u16 * 64
                + (bytes[i + 2] - b'0') as u16 * 8
                + (bytes[i + 3] - b'0') as u16;
            decoded.push(value as u8);
            i += 4;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    std::ffi::OsString::from_vec(decoded).into()
}

pub fn devices() -> Vec<Device> {
    parse_devices(&fs::read_to_string("/proc/self/mountinfo").unwrap_or_default())
}

fn parse_devices(contents: &str) -> Vec<Device> {
    let mut result = vec![Device {
        name: "File System".into(),
        path: PathBuf::from("/"),
    }];
    for line in contents.lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            continue;
        };
        let fields: Vec<_> = before.split_whitespace().collect();
        let details: Vec<_> = after.split_whitespace().collect();
        if fields.len() < 5 || details.len() < 2 {
            continue;
        }
        let path = unescape_mount(fields[4]);
        let source = details[1];
        let user_mount = ["/media", "/run/media", "/mnt"]
            .iter()
            .any(|prefix| path.starts_with(prefix));
        let physical = source.starts_with("/dev/") && !source.starts_with("/dev/loop");
        let network = matches!(details[0], "nfs" | "nfs4" | "cifs" | "fuse.sshfs");
        if (user_mount || physical || network) && !result.iter().any(|d| d.path == path) {
            let label = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            result.push(Device {
                name: format!("{label} ({source})"),
                path,
            });
        }
    }
    result[1..].sort_by(|a, b| a.path.cmp(&b.path));
    result
}

#[derive(Clone, Copy)]
pub enum NewItem {
    Folder,
    File,
}

fn valid_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter a name.".into());
    }
    if name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(format!("\"{name}\" is not a valid name."));
    }
    Ok(name)
}

/// Rename within the same directory, atomically refusing occupied destinations.
pub fn rename_item(source: &Path, name: &str) -> Result<PathBuf, String> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    if source.file_name().is_some_and(|old| old == name) {
        return Ok(source.to_path_buf());
    }
    let name = valid_name(name)?;
    let target = source.with_file_name(name);
    if target == source {
        return Ok(target);
    }
    match renameat_with(CWD, source, CWD, &target, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(target),
        Err(rustix::io::Errno::EXIST) => Err(format!("\"{name}\" already exists.")),
        Err(e) => Err(format!("Could not rename {}: {e}", source.display())),
    }
}

/// Creates a single entry without replacing an existing file or folder.
pub fn create_item(parent: &Path, name: &str, kind: NewItem) -> Result<PathBuf, String> {
    let name = valid_name(name)?;
    let path = parent.join(name);
    let result = match kind {
        NewItem::Folder => fs::create_dir(&path),
        NewItem::File => fs::File::create_new(&path).map(drop),
    };
    match result {
        Ok(()) => Ok(path),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            Err(format!("\"{name}\" already exists."))
        }
        Err(e) => Err(format!("Could not create \"{name}\": {e}")),
    }
}

pub fn size_label(size: Option<u64>) -> String {
    let Some(size) = size else {
        return "—".into();
    };
    if size < 1024 {
        return format!("{size} B");
    }
    let mut value = size as f64;
    for unit in ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        value /= 1024.;
        if value < 1024. {
            return format!("{value:.1} {unit}");
        }
    }
    format!("{size} B")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn permission_strings() {
        assert_eq!(mode_string(0o755), "rwxr-xr-x");
        assert_eq!(mode_string(0o640), "rw-r-----");
        assert_eq!(mode_string(0o4755), "rwsr-xr-x");
        assert_eq!(mode_string(0o1777), "rwxrwxrwt");
        assert_eq!(mode_string(0o2644), "rw-r-Sr--");
        assert_eq!(user_name(0), "root");
    }

    #[test]
    fn programs_need_the_executable_bit_and_a_program_header() {
        use std::os::unix::fs::PermissionsExt;
        let dir = env::temp_dir().join(format!("iksplorer-programs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, content: &[u8], mode| {
            let path = dir.join(name);
            fs::write(&path, content).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            path
        };
        let script = file("run.sh", b"#!/bin/sh\necho hi\n", 0o755);
        let binary = file("tool", b"\x7fELF\x02\x01", 0o755);
        let text = file("notes.txt", b"just text", 0o755);
        let plain = file("plain.sh", b"#!/bin/sh\n", 0o644);
        assert!(is_program(&script));
        assert!(is_program(&binary));
        assert!(!is_program(&text));
        assert!(!is_program(&plain));
        assert_eq!(entry(binary, "tool".into()).kind, "Program");
        fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn directory_order_hidden_files_and_links() {
        let root = env::temp_dir().join(format!("iksplorer-test-{}", std::process::id()));
        fs::create_dir_all(root.join("z-folder")).unwrap();
        fs::write(root.join("a.txt"), b"hello").unwrap();
        fs::write(root.join(".hidden"), b"secret").unwrap();
        std::os::unix::fs::symlink(root.join("z-folder"), root.join("b-link")).unwrap();
        std::os::unix::fs::symlink(root.join("missing"), root.join("broken")).unwrap();
        let entries = read_directory(&root, false).unwrap();
        assert_eq!(
            entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["b-link", "z-folder", "a.txt", "broken"]
        );
        assert!(entries[0].directory);
        assert_eq!(entries[2].size, Some(5));
        assert_eq!(entries[3].kind, "Broken symbolic link");
        assert_eq!(read_directory(&root, true).unwrap().len(), 5);
        assert!(read_directory(&root.join("missing"), false).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn localized_download_directory() {
        assert_eq!(
            parse_downloads(
                "XDG_DOWNLOAD_DIR=\"$HOME/Heruntergeladen\"",
                Path::new("/home/user")
            ),
            Some(PathBuf::from("/home/user/Heruntergeladen"))
        );
        assert_eq!(
            parse_downloads(
                "XDG_DOWNLOAD_DIR=\"/data/downloads\"",
                Path::new("/home/user")
            ),
            Some(PathBuf::from("/data/downloads"))
        );
    }
    #[test]
    fn mounted_devices_decode_spaces_and_deduplicate() {
        let mounts = "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n2 1 8:2 / /media/My\\040Disk rw - ext4 /dev/sdb1 rw\n3 1 0:1 / /proc rw - proc proc rw\n4 1 8:2 / /media/My\\040Disk rw - ext4 /dev/sdb1 rw";
        let result = parse_devices(mounts);
        assert_eq!(result.len(), 2);
        assert_eq!(result[1].path, PathBuf::from("/media/My Disk"));
    }
    #[test]
    fn create_item_validates_names() {
        let root = env::temp_dir().join(format!("iksplorer-mkdir-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        assert_eq!(
            create_item(&root, " New ", NewItem::Folder),
            Ok(root.join("New"))
        );
        assert!(root.join("New").is_dir());
        assert!(
            create_item(&root, "New", NewItem::Folder)
                .unwrap_err()
                .contains("already exists")
        );
        for bad in ["", "  ", ".", "..", "a/b"] {
            for kind in [NewItem::Folder, NewItem::File] {
                assert!(create_item(&root, bad, kind).is_err(), "{bad:?}");
            }
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn new_file_is_empty_and_never_overwrites() {
        let root = env::temp_dir().join(format!("iksplorer-new-file-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = create_item(&root, "notes.txt", NewItem::File).unwrap();
        assert_eq!(path, root.join("notes.txt"));
        assert!(fs::read(&path).unwrap().is_empty());
        fs::write(&path, "keep").unwrap();
        assert!(create_item(&root, "notes.txt", NewItem::File).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "keep");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn rename_keeps_contents_and_rejects_conflicts() {
        let root = env::temp_dir().join(format!("iksplorer-rename-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let folder = root.join("old");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("a");
        fs::write(&file, "keep").unwrap();
        fs::write(folder.join("b"), "other").unwrap();
        for bad in ["", ".", "..", "../escape", "b"] {
            assert!(rename_item(&file, bad).is_err());
        }
        assert_eq!(fs::read_to_string(folder.join("b")).unwrap(), "other");
        assert_eq!(rename_item(&file, "a"), Ok(file.clone()));
        assert_eq!(rename_item(&file, "c"), Ok(folder.join("c")));
        assert!(!file.exists());
        let renamed = rename_item(&folder, "new").unwrap();
        assert_eq!(renamed, root.join("new"));
        assert!(!folder.exists());
        assert_eq!(fs::read_to_string(renamed.join("c")).unwrap(), "keep");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn readable_sizes() {
        assert_eq!(size_label(Some(0)), "0 B");
        assert_eq!(size_label(Some(1536)), "1.5 KiB");
        assert_eq!(size_label(None), "—");
    }
}
