//! The selected entries of the file list: one by a click, more with
//! Ctrl+click (add or remove one) and Shift+click (everything from the last
//! clicked entry to this one).

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    /// In the order they were selected.
    paths: Vec<PathBuf>,
    /// The last entry clicked: where a Shift+click range starts.
    anchor: Option<PathBuf>,
}

impl Selection {
    /// Just `path`.
    pub fn only(path: PathBuf) -> Self {
        Self {
            paths: vec![path.clone()],
            anchor: Some(path),
        }
    }

    /// All of `paths`, as after pasting them; a range starts at the first.
    pub fn of(paths: Vec<PathBuf>) -> Self {
        Self {
            anchor: paths.first().cloned(),
            paths,
        }
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.paths.iter().any(|p| p == path)
    }

    /// Ctrl+click: selects `path`, or unselects it if it was selected.
    pub fn toggle(&mut self, path: &Path) {
        if self.contains(path) {
            self.paths.retain(|p| p != path);
        } else {
            self.paths.push(path.to_path_buf());
        }
        self.anchor = Some(path.to_path_buf());
    }

    /// Shift+click: selects the entries of `list` from the anchor to `path`,
    /// both included, instead of what was selected. Without an anchor in
    /// `list`, just `path`. The anchor stays, so the range can be changed.
    pub fn extend_to(&mut self, list: &[PathBuf], path: &Path) {
        let end = list.iter().position(|p| p == path);
        let start = self
            .anchor
            .as_ref()
            .and_then(|a| list.iter().position(|p| p == a));
        match (start, end) {
            (Some(start), Some(end)) => {
                let range = start.min(end)..=start.max(end);
                self.paths = list[range].to_vec();
            }
            _ => *self = Self::only(path.to_path_buf()),
        }
    }

    /// Unselects `paths`, as after moving them to the trash.
    pub fn remove(&mut self, paths: &[PathBuf]) {
        self.paths.retain(|p| !paths.contains(p));
        if self.anchor.as_ref().is_some_and(|a| paths.contains(a)) {
            self.anchor = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Vec<PathBuf> {
        ["/a", "/b", "/c", "/d", "/e"].map(PathBuf::from).to_vec()
    }

    #[test]
    fn ctrl_click_adds_and_removes() {
        let mut selection = Selection::only("/b".into());
        selection.toggle(Path::new("/d"));
        assert_eq!(selection.paths(), [PathBuf::from("/b"), "/d".into()]);
        selection.toggle(Path::new("/b"));
        assert_eq!(selection.paths(), [PathBuf::from("/d")]);
        assert!(!selection.contains(Path::new("/b")));
    }

    #[test]
    fn shift_click_selects_a_range_from_the_last_click() {
        let mut selection = Selection::only("/b".into());
        selection.extend_to(&list(), Path::new("/d"));
        assert_eq!(selection.len(), 3);
        // Backwards from the same anchor replaces the range.
        selection.extend_to(&list(), Path::new("/a"));
        assert_eq!(selection.paths(), [PathBuf::from("/a"), "/b".into()]);
        // Ctrl+click moves the anchor.
        selection.toggle(Path::new("/e"));
        selection.extend_to(&list(), Path::new("/c"));
        assert_eq!(
            selection.paths(),
            [PathBuf::from("/c"), "/d".into(), "/e".into()]
        );
        // Without an anchor: just the clicked one.
        let mut selection = Selection::default();
        selection.extend_to(&list(), Path::new("/c"));
        assert_eq!(selection, Selection::only("/c".into()));
    }

    #[test]
    fn removing_drops_paths_and_anchor() {
        let mut selection = Selection::of(list());
        selection.remove(&["/a".into(), "/c".into()]);
        assert_eq!(
            selection.paths(),
            [PathBuf::from("/b"), "/d".into(), "/e".into()]
        );
        assert_eq!(selection.anchor, None);
    }
}
