//! The Rename dialog, for local items and items on SMB shares. The rename
//! itself runs in the background and never replaces an existing name.

use crate::{Answer, Selection, fileops, network};
use eframe::egui;
use std::{path::PathBuf, sync::mpsc, thread};

pub fn menu_item(ui: &mut egui::Ui) -> egui::Response {
    crate::menu_item(ui, crate::style::RENAME, "Rename…", "F2")
}

/// Resolve F2 against the displayed list, ignoring stale or multiple selections.
pub fn shortcut(ctx: &egui::Context, selected: &Selection, paths: &[PathBuf]) -> Option<usize> {
    let [path] = selected.paths() else {
        return None;
    };
    if ctx.egui_wants_keyboard_input() {
        return None;
    }
    let pressed = ctx.input(|input| {
        input.events.iter().any(|event| {
            matches!(
                event,
                egui::Event::Key {
                    key: egui::Key::F2,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                    ..
                }
            )
        })
    });
    if !pressed {
        return None;
    }
    paths.iter().position(|item| item == path)
}

#[derive(Clone)]
pub enum RenameTarget {
    Local { path: PathBuf, directory: bool },
    Smb(network::RenameEntry),
}

impl RenameTarget {
    fn is_directory(&self) -> bool {
        match self {
            Self::Local { directory, .. } => *directory,
            Self::Smb(entry) => entry.directory,
        }
    }
}

pub struct RenameDialog {
    pub target: RenameTarget,
    original: String,
    pub name: String,
    pub focus: bool,
    pub error: Option<String>,
    pending: Option<mpsc::Receiver<Result<(), String>>>,
}

impl RenameDialog {
    pub fn new(target: RenameTarget) -> Self {
        let original = match &target {
            RenameTarget::Local { path, .. } => {
                path.file_name().unwrap_or_default().to_string_lossy()
            }
            RenameTarget::Smb(entry) => String::from_utf8_lossy(&entry.name),
        }
        .into_owned();
        Self {
            target,
            name: original.clone(),
            original,
            focus: true,
            error: None,
            pending: None,
        }
    }

    fn submit(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let target = self.target.clone();
        let name = self.name.clone();
        thread::spawn(move || {
            let result = match target {
                RenameTarget::Local { path, .. } => fileops::rename(&path, &name),
                RenameTarget::Smb(entry) => entry.rename(&name),
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.pending = Some(rx);
        self.error = None;
    }

    /// The result of a finished rename, if one was running.
    pub fn poll(&mut self) -> Option<Result<(), String>> {
        let result = match self.pending.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err("The rename was interrupted.".into()),
        };
        self.pending = None;
        Some(result)
    }

    /// Shows the dialog; false once it is closed.
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        let busy = self.pending.is_some();
        let modal = egui::Modal::new(egui::Id::unique("rename-entry")).show(ctx, |ui| {
            ui.heading("Rename");
            let mut field = ui
                .add_enabled_ui(!busy, |ui| {
                    egui::TextEdit::singleline(&mut self.name)
                        .hint_text("New name")
                        .desired_width(300.)
                        .show(ui)
                })
                .inner;
            if std::mem::take(&mut self.focus) {
                field.response.request_focus();
                let selection = if self.target.is_directory() {
                    self.name.as_str()
                } else {
                    fileops::split_extension(&self.name).0
                };
                field
                    .state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(selection.chars().count()),
                    )));
                field.state.store(ctx, field.response.id);
            }
            if field.response.changed() {
                self.error = None;
            }
            if let Some(error) = &self.error {
                ui.add(
                    egui::Label::new(egui::RichText::new(error).color(ui.visuals().error_fg_color))
                        .wrap(),
                );
            }
            let pressed_enter = field.response.lost_focus()
                && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let can_rename = !busy && !self.name.is_empty() && self.name != self.original;
            let mut answer = Answer::None;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(can_rename, egui::Button::new("Rename"))
                    .clicked()
                    || (can_rename && pressed_enter)
                {
                    answer = Answer::Confirm;
                }
                if ui.add_enabled(!busy, egui::Button::new("Cancel")).clicked() {
                    answer = Answer::Cancel;
                }
                if busy {
                    ui.spinner();
                }
            });
            answer
        });
        if !busy && (modal.should_close() || modal.inner == Answer::Cancel) {
            return false;
        }
        if modal.inner == Answer::Confirm {
            self.submit(ctx);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f2_targets_one_listed_file_or_folder() {
        let ctx = egui::Context::default();
        let paths = [PathBuf::from("folder"), PathBuf::from("file.txt")];
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::F2,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |_| {
            let target = |selection| shortcut(&ctx, &selection, &paths);
            for (index, path) in paths.iter().enumerate() {
                assert_eq!(target(Selection::only(path.clone())), Some(index));
            }
            assert_eq!(target(Selection::default()), None);
            assert_eq!(target(Selection::of(paths.to_vec())), None);
            assert_eq!(target(Selection::only("missing".into())), None);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn rename_dialog_selects_the_stem_for_files_and_the_full_name_for_folders() {
        for (original, directory, expected) in [
            ("résumé.txt", false, "new name.txt"),
            ("backup.tar.gz", false, "new name.tar.gz"),
            (".profile", false, "new name"),
            ("README", false, "new name"),
            ("folder.old", true, "new name"),
        ] {
            let ctx = egui::Context::default();
            let mut dialog = RenameDialog::new(RenameTarget::Local {
                path: original.into(),
                directory,
            });
            for events in [vec![], vec![egui::Event::Text("new name".into())]] {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |_| {
                        assert!(dialog.show(&ctx));
                    },
                );
                output.textures_delta.clear();
            }
            assert_eq!(dialog.name, expected);
        }
    }
}
