use std::{io, path::Path, process::Command, thread};

/// Terminals tried in order after `$TERMINAL`. The first ones defer to the
/// user's or distribution's choice; the rest are common terminals that start
/// in the working directory they are launched from.
const TERMINALS: &[&str] = &[
    "xdg-terminal-exec",
    "x-terminal-emulator",
    "gnome-terminal",
    "ptyxis",
    "kgx",
    "konsole",
    "xfce4-terminal",
    "mate-terminal",
    "lxterminal",
    "tilix",
    "terminator",
    "kitty",
    "alacritty",
    "wezterm",
    "foot",
    "xterm",
];

/// Opens a terminal window in `dir`.
pub fn open(dir: &Path) -> Result<(), String> {
    let preferred = std::env::var("TERMINAL")
        .ok()
        .filter(|t| !t.trim().is_empty());
    for program in preferred
        .iter()
        .map(String::as_str)
        .chain(TERMINALS.iter().copied())
    {
        match Command::new(program)
            .current_dir(dir)
            // Shells start in $PWD when it names the working directory.
            .env("PWD", dir)
            .spawn()
        {
            Ok(mut child) => {
                thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("Could not start {program}: {e}")),
        }
    }
    Err("No terminal found. Set the TERMINAL environment variable.".into())
}
