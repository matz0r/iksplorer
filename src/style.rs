//! Look of the app: light and dark colors with strong contrast, the system's
//! regular-weight UI font, and the SVG toolbar icons (the style of leoview's).

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Rect, Stroke, Theme, Ui,
    Vec2, vec2,
};
use std::sync::Arc;

// Toolbar icons: white line drawings, tinted when painted.
pub const BACK: egui::ImageSource = egui::include_image!("../assets/icons/back.svg");
pub const FORWARD: egui::ImageSource = egui::include_image!("../assets/icons/forward.svg");
pub const UP: egui::ImageSource = egui::include_image!("../assets/icons/up.svg");
pub const REFRESH: egui::ImageSource = egui::include_image!("../assets/icons/refresh.svg");
pub const ADD_SHARE: egui::ImageSource = egui::include_image!("../assets/icons/add-share.svg");
pub const NEW_FOLDER: egui::ImageSource = egui::include_image!("../assets/icons/new-folder.svg");
pub const NEW_FILE: egui::ImageSource = egui::include_image!("../assets/icons/new-file.svg");
pub const TERMINAL: egui::ImageSource = egui::include_image!("../assets/icons/terminal.svg");
pub const HIDDEN: egui::ImageSource = egui::include_image!("../assets/icons/hidden.svg");
pub const SEARCH: egui::ImageSource = egui::include_image!("../assets/icons/search.svg");
pub const PROPERTIES: egui::ImageSource = egui::include_image!("../assets/icons/properties.svg");
pub const RUN: egui::ImageSource = egui::include_image!("../assets/icons/run.svg");
pub const OPEN: egui::ImageSource = egui::include_image!("../assets/icons/open.svg");
pub const COPY: egui::ImageSource = egui::include_image!("../assets/icons/copy.svg");
pub const CUT: egui::ImageSource = egui::include_image!("../assets/icons/cut.svg");
pub const PASTE: egui::ImageSource = egui::include_image!("../assets/icons/paste.svg");
pub const EXTRACT: egui::ImageSource = egui::include_image!("../assets/icons/extract.svg");
pub const ZIP: egui::ImageSource = egui::include_image!("../assets/icons/zip.svg");
pub const RENAME: egui::ImageSource = egui::include_image!("../assets/icons/rename.svg");
pub const DELETE: egui::ImageSource = egui::include_image!("../assets/icons/delete.svg");
pub const FAVORITE: egui::ImageSource = egui::include_image!("../assets/icons/favorite.svg");
pub const UNFAVORITE: egui::ImageSource = egui::include_image!("../assets/icons/unfavorite.svg");
pub const PIE_CHART: egui::ImageSource = egui::include_image!("../assets/icons/pie-chart.svg");
pub const SETTINGS: egui::ImageSource = egui::include_image!("../assets/icons/settings.svg");
pub const INSTALL: egui::ImageSource = egui::include_image!("../assets/icons/install.svg");
pub const UPDATE: egui::ImageSource = egui::include_image!("../assets/icons/update.svg");
const THEME_SYSTEM: egui::ImageSource = egui::include_image!("../assets/icons/theme-system.svg");
const THEME_DARK: egui::ImageSource = egui::include_image!("../assets/icons/theme-dark.svg");
const THEME_LIGHT: egui::ImageSource = egui::include_image!("../assets/icons/theme-light.svg");

const ICON_BUTTON: Vec2 = vec2(32., 28.);
const ICON: f32 = 18.;

