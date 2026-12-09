//! The folder tree in the left pane, one row at a time: connector lines,
//! an icon (an open folder when expanded) and the name, on a fixed grid.
//! Its icons are also used in the file list.

use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};

pub const ROW_HEIGHT: f32 = 24.;
/// Width of one indentation level, which is also the icon column.
pub const INDENT: f32 = 18.;
const LEFT: f32 = 4.;
/// Size of the area an icon is painted in.
pub const ICON_SIZE: egui::Vec2 = egui::vec2(15., 12.);

#[derive(Clone, PartialEq)]
pub enum Kind {
    Home,
    Folder(FolderIcon),
    Drive,
    File(FileType),
}

/// A folder's icon, chosen in its Properties: one of iksplorer's own, an
/// icon of the system theme by name, or an image file.
#[derive(Clone, Debug, PartialEq)]
pub enum FolderIcon {
    Emblem(Emblem),
    Theme(String),
    File(std::path::PathBuf),
}

impl FolderIcon {
    pub const PLAIN: FolderIcon = FolderIcon::Emblem(Emblem::Plain);

    /// How the config file writes it, without spaces: "music",
    /// "theme:folder-music", "file:/home/me/my%20icon.png".
    pub fn spec(&self) -> String {
        match self {
            FolderIcon::Emblem(emblem) => emblem.name().into(),
            FolderIcon::Theme(name) => format!("theme:{name}"),
            FolderIcon::File(path) => format!(
                "file:{}",
                path.display()
                    .to_string()
                    .replace('%', "%25")
                    .replace(' ', "%20")
            ),
        }
    }

    pub fn from_spec(spec: &str) -> Option<Self> {
        if let Some(name) = spec.strip_prefix("theme:") {
            (!name.is_empty()).then(|| FolderIcon::Theme(name.into()))
        } else if let Some(path) = spec.strip_prefix("file:") {
            let path = std::path::PathBuf::from(path.replace("%20", " ").replace("%25", "%"));
            path.is_absolute().then_some(FolderIcon::File(path))
        } else {
            Emblem::from_name(spec).map(FolderIcon::Emblem)
        }
    }
}

/// A sign on the front of a folder icon, chosen in its Properties.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Emblem {
    Plain,
    Downloads,
    Documents,
    Pictures,
    Music,
    Videos,
    Code,
    Desktop,
    Archive,
    Star,
    Heart,
}

impl Emblem {
    pub const ALL: [Emblem; 11] = [
        Emblem::Plain,
        Emblem::Downloads,
        Emblem::Documents,
        Emblem::Pictures,
        Emblem::Music,
        Emblem::Videos,
        Emblem::Code,
        Emblem::Desktop,
        Emblem::Archive,
        Emblem::Star,
        Emblem::Heart,
    ];

    /// Its name in the config file.
    pub fn name(self) -> &'static str {
        match self {
            Emblem::Plain => "plain",
            Emblem::Downloads => "downloads",
            Emblem::Documents => "documents",
            Emblem::Pictures => "pictures",
            Emblem::Music => "music",
            Emblem::Videos => "videos",
            Emblem::Code => "code",
            Emblem::Desktop => "desktop",
            Emblem::Archive => "archive",
            Emblem::Star => "star",
            Emblem::Heart => "heart",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.name() == name)
    }

    /// For tooltips.
    pub fn label(self) -> &'static str {
        match self {
            Emblem::Plain => "Plain folder",
            Emblem::Downloads => "Downloads",
            Emblem::Documents => "Documents",
            Emblem::Pictures => "Pictures",
            Emblem::Music => "Music",
            Emblem::Videos => "Videos",
            Emblem::Code => "Code",
            Emblem::Desktop => "Desktop",
            Emblem::Archive => "Archive",
            Emblem::Star => "Star",
            Emblem::Heart => "Heart",
        }
    }

    fn image(self) -> Option<egui::ImageSource<'static>> {
        Some(match self {
            Emblem::Plain => return None,
            Emblem::Downloads => egui::include_image!("../assets/icons/emblems/downloads.svg"),
            Emblem::Documents => egui::include_image!("../assets/icons/emblems/documents.svg"),
            Emblem::Pictures => egui::include_image!("../assets/icons/emblems/pictures.svg"),
            Emblem::Music => egui::include_image!("../assets/icons/emblems/music.svg"),
            Emblem::Videos => egui::include_image!("../assets/icons/emblems/videos.svg"),
            Emblem::Code => egui::include_image!("../assets/icons/emblems/code.svg"),
            Emblem::Desktop => egui::include_image!("../assets/icons/emblems/desktop.svg"),
            Emblem::Archive => egui::include_image!("../assets/icons/emblems/archive.svg"),
            Emblem::Star => egui::include_image!("../assets/icons/emblems/star.svg"),
            Emblem::Heart => egui::include_image!("../assets/icons/emblems/heart.svg"),
        })
    }
}

