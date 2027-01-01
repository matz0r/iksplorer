# Repository instructions

iksplorer is a two-pane Linux file explorer in Rust (edition 2024) on egui/eframe 0.37 (glow, X11 + Wayland, no GTK). `README.md` is a short overview for end users. Keep its description, feature list, and images accurate when user-facing behavior changes.

## Building

- After each job, run the checks appropriate to the change, then run
  `cargo build` from the project root and launch `./target/debug/iksplorer`
  once the build succeeds. On Windows, use the corresponding `.exe`.
- If Cargo or the native compiler is missing from PATH and the local toolchain
  exists, run `. ./target/dev-tools/env` from the project root in the build
  shell before running Cargo.
- Build a release only when the user explicitly requests one. For a requested
  local native release, run `./build-local.sh` from the project root and launch
  `./target/release/iksplorer` unless the user asks otherwise.
- The release script requires a POSIX shell and the native Rust toolchain.
  It builds with `--locked` and removes its private temporary build directory
  on success, failure, or a handled interruption. It does not run tests.
- Keep the space-saving `[profile.dev]` settings (`debug = 0`,
  `incremental = false`); tests inherit these defaults. If debug symbols are
  needed temporarily, use `CARGO_PROFILE_DEV_DEBUG=2 cargo build`.

## Disk usage

- Cargo shares intermediate artifacts in `../.cargo-build/` via
  `.cargo/config.toml` (`build.build-dir`). Keep executables in each project's
  own `target/debug/`. Leave project-specific optimization settings intact.
- Preserve the shared cache, local debug outputs, and any `target/dev-tools/`
  between jobs. Avoid routine `cargo clean` because it can affect all five
  projects. Check disk usage with `du -sh ../.cargo-build target`.
- The release script overrides `CARGO_BUILD_BUILD_DIR` so its temporary
  intermediates are cleaned up independently of the shared cache.
- Remove only verified disposable artifacts while no build is using them.
  Preserve needed binaries and packages.
- SIGKILL or power loss can leave `target/local-build.*` directories. Remove
  these only after verifying no build is using them.
- Preserve source files, assets, lockfiles, installed applications, and unrelated
  user changes. Do not clear the global Cargo cache as routine project cleanup.

## Checks and tests

CI (`.github/workflows/ci.yml`) runs exactly these, so run them before committing:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

- Single test: `cargo test <name_substring>` (e.g. `cargo test glob_match`), or `cargo test config::` for one module.
- `cargo test -- --ignored` runs tests that depend on the outside world: `update::downloads_latest_release` (downloads the latest GitHub release, installs nothing) and `mime::system_database` (needs `/usr/share/mime`).
- Run the app: `cargo run [-- <folder>]`. CLI flags: `--version`, `--install`, `--update`.

## Architecture

Everything is in a single binary crate. `src/main.rs` (about 2400 lines) holds the `Explorer` app state, the `eframe::App::ui` frame loop, the main windows (Properties, icon picker, New folder, New file, Zip, Disk usage, errors), the toolbar, the sidebar, and the file table. Each other module covers one area. Most are free of UI; `network` draws its sidebar sections, dialogs, and the SMB host pane, `transfers` draws the File transfers window, and `rename` is the Rename dialog:

- `filesystem`: directory listing (`Entry`), parsing devices from `/proc/self/mountinfo` text (EFI system mounts are hidden), XDG dirs, size labels.
- `tree`: drawing sidebar rows and folder icons (`FolderIcon`), also used in the file list.
- `mime`: type names from the shared MIME database (globs2 plus XML).
- `icons`: the freedesktop icon theme index, loaded once in the background.
- `fileops`: copy/move/extract, run on worker threads and reporting to a `transfers::Progress`. Trash goes through `gio trash`. `rename` never replaces an existing name: it uses `renameat2(RENAME_NOREPLACE)` and falls back to hard link plus unlink, then check plus rename, on filesystems without that flag (NFS, FUSE).
- `transfers`: the File transfers window. `Transfers::start` runs a job with a `Progress` (bytes, items, current name, cancel flag) and `poll` reports finished jobs. Local copies and moves, SMB copies, and downloads for opening SMB files (`Kind::Open`) all go through it.
- `selection`: the file list selection (click, Ctrl+click, Shift+click).
- `rename`: the Rename dialog (F2) for local and SMB items, renaming in the background.
- `network`: SMB. `network.rs` is the UI side: the `Shares` state, sidebar sections, dialogs, the host pane, and the background tasks they start. Submodules:
  - `mount`: saved shares mounted with CIFS: validation and config lines, mounting with `pkexec mount.cifs` or as the user when `/etc/fstab` authorizes the share, guest shares, passwords in the desktop keyring via `secret-tool`, and the mount-status watcher and snapshots. Free of UI.
  - `hosts`: saved SMB hosts and the host pane in the right side. Share lists and renames run `smbclient`; session passwords stay in memory only.
  - `smb`: `libsmbclient.so.0`, loaded at runtime with `libloading` (optional at run time, not linked).
  - `transfer`: uploads, downloads, and SMB-to-SMB copies streamed between two sessions, all through one `copy_item` over the `Source` and `Target` traits (implemented by `Local` and `smb::Session`); and moving items to the share's `.iksplorer-trash` folder.
  - `opened`: temporary copies of opened SMB files, in `XDG_RUNTIME_DIR` when they fit easily, otherwise `~/.cache/iksplorer/smb-open`. They are removed on exit, and leftovers older than a day are removed at startup.