pub fn setup(ctx: &egui::Context) {
    egui_extras::install_image_loaders(ctx);
    if let Some(fonts) = system_fonts() {
        ctx.set_fonts(fonts);
    }
    ctx.all_styles_mut(|style| {
        use egui::{FontId, TextStyle};
        style
            .text_styles
            .insert(TextStyle::Body, FontId::proportional(14.));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(14.));
        // Only used for window titles: kept small, for a slim title bar.
        style
            .text_styles
            .insert(TextStyle::Heading, FontId::proportional(16.));
        style
            .text_styles
            .insert(TextStyle::Small, FontId::proportional(11.));
        let spacing = &mut style.spacing;
        spacing.item_spacing = vec2(6., 6.);
        spacing.button_padding = vec2(10., 4.);
        spacing.interact_size.y = 28.;
        // The title bar is the title plus this margin above and below it.
        spacing.window_margin = egui::Margin::symmetric(16, 10);
        spacing.menu_margin = egui::Margin::same(10);
    });
    ctx.style_mut_of(Theme::Dark, |style| dark(&mut style.visuals));
    ctx.style_mut_of(Theme::Light, |style| light(&mut style.visuals));
}

/// Colors of both themes, apart from their base colors.
struct Palette {
    panel: Color32,
    window: Color32,
    field: Color32,
    stripe: Color32,
    border: Color32,
    text: Color32,
    weak: Color32,
    strong: Color32,
    button: Color32,
    hovered: Color32,
    pressed: Color32,
    selection: Color32,
    selected_text: Color32,
}

fn apply(v: &mut egui::Visuals, p: Palette) {
    v.panel_fill = p.panel;
    v.window_fill = p.window;
    v.window_stroke = Stroke::new(1., p.border);
    v.extreme_bg_color = p.field;
    v.faint_bg_color = p.stripe;
    v.weak_text_color = Some(p.weak);
    v.selection.bg_fill = p.selection;
    v.selection.stroke = Stroke::new(1., p.selected_text);
    v.text_cursor.stroke.color = p.strong;
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.panel;
    w.noninteractive.weak_bg_fill = p.panel;
    w.noninteractive.bg_stroke = Stroke::new(1., p.border);
    w.noninteractive.fg_stroke = Stroke::new(1., p.text);
    for (state, fill) in [
        (&mut w.inactive, p.button),
        (&mut w.hovered, p.hovered),
        (&mut w.active, p.pressed),
        (&mut w.open, p.hovered),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::NONE;
        state.fg_stroke = Stroke::new(1.5, p.text);
        state.corner_radius = CornerRadius::same(6);
        state.expansion = 0.;
    }
    w.hovered.fg_stroke.color = p.strong;
    w.active.fg_stroke.color = p.strong;
    w.noninteractive.corner_radius = CornerRadius::same(6);
}

fn dark(v: &mut egui::Visuals) {
    apply(
        v,
        Palette {
            panel: Color32::from_rgb(0x1c, 0x1d, 0x21),
            window: Color32::from_rgb(0x26, 0x28, 0x2d),
            field: Color32::from_rgb(0x12, 0x13, 0x16),
            stripe: Color32::from_rgb(0x23, 0x25, 0x2a),
            border: Color32::from_rgb(0x38, 0x3b, 0x42),
            text: Color32::from_rgb(0xe8, 0xea, 0xed),
            weak: Color32::from_rgb(0xa9, 0xad, 0xb5),
            strong: Color32::WHITE,
            button: Color32::from_rgb(0x2b, 0x2d, 0x33),
            hovered: Color32::from_rgb(0x36, 0x39, 0x41),
            pressed: Color32::from_rgb(0x43, 0x47, 0x50),
            selection: Color32::from_rgb(0x2b, 0x62, 0xc4),
            selected_text: Color32::WHITE,
        },
    );
    v.error_fg_color = Color32::from_rgb(0xff, 0x7b, 0x72);
    v.warn_fg_color = Color32::from_rgb(0xf0, 0xb4, 0x4c);
}