/// A folder's icon, `size` points square. iksplorer's own show open or
/// closed; a theme icon not found (yet) shows as a plain folder.
pub fn paint_folder(ui: &egui::Ui, center: Pos2, size: f32, icon: &FolderIcon, open: bool) {
    let rect = Rect::from_center_size(center, egui::Vec2::splat(size));
    let file = match icon {
        FolderIcon::Emblem(emblem) => return paint_emblem(ui, rect, *emblem, open),
        FolderIcon::Theme(name) => crate::icons::lookup(name),
        FolderIcon::File(path) => Some(path.as_path()),
    };
    match file {
        // A little smaller: theme icons fill their whole box.
        Some(path) => {
            egui::Image::new(crate::icons::file_uri(path)).paint_at(ui, rect.shrink(size / 12.))
        }
        None => paint_emblem(ui, rect, Emblem::Plain, open),
    }
}

fn paint_emblem(ui: &egui::Ui, rect: Rect, emblem: Emblem, open: bool) {
    let size = rect.width();
    // In their own colors, whatever the theme or selection.
    egui::Image::new(if open { FOLDER_OPEN } else { FOLDER }).paint_at(ui, rect);
    if let Some(image) = emblem.image() {
        // Emblems sit on the front, which is lower when the folder is open.
        let rect = if open {
            rect.translate(egui::vec2(0., size / 24.))
        } else {
            rect
        };
        egui::Image::new(image).paint_at(ui, rect);
    }
}

/// What a file holds, from its extension: picks its icon.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FileType {
    Other,
    Text,
    Document,
    Pdf,
    Spreadsheet,
    Presentation,
    Image,
    Video,
    Audio,
    Archive,
    Code,
}

impl FileType {
    pub fn of(path: &std::path::Path) -> Self {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return Self::Other;
        };
        match ext.to_ascii_lowercase().as_str() {
            "txt" | "md" | "markdown" | "log" | "rst" | "nfo" | "readme" => Self::Text,
            "doc" | "docx" | "odt" | "rtf" | "pages" | "epub" => Self::Document,
            "pdf" => Self::Pdf,
            "xls" | "xlsx" | "ods" | "csv" | "tsv" | "numbers" => Self::Spreadsheet,
            "ppt" | "pptx" | "odp" | "key" => Self::Presentation,
            "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "svg" | "ico"
            | "heic" | "heif" | "avif" | "raw" | "cr2" | "nef" | "arw" | "dng" | "psd" | "xcf"
            | "qoi" | "tga" => Self::Image,
            "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" | "flv" | "m4v" | "mpg" | "mpeg"
            | "3gp" | "ogv" => Self::Video,
            "mp3" | "wav" | "flac" | "ogg" | "oga" | "opus" | "m4a" | "aac" | "wma" | "aiff"
            | "mid" | "midi" => Self::Audio,
            "zip" | "tar" | "gz" | "tgz" | "xz" | "txz" | "bz2" | "tbz2" | "zst" | "7z" | "rar"
            | "lz" | "lzma" | "cab" | "deb" | "rpm" | "apk" | "jar" | "iso" | "dmg" => {
                Self::Archive
            }
            "rs" | "py" | "js" | "mjs" | "jsx" | "ts" | "tsx" | "c" | "h" | "cc" | "cpp"
            | "hpp" | "cs" | "java" | "kt" | "go" | "rb" | "php" | "swift" | "lua" | "pl"
            | "sh" | "bash" | "zsh" | "fish" | "html" | "htm" | "css" | "scss" | "json"
            | "yaml" | "yml" | "toml" | "xml" | "ini" | "conf" | "sql" | "vue" | "svelte"
            | "dart" | "zig" | "hs" | "ex" | "exs" | "erl" | "r" | "m" | "scala" | "lock" => {
                Self::Code
            }
            _ => Self::Other,
        }
    }

    fn icon(self) -> egui::ImageSource<'static> {
        match self {
            Self::Other => egui::include_image!("../assets/icons/files/file.svg"),
            Self::Text => egui::include_image!("../assets/icons/files/text.svg"),
            Self::Document => egui::include_image!("../assets/icons/files/document.svg"),
            Self::Pdf => egui::include_image!("../assets/icons/files/pdf.svg"),
            Self::Spreadsheet => egui::include_image!("../assets/icons/files/spreadsheet.svg"),
            Self::Presentation => egui::include_image!("../assets/icons/files/presentation.svg"),
            Self::Image => egui::include_image!("../assets/icons/files/image.svg"),
            Self::Video => egui::include_image!("../assets/icons/files/video.svg"),
            Self::Audio => egui::include_image!("../assets/icons/files/audio.svg"),
            Self::Archive => egui::include_image!("../assets/icons/files/archive.svg"),
            Self::Code => egui::include_image!("../assets/icons/files/code.svg"),
        }
    }
}

