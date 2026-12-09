//! The system icon theme (the freedesktop icon theme standard): which icons
//! it has, by category, and where their files are. Read once, in the
//! background, for the icon picker and for folders with a theme icon.

use eframe::egui;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// The size icons are picked at, when a theme has several.
const SIZE: u32 = 48;

pub struct Icon {
    pub name: String,
}

pub struct Index {
    pub theme: String,
    /// Categories ("Places", "Apps", …), each sorted by name.
    pub categories: Vec<(String, Vec<Icon>)>,
    paths: HashMap<String, PathBuf>,
}

static INDEX: OnceLock<Index> = OnceLock::new();

/// Starts reading the theme, once; repaints when done.
pub fn load(ctx: &egui::Context) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = INDEX.set(build(&theme_name()));
        ctx.request_repaint();
    });
}

/// The theme's icons, once read.
pub fn index() -> Option<&'static Index> {
    INDEX.get()
}

/// The file of the icon called `name`, once the theme is read.
pub fn lookup(name: &str) -> Option<&'static Path> {
    index()?.paths.get(name).map(PathBuf::as_path)
}

/// The desktop's icon theme: Cinnamon's, else GNOME's, else hicolor.
fn theme_name() -> String {
    [
        "org.cinnamon.desktop.interface",
        "org.gnome.desktop.interface",
    ]
    .iter()
    .find_map(|schema| {
        let output = std::process::Command::new("gsettings")
            .args(["get", schema, "icon-theme"])
            .output()
            .ok()?;
        let name = String::from_utf8_lossy(&output.stdout)
            .trim()
            .trim_matches('\'')
            .to_string();
        (output.status.success() && !name.is_empty()).then_some(name)
    })
    .unwrap_or_else(|| "hicolor".into())
}

/// Where themes are: ~/.icons, then the data folders' icons.
fn base_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")));
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.map(|h| h.join(".icons"))
        .into_iter()
        .chain(data_home.map(|d| d.join("icons")))
        .chain(data_dirs.split(':').map(|d| PathBuf::from(d).join("icons")))
        .collect()
}

/// One folder of a theme, from its index.theme.
#[derive(Debug, PartialEq)]
struct Dir {
    path: String,
    context: String,
    size: u32,
    scale: u32,
    scalable: bool,
}

/// A theme's index.theme: the themes it inherits from, and its folders.
fn parse_index(text: &str) -> (Vec<String>, Vec<Dir>) {
    let mut inherits = Vec::new();
    let mut dirs = Vec::new();
    let mut listed = HashSet::new();
    let mut section = String::new();
    let mut current: Option<Dir> = None;
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            dirs.extend(current.take());
            section = name.to_string();
            if listed.contains(name) {
                current = Some(Dir {
                    path: name.into(),
                    context: String::new(),
                    size: 0,
                    scale: 1,
                    scalable: false,
                });
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if section == "Icon Theme" {
            match key {
                "Inherits" => inherits = value.split(',').map(|s| s.trim().to_string()).collect(),
                "Directories" | "ScaledDirectories" => {
                    listed.extend(value.split(',').map(|s| s.trim().to_string()));
                }
                _ => {}
            }
        } else if let Some(dir) = &mut current {
            match key {
                "Context" => dir.context = value.into(),
                "Size" => dir.size = value.parse().unwrap_or(0),
                "Scale" => dir.scale = value.parse().unwrap_or(1),
                "Type" => dir.scalable = value == "Scalable",
                _ => {}
            }
        }
    }
    dirs.extend(current);
    (inherits, dirs)
}

/// How well a folder's icons fit: lower is better. Scalable ones fit best.
fn fit(dir: &Dir) -> u32 {
    if dir.scalable {
        0
    } else {
        1 + dir.size.abs_diff(SIZE)
    }
}

/// Category names as the picker shows them, in this order first.
const CATEGORIES: [(&str, &str); 8] = [
    ("Places", "Places"),
    ("Applications", "Apps"),
    ("Devices", "Devices"),
    ("MimeTypes", "File types"),
    ("Categories", "Categories"),
    ("Emblems", "Emblems"),
    ("Status", "Status"),
    ("Actions", "Actions"),
];