fn light(v: &mut egui::Visuals) {
    apply(
        v,
        Palette {
            panel: Color32::from_rgb(0xfa, 0xfa, 0xfb),
            window: Color32::WHITE,
            field: Color32::from_rgb(0xed, 0xef, 0xf2),
            stripe: Color32::from_rgb(0xf0, 0xf1, 0xf4),
            border: Color32::from_rgb(0xd5, 0xd8, 0xde),
            text: Color32::from_rgb(0x1a, 0x1b, 0x1f),
            weak: Color32::from_rgb(0x5a, 0x5e, 0x66),
            strong: Color32::BLACK,
            button: Color32::from_rgb(0xec, 0xed, 0xf0),
            hovered: Color32::from_rgb(0xe0, 0xe3, 0xe8),
            pressed: Color32::from_rgb(0xd2, 0xd6, 0xdd),
            selection: Color32::from_rgb(0xcc, 0xde, 0xfa),
            selected_text: Color32::from_rgb(0x0a, 0x2f, 0x6e),
        },
    );
    v.error_fg_color = Color32::from_rgb(0xc0, 0x23, 0x1e);
    v.warn_fg_color = Color32::from_rgb(0x9a, 0x5b, 0x00);
}

/// The desktop's sans-serif font in front of egui's thin built-in one, for
/// sharper text. `None` if fontconfig has none egui can read.
fn system_fonts() -> Option<FontDefinitions> {
    let bytes = font_file("sans-serif", None)?;
    let mut fonts = FontDefinitions::default();
    add_font(&mut fonts, FontFamily::Proportional, "system", bytes);
    Some(fonts)
}

fn add_font(fonts: &mut FontDefinitions, family: FontFamily, name: &str, bytes: Vec<u8>) {
    fonts
        .font_data
        .insert(name.into(), Arc::new(FontData::from_owned(bytes)));
    fonts
        .families
        .entry(family)
        .or_default()
        .insert(0, name.into());
}

/// The regular font fontconfig picks for `pattern`, if egui can read it.
/// With `family`, only a font of that family: fontconfig always returns some
/// font, a fallback if the family is not installed.
fn font_file(pattern: &str, family: Option<&str>) -> Option<Vec<u8>> {
    let output = std::process::Command::new("fc-match")
        .args([
            "-f",
            "%{family}\n%{file}",
            &format!("{pattern}:style=Regular"),
        ])
        .output()
        .ok()?;
    let output = String::from_utf8(output.stdout).ok()?;
    let (families, path) = output.split_once('\n')?;
    if family.is_some_and(|f| !families.split(',').any(|name| name == f)) {
        return None;
    }
    let lower = path.to_lowercase();
    if !(lower.ends_with(".ttf") || lower.ends_with(".otf")) {
        return None;
    }
    std::fs::read(path).ok()
}

/// Draws `icon` at `size` points, centered in `rect`, in `color`.
fn paint_icon(ui: &Ui, rect: Rect, icon: egui::ImageSource, size: f32, color: Color32) {
    egui::Image::new(icon)
        .tint(color)
        .paint_at(ui, Rect::from_center_size(rect.center(), Vec2::splat(size)));
}