pub struct Row<'a> {
    pub label: &'a str,
    pub kind: Kind,
    /// 0 for the roots (favorites, devices).
    pub depth: usize,
    /// For each ancestor below the roots, outermost first: whether it is the
    /// last of its siblings, so its connector line ends there.
    pub ancestors_last: &'a [bool],
    /// Whether this row is the last of its siblings.
    pub last: bool,
    /// Expanded: a folder shows as open.
    pub open: bool,
    pub selected: bool,
}

pub struct Clicked {
    pub response: egui::Response,
    /// The icon was clicked: expand or collapse without navigating.
    pub toggle: bool,
    /// The rest of the row was clicked: open the folder.
    pub navigate: bool,
}

fn column_center(left: f32, column: usize) -> f32 {
    left + LEFT + column as f32 * INDENT + INDENT / 2.
}

pub fn show(ui: &mut egui::Ui, row: &Row) -> Clicked {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let text_color = if row.selected {
        ui.visuals().selection.stroke.color
    } else {
        ui.visuals().text_color()
    };
    let galley = ui
        .painter()
        .layout_no_wrap(row.label.to_owned(), font, text_color);
    let text_x = LEFT + (row.depth + 1) as f32 * INDENT + 5.;
    let width = ui.available_width().max(text_x + galley.size().x + 8.);
    let (rect, response) = ui.allocate_exact_size(vec2(width, ROW_HEIGHT), Sense::click());
    let icon_area = Rect::from_center_size(
        pos2(column_center(rect.left(), row.depth), rect.center().y),
        vec2(INDENT, ROW_HEIGHT),
    );
    let on_icon = |pos: Option<Pos2>| pos.is_some_and(|p| icon_area.contains(p));

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let visuals = ui.visuals();
        if row.selected {
            painter.rect_filled(rect, 4., visuals.selection.bg_fill);
        } else if response.hovered() {
            painter.rect_filled(rect, 4., visuals.widgets.hovered.weak_bg_fill);
        }
        let line = Stroke::new(1., visuals.weak_text_color().gamma_multiply(0.6));
        let (top, mid, bottom) = (rect.top(), rect.center().y, rect.bottom());

        // Lines of ancestors that have siblings further down.
        for (column, &last) in row.ancestors_last.iter().enumerate() {
            if !last {
                let x = column_center(rect.left(), column);
                painter.vline(x, top..=bottom, line);
            }
        }
        // This row's elbow from its parent's line to its icon.
        if row.depth > 0 {
            let x = column_center(rect.left(), row.depth - 1);
            painter.vline(x, top..=if row.last { mid } else { bottom }, line);
            painter.hline(x..=icon_area.center().x - ICON_SIZE.x / 2. - 2., mid, line);
        }

        let icon_color = if row.selected {
            text_color
        } else if on_icon(response.hover_pos()) {
            visuals.strong_text_color()
        } else {
            visuals.text_color().gamma_multiply(0.85)
        };
        paint(
            ui,
            Rect::from_center_size(icon_area.center(), ICON_SIZE),
            &row.kind,
            row.open,
            icon_color,
        );

        painter.galley(
            pos2(rect.left() + text_x, mid - galley.size().y / 2.),
            galley,
            text_color,
        );
    }

    let clicked = response.clicked();
    let toggle = clicked && on_icon(response.interact_pointer_pos());
    Clicked {
        navigate: clicked && !toggle,
        toggle,
        response,
    }
}

