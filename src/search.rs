//! Searching a folder and everything below it for names that contain a text,
//! in the background.

use crate::filesystem::{self, Entry};
use eframe::egui;
use std::{
    collections::VecDeque,
    fs,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// At most this many results; the search stops there.
pub const LIMIT: usize = 5000;

enum Msg {
    Found(Vec<Entry>),
    Done,
}

/// A running or finished search. Dropping it stops the search.
pub struct Search {
    pub dir: PathBuf,
    pub query: String,
    pub hidden: bool,
    /// Shallowest first: the folder's own entries, then their subfolders' and
    /// so on.
    pub results: Vec<Entry>,
    pub done: bool,
    rx: mpsc::Receiver<Msg>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Search {
    /// Starts looking for files and folders below `dir` whose names contain
    /// `query`, ignoring case. Hidden entries (and what is in hidden folders)
    /// only when `hidden` is set. It doesn't follow symbolic links or go into
    /// other file systems (mounted drives, /proc).
    pub fn start(ctx: &egui::Context, dir: PathBuf, query: String, hidden: bool) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (ctx, root, needle, stop) = (
            ctx.clone(),
            dir.clone(),
            query.to_lowercase(),
            cancel.clone(),
        );
        thread::spawn(move || {
            let send = |msg| {
                let sent = tx.send(msg).is_ok();
                ctx.request_repaint();
                sent
            };
            let dev = fs::metadata(&root).map(|m| m.dev()).ok();
            let mut queue = VecDeque::from([root]);
            let mut batch = Vec::new();
            let mut found = 0;
            let mut last_sent = Instant::now();
            'walk: while let Some(dir) = queue.pop_front() {
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                for item in entries.flatten() {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let name = item.file_name().to_string_lossy().into_owned();
                    if !hidden && name.starts_with('.') {
                        continue;
                    }
                    // Doesn't follow symbolic links.
                    if let Ok(meta) = item.metadata()
                        && meta.is_dir()
                        && Some(meta.dev()) == dev
                    {
                        queue.push_back(item.path());
                    }
                    if name.to_lowercase().contains(&needle) {
                        batch.push(filesystem::entry(item.path(), name));
                        found += 1;
                        if found == LIMIT {
                            break 'walk;
                        }
                    }
                    // A few updates a second, not one per result.
                    if !batch.is_empty() && last_sent.elapsed() > Duration::from_millis(100) {
                        if !send(Msg::Found(std::mem::take(&mut batch))) {
                            return;
                        }
                        last_sent = Instant::now();
                    }
                }
            }
            if !batch.is_empty() {
                send(Msg::Found(batch));
            }
            send(Msg::Done);
        });
        Self {
            dir,
            query,
            hidden,
            results: Vec::new(),
            done: false,
            rx,
            cancel,
        }
    }

    pub fn receive(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Found(entries) => self.results.extend(entries),
                Msg::Done => self.done = true,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_names_below_the_folder_ignoring_case() {
        let root = std::env::temp_dir().join(format!("iksplorer-search-{}", std::process::id()));
        fs::create_dir_all(root.join("Reports/old")).unwrap();
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::write(root.join("report.txt"), "").unwrap();
        fs::write(root.join("Reports/old/REPORT-2025.pdf"), "").unwrap();
        fs::write(root.join(".hidden/report.md"), "").unwrap();
        fs::write(root.join("notes.txt"), "").unwrap();
        std::os::unix::fs::symlink(&root, root.join("Reports/loop")).unwrap();

        let ctx = egui::Context::default();
        let names = |hidden| {
            let mut search = Search::start(&ctx, root.clone(), "rePort".into(), hidden);
            while !search.done {
                thread::sleep(Duration::from_millis(5));
                search.receive();
            }
            let mut names: Vec<_> = search.results.iter().map(|e| e.name.clone()).collect();
            names.sort();
            names
        };
        let visible = names(false);
        let all = names(true);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(visible, ["REPORT-2025.pdf", "Reports", "report.txt"]);
        assert_eq!(
            all,
            ["REPORT-2025.pdf", "Reports", "report.md", "report.txt"]
        );
    }
}