/// A toolbar button showing an SVG `icon`, in the button's text color.
/// A search field: a text field with a magnifier in front of the text and,
/// once something is typed, an x at the end that clears it.
pub fn search_field(ui: &mut Ui, text: &mut String, width: f32) -> egui::Response {
    // The right margin always leaves room for the x, so the text doesn't
    // shift when it appears.
    let mut response = ui.add(
        egui::TextEdit::singleline(text)
            .hint_text("Search")
            .desired_width(width)
            .margin(egui::Margin {
                left: 28,
                right: 26,
                top: 6,
                bottom: 6,
            }),
    );
    let rect = response.rect;
    let icon = Rect::from_center_size(
        egui::pos2(rect.left() + 15., rect.center().y),
        Vec2::splat(ICON),
    );
    paint_icon(ui, icon, SEARCH, 14., ui.visuals().weak_text_color());
    if !text.is_empty() {
        let area = Rect::from_center_size(
            egui::pos2(rect.right() - 14., rect.center().y),
            Vec2::splat(20.),
        );
        let clear = ui
            .interact(area, response.id.with("clear"), egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Clear the search");
        let color = if clear.hovered() {
            ui.painter()
                .circle_filled(area.center(), 9., ui.visuals().widgets.hovered.bg_fill);
            ui.visuals().strong_text_color()
        } else {
            ui.visuals().weak_text_color()
        };
        let (c, r) = (area.center(), 4.);
        let stroke = egui::Stroke::new(1.6, color);
        ui.painter()
            .line_segment([c + Vec2::new(-r, -r), c + Vec2::new(r, r)], stroke);
        ui.painter()
            .line_segment([c + Vec2::new(-r, r), c + Vec2::new(r, -r)], stroke);
        if clear.clicked() {
            text.clear();
            response.mark_changed();
        }
    }
    response
}

fn icon_color(ui: &Ui, icon: &egui::ImageSource, default: Color32) -> Color32 {
    if icon.uri() == NEW_FOLDER.uri() || icon.uri() == NEW_FILE.uri() {
        if ui.visuals().dark_mode {
            Color32::from_rgb(157, 214, 176)
        } else {
            Color32::from_rgb(48, 119, 77)
        }
    } else {
        default
    }
}

pub fn icon_button(
    ui: &mut Ui,
    icon: egui::ImageSource,
    enabled: bool,
    tooltip: &str,
) -> egui::Response {
    let response = ui.add_enabled(enabled, egui::Button::new("").min_size(ICON_BUTTON));
    let color = icon_color(ui, &icon, ui.style().interact(&response).fg_stroke.color);
    let color = if enabled {
        color
    } else {
        color.gamma_multiply(ui.visuals().disabled_alpha)
    };
    paint_icon(ui, response.rect, icon, ICON, color);
    response.on_hover_text(tooltip)
}

/// An icon button that stays highlighted while `on`.
pub fn toggle_button(
    ui: &mut Ui,
    icon: egui::ImageSource,
    on: bool,
    tooltip: &str,
) -> egui::Response {
    let response = ui.add(egui::Button::selectable(on, "").min_size(ICON_BUTTON));
    let color = if on {
        ui.visuals().selection.stroke.color
    } else {
        ui.style()
            .interact_selectable(&response, false)
            .fg_stroke
            .color
    };
    paint_icon(ui, response.rect, icon, ICON, color);
    response.on_hover_text(tooltip)
}

pub fn menu_style(style: &mut egui::Style) {
    egui::containers::menu::menu_style(style);
    // Move five points on each side inside the highlight, keeping the menu
    // width and the positions of icons and shortcuts unchanged.
    style.spacing.menu_margin = egui::Margin::symmetric(5, 10);
    style.spacing.button_padding.x += 5.;
}

pub fn context_menu(response: &egui::Response, contents: impl FnOnce(&mut Ui)) {
    egui::Popup::context_menu(response)
        .style(menu_style)
        .show(contents);
}

/// An icon with a label, e.g. for menu entries.
pub fn icon_and_text(
    ui: &Ui,
    icon: egui::ImageSource<'static>,
    text: &str,
) -> egui::Button<'static> {
    let color = icon_color(ui, &icon, ui.visuals().text_color());
    let image = egui::Image::new(icon)
        .tint(color)
        .fit_to_exact_size(Vec2::splat(16.));
    egui::Button::image_and_text(image, text.to_owned())
}

/// Follow the system theme, or pick dark or light. Laid out right to left,
/// so on screen the order is System, Dark, Light.
pub fn theme_buttons(ui: &mut Ui) {
    use egui::ThemePreference;
    let mut preference = ui.options(|o| o.theme_preference);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 2.;
        for (choice, icon, tip) in [
            (ThemePreference::Light, THEME_LIGHT, "Light theme"),
            (ThemePreference::Dark, THEME_DARK, "Dark theme"),
            (
                ThemePreference::System,
                THEME_SYSTEM,
                "Follow the system theme",
            ),
        ] {
            if toggle_button(ui, icon, preference == choice, tip).clicked() {
                preference = choice;
            }
        }
    });
    ui.ctx().set_theme(preference);
}
