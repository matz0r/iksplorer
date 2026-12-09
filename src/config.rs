//! Settings in `<config dir>/iksplorer/config` (usually
//! ~/.config/iksplorer/config): a text file with one `key = value` setting
//! per line, as
//!
//! ```text
//! update-check = yes
//! update-last-check = 1796832010
//! update-latest = 0.1.2
//! folder-icon = music /home/me/Music
//! ```
//!
//! Each part of the program writes only its own keys; other lines, also
//! ones it doesn't know, are kept as they are.

use crate::tree::{Emblem, FolderIcon};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

const FOLDER_ICON: &str = "folder-icon";

/// Folder icons: the ones chosen in Properties, and the defaults (Downloads
/// for the downloads folder).
pub struct FolderIcons {
    file: Option<PathBuf>,
    chosen: HashMap<PathBuf, FolderIcon>,
    downloads: PathBuf,
}

/// The config file, from $XDG_CONFIG_HOME or ~/.config.
pub fn file() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|d| d.join("iksplorer").join("config"))
}

/// The config file's text; empty if there is none.
pub fn read() -> String {
    file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .unwrap_or_default()
}

/// The values of the lines with `key`, trimmed at the start.
pub fn values<'a>(text: &'a str, key: &'a str) -> impl Iterator<Item = &'a str> {
    text.lines().filter_map(move |line| {
        let (k, value) = line.split_once('=')?;
        (k.trim() == key).then(|| value.trim_start())
    })
}

/// The first value of `key`, trimmed.
pub fn value<'a>(text: &'a str, key: &'a str) -> Option<&'a str> {
    values(text, key).next().map(str::trim)
}

/// Replaces the lines of `keys` in the config file with `lines` and saves it.
pub fn write(keys: &[&str], lines: Vec<String>) -> Result<(), String> {
    let file = file().ok_or("No config folder: HOME is not set.")?;
    write_to(&file, keys, lines)
}

fn write_to(file: &Path, keys: &[&str], lines: Vec<String>) -> Result<(), String> {
    let old = std::fs::read_to_string(file).unwrap_or_default();
    let text = replace(&old, keys, lines);
    let save = || -> std::io::Result<()> {
        std::fs::create_dir_all(file.parent().unwrap())?;
        let staged = file.with_extension("new");
        std::fs::write(&staged, text)?;
        std::fs::rename(&staged, file)
    };
    save().map_err(|e| format!("Can't save {}: {e}", file.display()))
}

/// `old` without the lines of `keys`, then `lines`. A new file starts with
/// a comment.
fn replace(old: &str, keys: &[&str], lines: Vec<String>) -> String {
    let mut kept: Vec<String> = old
        .lines()
        .filter(|line| {
            line.split_once('=')
                .is_none_or(|(key, _)| !keys.contains(&key.trim()))
        })
        .map(str::to_string)
        .collect();
    if kept.is_empty() {
        kept.push("# iksplorer settings: key = value, one per line".into());
    }
    kept.extend(lines);
    kept.join("\n") + "\n"
}

impl FolderIcons {
    pub fn load(downloads: PathBuf) -> Self {
        Self {
            file: file(),
            chosen: parse(&read()),
            downloads,
        }
    }

    /// The icon to show for the folder at `path`.
    pub fn get(&self, path: &Path) -> FolderIcon {
        self.chosen
            .get(path)
            .cloned()
            .unwrap_or_else(|| self.default_for(path))
    }

    pub fn default_for(&self, path: &Path) -> FolderIcon {
        if path == self.downloads {
            FolderIcon::Emblem(Emblem::Downloads)
        } else {
            FolderIcon::PLAIN
        }
    }

    /// Chooses `icon` for `path` and saves the config file. Choosing the
    /// default removes the folder from the file.
    pub fn set(&mut self, path: &Path, icon: FolderIcon) -> Result<(), String> {
        if icon == self.default_for(path) {
            self.chosen.remove(path);
        } else {
            self.chosen.insert(path.to_path_buf(), icon);
        }
        let Some(file) = &self.file else {
            return Err("No config folder: HOME is not set.".into());
        };
        write_to(file, &[FOLDER_ICON], lines(&self.chosen))
    }
}

/// The folder icons in a config file's text.
fn parse(text: &str) -> HashMap<PathBuf, FolderIcon> {
    values(text, FOLDER_ICON)
        .filter_map(|value| {
            let (spec, path) = value.split_once(' ')?;
            let path = PathBuf::from(path);
            let icon = FolderIcon::from_spec(spec)?;
            path.is_absolute().then_some((path, icon))
        })
        .collect()
}

/// The folder-icon lines for `chosen`, sorted by path.
fn lines(chosen: &HashMap<PathBuf, FolderIcon>) -> Vec<String> {
    let mut icons: Vec<_> = chosen.iter().collect();
    icons.sort_by(|a, b| a.0.cmp(b.0));
    icons
        .into_iter()
        .map(|(path, icon)| format!("{FOLDER_ICON} = {} {}", icon.spec(), path.display()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_icons_round_trip_and_keep_other_lines() {
        let text = "# mine\nfolder-icon = music /home/me/My Music\nfolder-icon = nonsense /x\nfolder-icon = theme:folder-music /home/me/Songs\nfolder-icon = file:/home/me/my%20icon.png /home/me/x\ncolor = blue\n";
        let chosen = parse(text);
        assert_eq!(chosen.len(), 3);
        assert_eq!(
            chosen[Path::new("/home/me/Songs")],
            FolderIcon::Theme("folder-music".into())
        );
        assert_eq!(
            chosen[Path::new("/home/me/x")],
            FolderIcon::File("/home/me/my icon.png".into())
        );
        assert_eq!(
            chosen[Path::new("/home/me/My Music")],
            FolderIcon::Emblem(Emblem::Music)
        );
        let mut more = chosen.clone();
        more.insert("/home/me/Code".into(), FolderIcon::Emblem(Emblem::Code));
        assert_eq!(
            replace(text, &[FOLDER_ICON], lines(&more)),
            "# mine\ncolor = blue\nfolder-icon = code /home/me/Code\nfolder-icon = music /home/me/My Music\n\
             folder-icon = theme:folder-music /home/me/Songs\nfolder-icon = file:/home/me/my%20icon.png /home/me/x\n"
        );
    }

    #[test]
    fn downloads_by_default_until_changed() {
        let mut icons = FolderIcons {
            file: Some(
                std::env::temp_dir().join(format!("iksplorer-config-{}", std::process::id())),
            ),
            chosen: HashMap::new(),
            downloads: "/home/me/Downloads".into(),
        };
        let downloads = Path::new("/home/me/Downloads");
        assert_eq!(icons.get(downloads), FolderIcon::Emblem(Emblem::Downloads));
        assert_eq!(
            icons.get(Path::new("/home/me")),
            FolderIcon::Emblem(Emblem::Plain)
        );
        icons
            .set(downloads, FolderIcon::Emblem(Emblem::Plain))
            .unwrap();
        assert_eq!(icons.get(downloads), FolderIcon::Emblem(Emblem::Plain));
        icons
            .set(downloads, FolderIcon::Emblem(Emblem::Downloads))
            .unwrap();
        assert!(icons.chosen.is_empty());
        let _ = std::fs::remove_file(icons.file.as_ref().unwrap());
    }
}
