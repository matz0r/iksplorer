//! Disk usage of a folder: what each entry takes up, scanned in the
//! background and shown as a pie chart.

use crate::filesystem::size_label;
use eframe::egui::{self, Color32, Pos2, Sense, Stroke, Ui, Vec2};
use std::{
    collections::HashSet,
    f32::consts::{FRAC_PI_2, TAU},
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

/// Slices with a color of their own; the rest are folded into "Other".
const SLICES: usize = 7;
const RADIUS: f32 = 110.;

/// Categorical colors in a fixed order, checked for color-blind safety; light
/// and dark are the same hues, stepped for each background.
const LIGHT: [Color32; SLICES] = [
    Color32::from_rgb(0x25, 0x7d, 0xe0),
    Color32::from_rgb(0xf4, 0x72, 0x30),
    Color32::from_rgb(0x00, 0xb8, 0x94),
    Color32::from_rgb(0xf2, 0xa6, 0x00),
    Color32::from_rgb(0xee, 0x7f, 0xac),
    Color32::from_rgb(0x00, 0x8a, 0x17),
    Color32::from_rgb(0x6a, 0x4c, 0xe2),
];
const DARK: [Color32; SLICES] = [
    Color32::from_rgb(0x33, 0x8c, 0xed),
    Color32::from_rgb(0xe7, 0x66, 0x24),
    Color32::from_rgb(0x00, 0xa8, 0x88),
    Color32::from_rgb(0xd2, 0x8e, 0x05),
    Color32::from_rgb(0xe2, 0x4d, 0x8b),
    Color32::from_rgb(0x0a, 0xac, 0x23),
    Color32::from_rgb(0x98, 0x87, 0xef),
];

/// One entry of the folder and everything in it.
pub struct Item {
    pub name: String,
    pub path: PathBuf,
    pub directory: bool,
    pub size: u64,
}

enum Msg {
    Item(Item),
    Unreadable,
    Done,
}

/// A running or finished scan of one folder. Dropping it stops the scan.
pub struct Scan {
    pub dir: PathBuf,
    /// Largest first.
    items: Vec<Item>,
    done: bool,
    unreadable: bool,
    rx: mpsc::Receiver<Msg>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Scan {
    /// Starts scanning `dir`, hidden entries included. Folders on other file
    /// systems (mounted drives, /proc) and symbolic links count as nothing,
    /// and hard-linked files count once.
    pub fn start(ctx: &egui::Context, dir: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (ctx, path, stop) = (ctx.clone(), dir.clone(), cancel.clone());
        thread::spawn(move || {
            let send = |msg| {
                let sent = tx.send(msg).is_ok();
                ctx.request_repaint();
                sent
            };
            let (Ok(meta), Ok(entries)) = (fs::metadata(&path), fs::read_dir(&path)) else {
                send(Msg::Unreadable);
                send(Msg::Done);
                return;
            };
            let mut seen = HashSet::new();
            for entry in entries.flatten() {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let mut unreadable = false;
                let path = entry.path();
                let Ok(entry_meta) = entry.metadata() else {
                    continue;
                };
                let size = size(&path, meta.dev(), &mut seen, &stop, &mut unreadable);
                let item = Item {
                    name: entry.file_name().to_string_lossy().into(),
                    directory: entry_meta.is_dir(),
                    path,
                    size,
                };
                if (unreadable && !send(Msg::Unreadable)) || !send(Msg::Item(item)) {
                    return;
                }
            }
            send(Msg::Done);
        });
        Self {
            dir,
            items: Vec::new(),
            done: false,
            unreadable: false,
            rx,
            cancel,
        }
    }

    fn receive(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Item(item) => {
                    let at = self.items.partition_point(|i| i.size >= item.size);
                    self.items.insert(at, item);
                }
                Msg::Unreadable => self.unreadable = true,
                Msg::Done => self.done = true,
            }
        }
    }
}

/// Bytes in `path` and below, without leaving the file system `dev`.
fn size(
    path: &Path,
    dev: u64,
    seen: &mut HashSet<(u64, u64)>,
    cancel: &AtomicBool,
    unreadable: &mut bool,
) -> u64 {
    let mut count = |meta: &fs::Metadata| {
        if meta.is_file() && (meta.nlink() < 2 || seen.insert((meta.dev(), meta.ino()))) {
            meta.len()
        } else {
            0
        }
    };
    let Ok(meta) = fs::symlink_metadata(path) else {
        *unreadable = true;
        return 0;
    };
    if !meta.is_dir() {
        return count(&meta);
    }
    if meta.dev() != dev {
        return 0;
    }
    let mut total = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            *unreadable = true;
            continue;
        };
        for entry in entries.flatten() {
            // Doesn't follow symbolic links.
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                if meta.dev() == dev {
                    stack.push(entry.path());
                }
            } else {
                total += count(&meta);
            }
        }
    }
    total
}