fn build(theme: &str) -> Index {
    let bases = base_dirs();
    // The theme, the ones it inherits from (breadth first), then hicolor.
    let mut chain = Vec::new();
    let mut queue = VecDeque::from([theme.to_string()]);
    let mut themes = Vec::new();
    while let Some(name) = queue.pop_front() {
        if chain.contains(&name) {
            continue;
        }
        let roots: Vec<PathBuf> = bases
            .iter()
            .map(|b| b.join(&name))
            .filter(|r| r.is_dir())
            .collect();
        let Some(text) = roots
            .iter()
            .find_map(|r| std::fs::read_to_string(r.join("index.theme")).ok())
        else {
            continue;
        };
        let (inherits, dirs) = parse_index(&text);
        queue.extend(inherits);
        chain.push(name);
        themes.push((roots, dirs));
        if queue.is_empty() && !chain.iter().any(|t| t == "hicolor") {
            queue.push_back("hicolor".into());
        }
    }

    // Name → (fit, context, path); the first theme with the icon wins.
    let mut chosen: HashMap<String, (u32, String, PathBuf)> = HashMap::new();
    for (roots, dirs) in &themes {
        let mut own: HashMap<String, (u32, String, PathBuf)> = HashMap::new();
        for dir in dirs
            .iter()
            .filter(|d| d.scale == 1 && !d.context.is_empty())
        {
            for root in roots {
                let Ok(entries) = std::fs::read_dir(root.join(&dir.path)) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                        continue;
                    };
                    if !matches!(ext, "svg" | "png") {
                        continue;
                    }
                    let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    // Monochrome variants: not for folders.
                    if name.ends_with("-symbolic") {
                        continue;
                    }
                    let score = fit(dir);
                    if own.get(name).is_none_or(|(best, ..)| score < *best) {
                        own.insert(name.into(), (score, dir.context.clone(), path));
                    }
                }
            }
        }
        for (name, value) in own {
            chosen.entry(name).or_insert(value);
        }
    }

    let mut groups: HashMap<String, Vec<Icon>> = HashMap::new();
    let mut paths = HashMap::new();
    for (name, (_, context, path)) in chosen {
        paths.insert(name.clone(), path);
        let label = CATEGORIES
            .iter()
            .find(|(c, _)| *c == context)
            .map_or(context.clone(), |(_, l)| l.to_string());
        groups.entry(label).or_default().push(Icon { name });
    }
    let mut categories: Vec<(String, Vec<Icon>)> = groups.into_iter().collect();
    for (_, icons) in &mut categories {
        icons.sort_by(|a, b| a.name.cmp(&b.name));
    }
    let rank = |label: &str| {
        CATEGORIES
            .iter()
            .position(|(_, l)| *l == label)
            .unwrap_or(CATEGORIES.len())
    };
    categories.sort_by(|a, b| rank(&a.0).cmp(&rank(&b.0)).then(a.0.cmp(&b.0)));
    Index {
        theme: theme.into(),
        categories,
        paths,
    }
}

/// An image file as an egui image source.
pub fn file_uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_theme_folders_and_parents() {
        let text = "\
[Icon Theme]
Name=Mint-Y
Inherits=Adwaita, hicolor
Directories=places/48,apps/scalable,places/48@2x

[places/48]
Context=Places
Size=48
Type=Fixed

[apps/scalable]
Context=Applications
Size=16
Type=Scalable

[places/48@2x]
Context=Places
Size=48
Scale=2

[unlisted/16]
Context=Places
";
        let (inherits, dirs) = parse_index(text);
        assert_eq!(inherits, ["Adwaita", "hicolor"]);
        assert_eq!(dirs.len(), 3);
        assert_eq!(dirs[0].context, "Places");
        assert_eq!(fit(&dirs[0]), 1);
        assert!(dirs[1].scalable);
        assert_eq!(fit(&dirs[1]), 0);
        assert_eq!(dirs[2].scale, 2);
    }
}
