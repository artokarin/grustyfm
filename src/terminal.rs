// SPDX-License-Identifier: GPL-3.0-or-later

//! Opening a terminal in a folder.
//!
//! The folder goes to the terminal as its working directory, and nothing else does: no
//! terminal is handed an argument. Every terminal starts its shell where it was started,
//! while each spells "start in this folder" differently (`--working-directory`, `--workdir`,
//! `-d`, `start --cwd`) — and some launchers pass no arguments on at all. Debian's
//! `x-terminal-emulator` may be a wrapper script; the one this was written next to runs a
//! Flatpak with a fixed command line. So a command in the setting is run as it is, in the
//! folder, and anything a particular terminal needs can be written into it.
//!
//! A folder on a server is opened through its gvfs mount, the path the panel holds: a
//! shell on this machine, not one on the server.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use tr::tr;
use tracing::debug;

/// The GSettings key naming the terminal; empty means "find one".
pub const TERMINAL_KEY: &str = "terminal";

/// The terminals tried when the setting names none, in order.
///
/// `xdg-terminal-exec` first: it is the freedesktop proposal for exactly this question, and
/// where it is installed it knows what the user picked. Then Debian's alternative, which is
/// also a choice the user (or the distribution) made. Then the terminals themselves, GNOME's
/// first.
const KNOWN: [&str; 13] = [
    "xdg-terminal-exec",
    "x-terminal-emulator",
    "kgx",
    "ptyxis",
    "gnome-terminal",
    "konsole",
    "xfce4-terminal",
    "tilix",
    "kitty",
    "alacritty",
    "foot",
    "wezterm",
    "xterm",
];

/// What to run: the setting's command, split as a shell would split it, or the first known
/// terminal `installed` says is there. `Err` for a setting that is not a command line —
/// an unbalanced quote, say — and `Ok(None)` when nothing was found.
pub fn command(
    setting: &str,
    installed: impl Fn(&str) -> bool,
) -> Result<Option<Vec<OsString>>, String> {
    if !setting.trim().is_empty() {
        return glib::shell_parse_argv(setting)
            .map(Some)
            .map_err(|error| error.message().to_string());
    }
    Ok(KNOWN.iter().find(|name| installed(name)).map(|name| vec![OsString::from(name)]))
}

/// The terminal that is used when the setting names none, for the preferences to say.
pub fn detected() -> Option<&'static str> {
    KNOWN.iter().copied().find(|name| on_path(name))
}

fn on_path(name: &str) -> bool {
    glib::find_program_in_path(name).is_some()
}

/// Starts a terminal in `dir`. `Err` holds what to tell the user.
///
/// Through `GSubprocess`, like the editor in [`crate::open_with`]: GLib reaps the child,
/// and no thread waits for it. With an activation token from `context`
/// ([`crate::open_with::InFront`]), so that on Wayland the terminal comes up in front.
pub fn open_in(dir: &Path, setting: &str, context: &gio::AppLaunchContext) -> Result<(), String> {
    let argv = match command(setting, on_path) {
        Ok(Some(argv)) => argv,
        Ok(None) => return Err(tr!("No terminal was found; name one in the preferences")),
        Err(reason) => return Err(tr!("The terminal command cannot be read: {}", reason)),
    };

    let in_front = crate::open_with::InFront::new(context);
    let launcher = in_front.launcher();
    launcher.set_cwd(dir);
    let args: Vec<&OsStr> = argv.iter().map(OsString::as_os_str).collect();
    match launcher.spawn(&args) {
        Ok(_child) => {
            debug!(command = ?argv, dir = %dir.display(), "Started a terminal");
            Ok(())
        }
        Err(error) => {
            in_front.failed();
            debug!(command = ?argv, %error, "The terminal would not start");
            Err(tr!("Could not start the terminal: {}", error.message()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gio::prelude::AppLaunchContextExt;

    fn names(argv: Vec<OsString>) -> Vec<String> {
        argv.into_iter().map(|arg| arg.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn the_setting_is_split_as_a_shell_would() {
        let argv = command("wezterm start --cwd '.'", |_| false).unwrap().unwrap();
        assert_eq!(names(argv), ["wezterm", "start", "--cwd", "."]);
    }

    #[test]
    fn a_setting_that_is_not_a_command_line_says_so() {
        assert!(command("kitty 'unbalanced", |_| true).is_err());
    }

    #[test]
    fn with_no_setting_the_first_installed_terminal_is_taken() {
        let argv = command("", |name| name == "konsole" || name == "xterm").unwrap().unwrap();
        assert_eq!(names(argv), ["konsole"]);
    }

    /// The user's own choices, where there are any, come before the terminals themselves.
    #[test]
    fn the_desktops_choice_comes_before_any_terminal() {
        let argv =
            command("  ", |name| name == "kgx" || name == "x-terminal-emulator").unwrap().unwrap();
        assert_eq!(names(argv), ["x-terminal-emulator"]);
        let argv = command("", |_| true).unwrap().unwrap();
        assert_eq!(names(argv), ["xdg-terminal-exec"]);
    }

    #[test]
    fn nothing_installed_is_nothing_found() {
        assert_eq!(command("", |_| false).unwrap(), None);
    }

    #[test]
    fn the_terminal_starts_in_the_folder() {
        let tmp = tempfile::TempDir::new().unwrap();
        let marker = tmp.path().join("ran-in");
        let script = tmp.path().join("fake-terminal");
        std::fs::write(&script, format!("#!/bin/sh\npwd > '{}'\n", marker.display())).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let folder = tmp.path().join("a folder");
        std::fs::create_dir(&folder).unwrap();

        open_in(&folder, &format!("'{}'", script.display()), &gio::AppLaunchContext::new())
            .unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !marker.exists() {
            assert!(std::time::Instant::now() < deadline, "the terminal never ran");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        let ran_in = std::fs::read_to_string(&marker).unwrap();
        assert_eq!(ran_in.trim_end(), folder.to_str().unwrap());
    }

    #[test]
    fn a_command_that_is_not_there_is_reported() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(
            open_in(tmp.path(), "no-such-terminal-for-sure", &gio::AppLaunchContext::new())
                .is_err()
        );
    }

    /// A token is the launch's own or none: one this process was started with, or one left
    /// in the environment it hands on, would be spent by whoever showed it first.
    #[test]
    fn a_terminal_is_handed_no_token_it_was_not_given() {
        let tmp = tempfile::TempDir::new().unwrap();
        let marker = tmp.path().join("token");
        let script = tmp.path().join("fake-terminal");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho \"${{XDG_ACTIVATION_TOKEN:-none}} ${{DESKTOP_STARTUP_ID:-none}}\" > '{}'\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        // No display: the plain context gives no token of its own.
        let context = gio::AppLaunchContext::new();
        context.setenv("XDG_ACTIVATION_TOKEN", "stale");
        context.setenv("DESKTOP_STARTUP_ID", "stale");

        open_in(tmp.path(), &format!("'{}'", script.display()), &context).unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::fs::read_to_string(&marker).map_or(true, |text| !text.ends_with('\n')) {
            assert!(std::time::Instant::now() < deadline, "the terminal never ran");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "none none\n");
    }
}