- `search`, `usage`: recursive name search and disk-usage scan, each a background scan type polled by the UI.
- `config`: `~/.config/iksplorer/config`, `key = value` lines. Lines it doesn't know must be kept when rewriting. It holds folder icons, favorites, update settings, and saved SMB shares and hosts (`network-share` and `network-host`, tab-separated fields). Window, theme, and column widths are stored separately in eframe's `app.ron` persistence.
- `install`, `update`: per-user install to `~/.local/bin` plus a desktop entry and icon, and updating from GitHub releases with ureq/rustls. Only the installed copy checks for updates. The installed version is read from a `.version` file and never by running the installed binary.
- `style`: themes, the system font via `fc-match`, and the SVG icons embedded with `include_image!`.
- `terminal`: picks and starts a terminal emulator.

**Concurrency pattern (used everywhere):** the UI thread never blocks on I/O. Work runs on `std::thread::spawn`, results come back over `std::sync::mpsc` channels, the worker calls `ctx.request_repaint()`, and the frame loop drains receivers with `try_recv` at the start of each frame. For example, directory listings go into `Explorer.cache` keyed by path, with `pending` blocking duplicate requests. A `generation` counter is bumped on refresh or hidden-toggle so stale results get dropped. Copies, moves and SMB transfers live in `Explorer.transfers`; archive and trash jobs live in `Explorer.jobs`. Errors from spawned programs arrive on `errors_rx`. Follow this pattern for new slow operations. There is no filesystem watcher: listings refresh on F5 and after the app's own operations. Mounts are different: a thread waits for `POLLPRI` on `/proc/self/mountinfo` and the sidebar devices update when the mount table changes.

In `network`, one-off operations (mount, unmount, keyring, trash, startup mounts) are `Shares.tasks`. Each names the shares it works on, and only those shares (or the share editor) wait for it; the rest of the network UI stays usable. Open dialogs disable the network UI. Keep anything long, such as file transfers, in `Transfers` instead.

**SMB rules:**
- Each `smb::with_session` creates its own libsmbclient context for one thread. `SMB_LOCK` covers only creating and freeing contexts; never hold it during an operation, or transfers and browsing block each other.
- Never put a password on a command line. mount.cifs reads `credentials=/proc/self/fd/0` from a pipe (`secret_input`). smbclient gets the username in an authentication file on stdin and the password in `PASSWD`, because the file parser trims leading spaces from passwords.
- Never replace an item on a share: libsmbclient's rename can overwrite a file, so renames go through `smbclient` and the trash picks unused names.
- Never run a downloaded SMB file as a program; open it with its default app.
- Tests must not read the user's config: use `Shares::new` with `hosts::Hosts::empty()`.

## Assets

- Toolbar, menu, and folder-emblem icons are SVGs in `assets/icons/`, compiled into the binary.
- `assets/icons/files/*.svg` are generated by `python3 assets/make_file_icons.py`. Edit the script, not the SVGs.
- `assets/icon.png` must stay 128 px. On X11 a 256 px icon can't be set as the window icon. After editing `assets/icon.svg`, regenerate it with `ffmpeg -i assets/icon.svg -vf scale=128:128 -pix_fmt rgba -y assets/icon.png`.

## Releases

Bump `version` in `Cargo.toml`, commit, and push tag `v<version>`. The release workflow fails if the tag and `Cargo.toml` version differ, because the updater compares the two. It builds on Ubuntu 22.04 to keep glibc compatibility at 2.35.
