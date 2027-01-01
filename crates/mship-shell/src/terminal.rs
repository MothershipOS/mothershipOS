//! The host terminal (foot) with the on-screen keyboard. sway puts terminals on a workspace of their own ("terminal":
//! no tab bar over them, see the sway config); the keyboard shows while one is focused and the terminal shrinks above
//! it (wvkbd reserves its height). Closing the last one goes back to the shell (with `--page`: to the page's window if
//! there is one, else to the home screen). sway's window events drive it, from a thread: the keyboard is a signal to
//! wvkbd, nothing in GTK.

use std::time::Duration;

use mship_core::sway::{EVENT_WINDOW, Sway};
use serde_json::Value;

use crate::{only, ui};

const APP_ID: &str = "foot";
const SHELL_APP_ID: &str = "mship-shell";
const HOME_APP_ID: &str = "mship-home";

/// Show the terminal: the open one, or a new one.
pub fn open() {
    let focused = Sway::session().and_then(|mut s| s.command(&format!("[app_id=\"^{APP_ID}$\"] focus"))).is_ok();
    if !focused {
        ui::spawn(APP_ID);
    }
}

fn any(tree: &Value, app: &str) -> bool {
    tree["app_id"] == app || ["nodes", "floating_nodes"].iter().any(|k| tree[k].as_array().is_some_and(|n| n.iter().any(|t| any(t, app))))
}

/// A terminal window is there (no sway: none).
pub fn is_open() -> bool {
    Sway::session().and_then(|mut s| s.tree()).is_ok_and(|t| any(&t, APP_ID))
}

/// What the keyboard gets when the focus goes to `app`: a terminal shows it; whoever decides for itself is left alone
/// (the shell's text fields; with `--page` the home screen and the page too), anything after a terminal hides it.
fn keyboard(app: &str, on_terminal: bool, page_mode: bool) -> Option<i32> {
    let decides = app == SHELL_APP_ID || (page_mode && (app == HOME_APP_ID || app == only::APP_ID));
    if app == APP_ID {
        Some(libc::SIGUSR2)
    } else {
        (on_terminal && !decides).then_some(libc::SIGUSR1)
    }
}

/// Where to go when the last terminal is closed.
fn back(tree: &Value, page_mode: bool) -> &'static str {
    if page_mode && any(tree, only::APP_ID) { "workspace page" } else { "workspace number 1" }
}

/// Follow sway's focus for as long as the shell runs (reconnecting if sway restarts).
pub fn watch(osk: &'static str) {
    std::thread::spawn(move || {
        loop {
            if let Err(e) = follow(osk, false, || {}, || false) {
                eprintln!("terminal: sway events: {e}");
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

/// [`watch`] for `--page`; `closed` is called (on that thread) when the last terminal is closed.
pub fn watch_page(osk: &'static str, closed: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        loop {
            let last = || {
                closed();
                false
            };
            if let Err(e) = follow(osk, true, || {}, last) {
                eprintln!("terminal: sway events: {e}");
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

/// `--page terminal`: show a terminal and stay until the last one is closed.
pub fn run(osk: &'static str) -> std::io::Result<()> {
    follow(osk, true, || {
        open();
        // one that never gets a window (foot fails) would never close
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(20));
            if !is_open() {
                eprintln!("mship-shell: no terminal window came up");
                std::process::exit(1);
            }
        });
    }, || true)
}

/// sway's window events: `ready` once they are followed, `last` when the last terminal closes (true: that was all).
fn follow(osk: &str, page_mode: bool, ready: impl FnOnce(), last: impl Fn() -> bool) -> std::io::Result<()> {
    let mut ev = Sway::session()?;
    ev.subscribe(&["window"])?;
    ready();
    let mut on_terminal = false;
    loop {
        let (kind, v) = ev.event()?;
        if kind != EVENT_WINDOW {
            continue;
        }
        let app = v["container"]["app_id"].as_str().unwrap_or_default();
        match v["change"].as_str() {
            Some("focus") => {
                if let Some(sig) = keyboard(app, on_terminal, page_mode) {
                    ui::signal_named(osk, sig);
                }
                on_terminal = app == APP_ID;
            }
            Some("close") if app == APP_ID => {
                let mut s = Sway::session()?;
                let tree = s.tree()?;
                if !any(&tree, APP_ID) {
                    ui::signal_named(osk, libc::SIGUSR1);
                    on_terminal = false;
                    let _ = s.command(back(&tree, page_mode));
                    if last() {
                        return Ok(());
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_home_screen_and_a_page_decide_about_the_keyboard_themselves() {
        assert_eq!(keyboard("foot", false, true), Some(libc::SIGUSR2));
        for app in ["mship-home", "mship-shell-page", "mship-shell"] {
            assert_eq!(keyboard(app, true, true), None);
        }
        assert_eq!(keyboard("mship-home", true, false), Some(libc::SIGUSR1));
        assert_eq!(keyboard("", true, true), Some(libc::SIGUSR1));
        assert_eq!(keyboard("", false, true), None);
    }

    #[test]
    fn the_last_terminal_goes_back_to_the_page_if_there_is_one() {
        let with = json!({"nodes": [{"nodes": [{"app_id": "mship-shell-page"}]}]});
        assert_eq!(back(&with, true), "workspace page");
        assert_eq!(back(&with, false), "workspace number 1");
        assert_eq!(back(&json!({"nodes": []}), true), "workspace number 1");
    }
}