/// A slice of the chart: one entry, or "Other" (`path` is `None`).
struct Slice {
    label: String,
    path: Option<PathBuf>,
    directory: bool,
    size: u64,
    color: Color32,
}

fn slices(items: &[Item], dark: bool) -> Vec<Slice> {
    let colors = if dark { DARK } else { LIGHT };
    let items: Vec<&Item> = items.iter().filter(|i| i.size > 0).collect();
    let (own, rest) = if items.len() > SLICES + 1 {
        items.split_at(SLICES)
    } else {
        (&items[..], &[][..])
    };
    let mut slices: Vec<Slice> = own
        .iter()
        .zip(colors.iter().cycle())
        .map(|(item, &color)| Slice {
            label: item.name.clone(),
            path: Some(item.path.clone()),
            directory: item.directory,
            size: item.size,
            color,
        })
        .collect();
    if !rest.is_empty() {
        slices.push(Slice {
            label: format!("{} others", rest.len()),
            path: None,
            directory: false,
            size: rest.iter().map(|i| i.size).sum(),
            color: if dark {
                Color32::from_gray(0x6a)
            } else {
                Color32::from_gray(0xa8)
            },
        });
    }
    slices
}

/// Shows the Disk usage window for `scan`. Returns a folder to open when one
/// of its slices was clicked, and false in the second value when the window
/// was closed.
pub fn window(ctx: &egui::Context, scan: &mut Scan) -> (Option<PathBuf>, bool) {
    scan.receive();
    let mut open = true;
    let mut navigate = None;
    egui::Window::new("Disk usage")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ctx.content_rect().center())
        .show(ctx, |ui| navigate = contents(ui, scan));
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        open = false;
    }
    (navigate, open)
}

fn contents(ui: &mut Ui, scan: &Scan) -> Option<PathBuf> {
    let total: u64 = scan.items.iter().map(|i| i.size).sum();
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(scan.dir.to_string_lossy()).strong());
    });
    ui.horizontal(|ui| {
        let entries = match scan.items.len() {
            1 => "1 entry".into(),
            n => format!("{n} entries"),
        };
        ui.weak(format!("{} in {entries}", size_label(Some(total))));
        if !scan.done {
            ui.spinner();
            ui.weak("Scanning…");
        }
    });
    ui.add_space(8.);
    let slices = slices(&scan.items, ui.visuals().dark_mode);
    if slices.is_empty() {
        if scan.done {
            ui.label("Nothing here takes up space.");
        }
        return None;
    }
    let mut navigate = None;
    ui.horizontal_top(|ui| {
        let (hovered, clicked) = pie(ui, &slices, total);
        ui.add_space(16.);
        let (hovered_row, clicked_row) = legend(ui, &slices, total, hovered);
        let clicked = clicked.or(clicked_row);
        if hovered.or(hovered_row).is_some_and(|i| slices[i].directory) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if let Some(i) = clicked
            && slices[i].directory
        {
            navigate = slices[i].path.clone();
        }
    });
    if scan.unreadable {
        ui.add_space(6.);
        ui.weak("Some folders could not be read and are not counted.");
    }
    ui.weak("Click a folder to open it.");
    navigate
}

/// Draws the pie; returns the hovered and the clicked slice.
fn pie(ui: &mut Ui, slices: &[Slice], total: u64) -> (Option<usize>, Option<usize>) {
    let side = 2. * RADIUS + 16.;
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
    let center = rect.center();
    let painter = ui.painter_at(rect);
    let surface = ui.visuals().window_fill;

    // Start at the top and go clockwise.
    let mut bounds = Vec::with_capacity(slices.len());
    let mut start = -FRAC_PI_2;
    for slice in slices {
        let sweep = TAU * slice.size as f32 / total.max(1) as f32;
        bounds.push((start, start + sweep));
        start += sweep;
    }

    let hovered = response.hover_pos().and_then(|pos| {
        let offset = pos - center;
        if offset.length() > RADIUS {
            return None;
        }
        let mut angle = offset.y.atan2(offset.x);
        if angle < -FRAC_PI_2 {
            angle += TAU;
        }
        bounds.iter().position(|&(a, b)| angle >= a && angle < b)
    });

    for (i, (slice, &(a, b))) in slices.iter().zip(&bounds).enumerate() {
        let radius = if hovered == Some(i) {
            RADIUS + 6.
        } else {
            RADIUS
        };
        wedge(&painter, center, radius, a, b, slice.color);
    }
    // Gaps in the window color between slices.
    if slices.len() > 1 {
        for &(a, _) in &bounds {
            let edge = center + Vec2::angled(a) * (RADIUS + 8.);
            painter.line_segment([center, edge], Stroke::new(2., surface));
        }
    }

    if let Some(i) = hovered {
        response.clone().on_hover_ui_at_pointer(|ui| {
            ui.strong(&slices[i].label);
            ui.label(format!(
                "{} · {}",
                size_label(Some(slices[i].size)),
                percent(slices[i].size, total)
            ));
        });
    }
    let clicked = if response.clicked() { hovered } else { None };
    (hovered, clicked)
}

