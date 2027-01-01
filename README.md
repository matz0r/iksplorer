# iksplorer

A native Linux file explorer written in Rust with egui/eframe.

## Run

```sh
cargo run --release
```

Requires a recent stable Rust toolchain, a Linux graphical session (X11 or Wayland), and OpenGL support. No GTK development packages are needed. `xdg-open` opens files with their default applications.

- Resizable left pane: favorites followed by mounted devices. The favorites are Home, Downloads and the folders you add with **Add to favorites** in a folder's context menu, in the order you added them; **Remove from favorites** in that menu, or in the favorite's own context menu in the left pane, takes one out again (Home and Downloads always stay). Favorites are shortcuts: clicking one opens that folder and shows it, selected, in the Devices tree, which scrolls to it.
- Downloads honors `XDG_DOWNLOAD_DIR` in the user's XDG configuration.
- Right pane: Name, Size, Type, Last modified; the Type is the system's name for the file type, as in other file managers ("PNG image", "Rust source code", from the shared MIME database in `/usr/share/mime`), or "XYZ file" for types it doesn't know; folders first, then files, alphabetically within each group. Files show an icon for their kind, from the extension: text, document, PDF, spreadsheet, presentation, image, video, audio, archive, code or other.
- Single-click a folder to navigate; the sidebar expands its ancestors and lists its subdirectories; clicking a folder that is already expanded opens it and collapses it. Click a sidebar icon to expand or collapse that folder without navigating; expanded folders show an open folder icon.
- Double-click a file to open it with its default application. Programs (executable binaries, and executable scripts with a `#!` line) are run instead, in their own folder and without a terminal; their Type is "Program" and their context menu says **Run**. If a file has no application, or a program quits within a few seconds with an error, the status bar says so. Back, Forward and Up navigate directories.
- Ctrl+L focuses the location bar; Enter opens an absolute path, relative path or `~/` path.
- The toolbar has icon buttons: Back, Forward, Up and Refresh; **New folder** (Ctrl+Shift+N) and **New file** (Ctrl+N), which ask for a name and create the item in the current folder; and **Open terminal**, which starts `$TERMINAL` if set, otherwise the system default (`xdg-terminal-exec`, `x-terminal-emulator`) or the first common terminal found, in that folder.
- Ctrl+H or the eye button toggles hidden files; F5 refreshes directory listings and mounted devices.
- Ctrl+click files and folders in the right pane to select several (Ctrl+click a selected one to unselect it); Shift+click selects everything from the last one clicked to this one. Right-click one of them for **Cut**, **Copy**, **Add to zip…** and **Delete**; Ctrl+X, Ctrl+C and Del work on all of them. **Add to zip…** asks for the file name, by default the open folder's name, as "Projects.zip", or for a single file or folder its own name, as "notes.zip" for "notes.txt", and packs them into it in the open folder (with `zip`, or Python's zipfile without it), keeping folders with everything in them.
- Right-click a file or folder for its menu: **Open**, **Cut** (Ctrl+X), **Copy** (Ctrl+C), **Paste** (Ctrl+V), **Rename** (F2), for folders **Add to favorites** (or **Remove from favorites**), for zip and tar archives (also .tar.gz, .tgz, .tar.bz2, .tar.xz, .tar.zst) **Extract to "name/"**, which unpacks it into a new folder next to it, **Add to zip…**, and **Delete** (Del), which moves it to the trash (with `gio trash`), so it can be restored. **Properties** at the bottom opens a window with the name, full path (selectable, to copy), type, size, created and modified dates and, for files, an **Executable** checkbox that turns the execute permission on (where reading is allowed, like `chmod +x`) or off. For folders it also offers an **Icon** with **Choose…**, which opens a picker: iksplorer's own folders (plain, or with a sign: downloads, documents, pictures, music, videos, code, desktop, archive, star, heart), every icon of your system icon theme (the desktop's theme with the ones it inherits from, by category: Places, Apps, Devices, File types, …, or searched by name), or **From file…** for a PNG, SVG or JPEG (with the `zenity` file dialog). **Default** goes back to the folder's default; the downloads folder has the downloads icon until you choose another. The choice shows in both panes and is saved in the config file (see Configuration). At the bottom are the Linux permissions: owner and group names, the `ls -l` and octal form ("rw-r--r--  (644)"), and Read, Write and Execute checkboxes for owner, group and others, which change them right away (for folders, Execute is "Open": entering the folder). Right-click empty space for Paste, New folder and New file. Paste copies into the open folder, folders with everything in them, or moves what was cut (across drives it copies, then removes the original). A name that is taken gets a number, as "notes (2).txt". Copy and Cut also put the paths on the clipboard as text, and Ctrl+V pastes files copied in other file managers too. Pasting, extracting and deleting run in the background, shown in the status bar; what was pasted or extracted is selected when done.
- The **search field** next to the location bar (Ctrl+F) searches the current folder and all its subfolders for files and folders whose names contain the text, ignoring case. Results appear as you type, shallowest first, with a Folder column showing where each one is; clicking a folder opens it, double-clicking a file opens it. Hidden entries are searched only while hidden files are shown; symbolic links and other file systems are not followed, and the search stops at 5000 matches. The x at the end of the field, Esc, or opening another folder clears it.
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

### Configuration

Settings live in `~/.config/iksplorer/config` (`$XDG_CONFIG_HOME/iksplorer/config`),
one `key = value` per line; you can edit it, and lines iksplorer doesn't know
are kept:

```
update-check = yes
update-last-check = 1796832010
update-latest = 0.1.2
folder-icon = music /home/me/Music
folder-icon = theme:folder-videos /home/me/Videos
folder-icon = file:/home/me/icons/my%20icon.png /home/me/Projects
favorite = /home/me/Projects
favorite = /mnt/backup
```

A `folder-icon` is one of iksplorer's own by name, `theme:` and the name of
a theme icon, or `file:` and an image's path (spaces written as `%20`),
then the folder. Each `favorite` is a folder added to the favorites, in their order. The `update-*` lines are written by the installed copy (versions up to 0.1.2
kept them in `~/.config/iksplorer/update`; that file is moved in on first
start). Window size and position, theme, pane and column widths are saved
separately by the UI library in `~/.local/share/iksplorer/app.ron`.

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

## Local builds and disk usage

On Linux (or a POSIX shell with the native Rust toolchain), use:

```sh
./build-local.sh
./target/release/iksplorer
```

This builds a native release with the lockfile and keeps only the executable in
`target/release/`. Its private temporary build directory is removed on success,
failure or a handled interruption. Each invocation recompiles dependencies, so
it trades build speed for disk space. Forced termination (SIGKILL) or power loss
can leave `target/local-build.*` directories; remove those when no build is running.

For frequent development, `cargo run`, `cargo build` and `cargo test` still cache
artifacts. Dev/test builds disable debug symbols and incremental compilation to
reduce their size. For debugging, use `CARGO_PROFILE_DEV_DEBUG=2 cargo build`.
Cargo keeps separate outputs for profiles, targets, dependency versions and
compiler/settings changes; those cached outputs can accumulate across builds.
Use `cargo clean` when done with development to remove them (including binaries
under `target/`). Plain Cargo commands do not run the script's automatic cleanup.
