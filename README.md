# iksplorer

A native Linux file explorer written in Rust with egui/eframe.

## Run

```sh
cargo run --release
```

Requires a recent stable Rust toolchain, a Linux graphical session (X11 or Wayland), and OpenGL support. No GTK development packages are needed. `xdg-open` opens files with their default applications.

- Resizable left pane: Home and Downloads favorites followed by mounted devices.
- Downloads honors `XDG_DOWNLOAD_DIR` in the user's XDG configuration.
- Right pane: Name, Size, Type, Last modified; folders first, then files, alphabetically within each group. Files show an icon for their kind, from the extension: text, document, PDF, spreadsheet, presentation, image, video, audio, archive, code or other.
- Single-click a folder to navigate; the sidebar expands its ancestors and lists its subdirectories. Click a sidebar icon to expand or collapse that folder without navigating; expanded folders show an open folder icon.
- Double-click a file to open it. Back, Forward and Up navigate directories.
- Ctrl+L focuses the location bar; Enter opens an absolute path, relative path or `~/` path.
- The toolbar has icon buttons: Back, Forward, Up and Refresh; **New folder** (Ctrl+Shift+N), which asks for a name and creates it in the current folder; and **Open terminal**, which starts `$TERMINAL` if set, otherwise the system default (`xdg-terminal-exec`, `x-terminal-emulator`) or the first common terminal found, in that folder.
- Ctrl+H or the eye button toggles hidden files; F5 refreshes directory listings and mounted devices.
- The pie-chart button opens **Disk usage**: a pie chart of how much space each entry of the current folder takes up, hidden ones included, with a legend of sizes and shares. Entries past the seven largest are grouped as "others". It scans in the background, follows you to other folders, and clicking a folder slice or legend row opens that folder. Other file systems (mounted drives) and symbolic links are not counted, and hard-linked files count once.
- The window position and size, the left pane width and the file list's column widths (the same for every folder) are saved in `~/.local/share/iksplorer/app.ron` when iksplorer closes, and every 30 seconds. Wayland does not let applications place their windows, so there only the size is restored.
- Light and dark themes: the sun, moon and monitor buttons pick light, dark or the system's theme (the default). The UI uses the desktop's sans-serif font (from `fc-match`) when there is one; sizes and dates in the file list are right-aligned.
- Directory reads run in background threads. Unreadable locations show an error; missing Downloads folders are not created automatically.

Devices are mounted filesystems exposed by `/proc/self/mountinfo`, including user mounts and common network mounts. Mounting/ejecting unmounted volumes and file modifications other than creating folders are not implemented. Listings refresh on F5; there is no filesystem watcher.

## Download and install

Prebuilt Linux binaries (x86_64, glibc 2.35 / Ubuntu 22.04 or newer) are
attached to each [release](https://github.com/matz0r/iksplorer/releases).

Unpack `iksplorer-<version>-linux-x86_64.tar.gz` and start `iksplorer`. Click
**Install for this user** in the **Settings** menu (the sliders button) to copy it to `~/.local/bin/iksplorer` and add it to
your application menu with its icon (it refreshes the user icon cache, so the
menu and taskbar find the icon); it also shows up under "Open with" for folders. The
Settings menu also shows the running version. No
administrator password is needed. The installed copy opens at the same folder
and the downloaded one closes. You can then delete the download.

The install entry appears when this binary is not installed, when it is newer, or
when it is a different build of the same version. It stays hidden when the
same build or a newer version is already installed. `iksplorer --install` does
the same from the command line.

`iksplorer [folder]` starts in that folder instead of your home folder.

### Updates

The installed copy has **Check for updates once a day** in the **Settings**
menu, off by default. Turn it on and it checks GitHub for a newer release right
away; after that it checks when iksplorer starts, at most once every 24 hours.
If there is a newer version, **Update to x.y.z** appears in the toolbar: it
downloads that release, installs it and reopens at the same folder. Nothing is
downloaded or installed without that click, and with the setting off no update
check is made. `iksplorer --update` updates from the command line in any case.

## Release

Bump `version` in `Cargo.toml`, commit, then push a tag `v<version>`. The
Release workflow builds `iksplorer-<version>-linux-x86_64.tar.gz` and attaches
it to a GitHub release, which the updater then finds. A tag that doesn't match
the `Cargo.toml` version fails the workflow. You can also start it from the
Actions tab ("Run workflow") with a tag, which creates the tag on that branch;
without a tag it only builds the package as a workflow artifact.

## Icon

`assets/icon.svg` is the application menu icon; `assets/icon.png` is the same
icon as the window icon, at 128 px: on X11 a 256 px icon is too big to be set,
and the window then has none in the taskbar. After changing the SVG,
regenerate the PNG:

```sh
ffmpeg -i assets/icon.svg -vf scale=128:128 -pix_fmt rgba -y assets/icon.png
```

## Check

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo test -- --ignored   # downloads the latest release, installs nothing
```