/// A filled pie slice from angle `a` to `b`.
fn wedge(painter: &egui::Painter, center: Pos2, radius: f32, a: f32, b: f32, color: Color32) {
    let steps = (((b - a) / TAU) * 180.).ceil().max(1.) as usize;
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(center, color);
    for step in 0..=steps {
        let angle = a + (b - a) * step as f32 / steps as f32;
        mesh.colored_vertex(center + Vec2::angled(angle) * radius, color);
        if step > 0 {
            mesh.add_triangle(0, step as u32, step as u32 + 1);
        }
    }
    painter.add(mesh);
    // Smooth the outer edge.
    let arc: Vec<Pos2> = (0..=steps)
        .map(|s| center + Vec2::angled(a + (b - a) * s as f32 / steps as f32) * radius)
        .collect();
    painter.add(egui::Shape::line(arc, Stroke::new(1., color)));
}

/// The legend: one row per slice. Returns the hovered and the clicked row.
fn legend(
    ui: &mut Ui,
    slices: &[Slice],
    total: u64,
    highlight: Option<usize>,
) -> (Option<usize>, Option<usize>) {
    let mut hovered = None;
    let mut clicked = None;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.;
        for (i, slice) in slices.iter().enumerate() {
            let (rect, response) = ui.allocate_exact_size(egui::vec2(340., 26.), Sense::click());
            if response.hovered() || highlight == Some(i) {
                ui.painter()
                    .rect_filled(rect, 4., ui.visuals().widgets.hovered.bg_fill);
            }
            let painter = ui.painter_at(rect);
            let swatch = egui::Rect::from_center_size(
                egui::pos2(rect.left() + 14., rect.center().y),
                Vec2::splat(12.),
            );
            painter.rect_filled(swatch, 3., slice.color);
            let text = ui.visuals().text_color();
            let weak = ui.visuals().weak_text_color();
            let font = egui::TextStyle::Body.resolve(ui.style());
            let name = if slice.directory {
                format!("{}/", slice.label)
            } else {
                slice.label.clone()
            };
            let mut job = egui::text::LayoutJob::simple_singleline(name, font.clone(), text);
            job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width() - 170.);
            let galley = ui.painter().layout_job(job);
            painter.galley(
                egui::pos2(rect.left() + 28., rect.center().y - galley.size().y / 2.),
                galley,
                text,
            );
            painter.text(
                egui::pos2(rect.right() - 58., rect.center().y),
                egui::Align2::RIGHT_CENTER,
                size_label(Some(slice.size)),
                font.clone(),
                text,
            );
            painter.text(
                egui::pos2(rect.right() - 8., rect.center().y),
                egui::Align2::RIGHT_CENTER,
                percent(slice.size, total),
                font,
                weak,
            );
            if response.hovered() {
                hovered = Some(i);
            }
            if response.clicked() {
                clicked = Some(i);
            }
        }
    });
    (hovered, clicked)
}

fn percent(size: u64, total: u64) -> String {
    let share = 100. * size as f64 / total.max(1) as f64;
    if share < 1. && size > 0 {
        "<1 %".into()
    } else {
        format!("{share:.0} %")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_skip_links_and_count_hard_links_once() {
        let root = std::env::temp_dir().join(format!("iksplorer-usage-{}", std::process::id()));
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/one"), [0; 100]).unwrap();
        fs::write(root.join("a/b/two"), [0; 50]).unwrap();
        fs::hard_link(root.join("a/one"), root.join("a/b/same")).unwrap();
        std::os::unix::fs::symlink(root.join("a"), root.join("a/b/loop")).unwrap();
        let dev = fs::metadata(&root).unwrap().dev();
        let mut unreadable = false;
        let size = size(
            &root.join("a"),
            dev,
            &mut HashSet::new(),
            &AtomicBool::new(false),
            &mut unreadable,
        );
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(size, 150);
        assert!(!unreadable);
    }

    #[test]
    fn small_entries_fold_into_other() {
        let item = |n: u64| Item {
            name: n.to_string(),
            path: PathBuf::from(n.to_string()),
            directory: false,
            size: n,
        };
        let eight: Vec<Item> = (1..=8).rev().map(item).collect();
        assert_eq!(slices(&eight, false).len(), 8);
        let ten: Vec<Item> = (1..=10).rev().map(item).collect();
        let folded = slices(&ten, false);
        assert_eq!(folded.len(), SLICES + 1);
        assert_eq!(folded[SLICES].size, 3 + 2 + 1);
        assert_eq!(folded[SLICES].label, "3 others");
    }
}