/// An icon as a widget, in the text color, for the file list.
pub fn icon(ui: &mut egui::Ui, kind: Kind) {
    let (rect, _) = ui.allocate_exact_size(ICON_SIZE, Sense::hover());
    let color = ui.visuals().text_color().gamma_multiply(0.85);
    paint(ui, rect, &kind, false, color);
}

/// A section title ("FAVORITES"), aligned with the rows' arrows.
pub fn heading(ui: &mut egui::Ui, title: &str) {
    ui.horizontal(|ui| {
        ui.add_space(LEFT + 2.);
        ui.label(
            egui::RichText::new(title)
                .strong()
                .size(11.)
                .color(ui.visuals().weak_text_color()),
        );
    });
    ui.add_space(4.);
}

/// A weak line in place of the subfolders ("Loading…"), at `depth`.
pub fn note(ui: &mut egui::Ui, depth: usize, text: &str) -> egui::Response {
    ui.horizontal(|ui| {
        ui.set_min_height(ROW_HEIGHT);
        ui.add_space(LEFT + (depth + 1) as f32 * INDENT + 4.);
        ui.weak(text)
    })
    .inner
}

// Folders: yellow, comic style (flat fills, dark outline), seen from the
// front, like the folder emoji but upright.
const FOLDER: egui::ImageSource = egui::include_image!("../assets/icons/folder.svg");
const FOLDER_OPEN: egui::ImageSource = egui::include_image!("../assets/icons/folder-open.svg");

/// Paints `kind` inside `r` (ICON_SIZE); `open` shows a folder opened.
fn paint(ui: &egui::Ui, r: Rect, kind: &Kind, open: bool, color: Color32) {
    let painter = ui.painter();
    // As heavy as the folder drawings.
    let stroke = Stroke::new(1.6, color);
    match kind {
        Kind::Folder(icon) => {
            // The drawing fills 18 × 14 of its 24 × 24 box.
            paint_folder(ui, r.center(), 20., icon, open);
        }
        Kind::Home => {
            let (l, t, right, b) = (r.left() + 1., r.top() - 1., r.right() - 1., r.bottom());
            let cx = r.center().x;
            painter.line(
                vec![pos2(l - 1., t + 6.), pos2(cx, t), pos2(right + 1., t + 6.)],
                stroke,
            );
            painter.line(
                vec![
                    pos2(l + 1., t + 5.),
                    pos2(l + 1., b),
                    pos2(right - 1., b),
                    pos2(right - 1., t + 5.),
                ],
                stroke,
            );
            painter.rect_filled(
                Rect::from_min_max(pos2(cx - 1.5, b - 5.), pos2(cx + 1.5, b)),
                0.,
                color,
            );
        }
        Kind::File(file_type) => {
            egui::Image::new(file_type.icon()).paint_at(
                ui,
                Rect::from_center_size(r.center(), egui::Vec2::splat(20.)),
            );
        }
        Kind::Drive => {
            let body = Rect::from_min_max(pos2(r.left(), r.top() + 2.), r.right_bottom());
            painter.rect_stroke(body, 2., stroke, StrokeKind::Middle);
            painter.hline(body.left()..=body.right(), body.center().y, stroke);
            painter.circle_filled(pos2(body.right() - 3., body.bottom() - 2.5), 1., color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    #[test]
    fn file_types_from_extensions() {
        for (name, kind) in [
            ("notes.TXT", FileType::Text),
            ("photo.JPeG", FileType::Image),
            ("clip.mkv", FileType::Video),
            ("song.flac", FileType::Audio),
            ("backup.tar.gz", FileType::Archive),
            ("main.rs", FileType::Code),
            ("paper.pdf", FileType::Pdf),
            ("table.csv", FileType::Spreadsheet),
            ("Makefile", FileType::Other),
            ("data.bin", FileType::Other),
        ] {
            assert_eq!(FileType::of(Path::new(name)), kind, "{name}");
        }
    }
}
