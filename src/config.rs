//! Settings in `<config dir>/iksplorer/config` (usually
//! ~/.config/iksplorer/config): a text file with one `key = value` setting
//! per line, as
//!
//! ```text
//! update-check = yes
//! update-last-check = 1796832010
//! update-latest = 0.1.2
//! folder-icon = music /home/me/Music
//! favorite = /home/me/Projects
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
const FAVORITE: &str = "favorite";

/// Favorite folders in the left pane: Home and Downloads always, then the
/// ones added from a folder's context menu, in the order they were added.
pub struct Favorites {
    file: Option<PathBuf>,
    fixed: [PathBuf; 2],
    added: Vec<PathBuf>,
}

impl Favorites {
    pub fn load(home: PathBuf, downloads: PathBuf) -> Self {
        Self {
            file: file(),
            fixed: [home, downloads],
            added: parse_favorites(&read()),
        }
    }

    /// The added favorites, not Home and Downloads.
    pub fn added(&self) -> &[PathBuf] {
        &self.added
    }

    /// Whether `path` is Home or Downloads, which can't be added or removed.
    pub fn is_fixed(&self, path: &Path) -> bool {
        self.fixed.iter().any(|f| f == path)
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.is_fixed(path) || self.added.iter().any(|f| f == path)
    }

    /// Adds `path` at the end and saves the config file.
    pub fn add(&mut self, path: &Path) -> Result<(), String> {
        if !self.contains(path) {
            self.added.push(path.to_path_buf());
        }
        self.save()
    }

    /// Removes `path` and saves the config file.
    pub fn remove(&mut self, path: &Path) -> Result<(), String> {
        self.added.retain(|f| f != path);
        self.save()
    }

    fn save(&self) -> Result<(), String> {
        let Some(file) = &self.file else {
            return Err("No config folder: HOME is not set.".into());
        };
        write_to(file, &[FAVORITE], favorite_lines(&self.added))
    }
}

/// The favorites in a config file's text, in order, without duplicates.
fn parse_favorites(text: &str) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for path in values(text, FAVORITE).map(PathBuf::from) {
        if path.is_absolute() && !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

fn favorite_lines(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|path| format!("{FAVORITE} = {}", path.display()))
        .collect()
}

/// Folder icons: the ones chosen in Properties, and the defaults (Downloads
/// for the downloads folder).
pub struct FolderIcons {
    file: Option<PathBuf>,
    chosen: HashMap<PathBuf, FolderIcon>,
    downloads: PathBuf,
}

pub fn renamed_path(path: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(old).ok()?;
    Some(if rest.as_os_str().is_empty() {
        new.to_owned()
    } else {
        new.join(rest)
    })
}

/// Keep added favorites and icon choices under a renamed directory.
pub fn renamed(
    favorites: &mut Favorites,
    icons: &mut FolderIcons,
    old: &Path,
    new: &Path,
) -> Result<(), String> {
    let mut changed = false;
    for path in &mut favorites.added {
        if let Some(updated) = renamed_path(path, old, new) {
            *path = updated;
            changed = true;
        }
    }
    let moved: Vec<_> = icons
        .chosen
        .keys()
        .filter_map(|p| renamed_path(p, old, new).map(|updated| (p.clone(), updated)))
        .collect();
    if !changed && moved.is_empty() {
        return Ok(());
    }
    for (path, updated) in moved {
        if let Some(icon) = icons.chosen.remove(&path) {
            icons.chosen.insert(updated, icon);
        }
    }
    let mut settings = favorite_lines(&favorites.added);
    settings.extend(lines(&icons.chosen));
    let file = favorites
        .file
        .as_ref()
        .ok_or("No config folder: HOME is not set.")?;
    write_to(file, &[FAVORITE, FOLDER_ICON], settings)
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
    fn favorites_round_trip_in_order() {
        let text = "favorite = /home/me/Zeta\nfolder-icon = music /home/me/Music\nfavorite = relative\nfavorite = /home/me/My Projects\nfavorite = /home/me/Zeta\n";
        let added = parse_favorites(text);
        assert_eq!(
            added,
            [
                PathBuf::from("/home/me/Zeta"),
                "/home/me/My Projects".into()
            ]
        );
        assert_eq!(
            replace(text, &[FAVORITE], favorite_lines(&added)),
            "folder-icon = music /home/me/Music\nfavorite = /home/me/Zeta\nfavorite = /home/me/My Projects\n"
        );
    }

    #[test]
    fn renamed_folder_keeps_nested_settings() {
        let file =
            std::env::temp_dir().join(format!("iksplorer-rename-config-{}", std::process::id()));
        let mut favorites = Favorites {
            file: Some(file.clone()),
            fixed: ["/home/me".into(), "/home/me/Downloads".into()],
            added: vec!["/old/sub".into(), "/older".into()],
        };
        let mut icons = FolderIcons {
            file: Some(file.clone()),
            chosen: parse("folder-icon = music /old\n"),
            downloads: "/home/me/Downloads".into(),
        };
        renamed(
            &mut favorites,
            &mut icons,
            Path::new("/old"),
            Path::new("/new"),
        )
        .unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            parse_favorites(&text),
            [PathBuf::from("/new/sub"), "/older".into()]
        );
        assert_eq!(
            parse(&text)[Path::new("/new")],
            FolderIcon::Emblem(Emblem::Music)
        );
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn favorites_add_and_remove() {
        let file = std::env::temp_dir().join(format!("iksplorer-favorites-{}", std::process::id()));
        let mut favorites = Favorites {
            file: Some(file.clone()),
            fixed: ["/home/me".into(), "/home/me/Downloads".into()],
            added: Vec::new(),
        };
        assert!(favorites.contains(Path::new("/home/me/Downloads")));
        assert!(favorites.is_fixed(Path::new("/home/me")));
        favorites.add(Path::new("/home/me/Code")).unwrap();
        favorites.add(Path::new("/home/me/Code")).unwrap();
        favorites.add(Path::new("/srv")).unwrap();
        assert_eq!(
            favorites.added(),
            [PathBuf::from("/home/me/Code"), "/srv".into()]
        );
        assert_eq!(
            parse_favorites(&std::fs::read_to_string(&file).unwrap()),
            favorites.added()
        );
        favorites.remove(Path::new("/home/me/Code")).unwrap();
        assert_eq!(favorites.added(), [PathBuf::from("/srv")]);
        assert_eq!(
            parse_favorites(&std::fs::read_to_string(&file).unwrap()),
            favorites.added()
        );
        let _ = std::fs::remove_file(file);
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
