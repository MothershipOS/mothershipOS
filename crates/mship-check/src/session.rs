//! The session's sway configuration: sway puts no error bar on the phone's screen (`swaynag_command -`), so what it says
//! of its configuration is looked up in the journal.

use mship_host::util;

use crate::{Ctx, Found};

const CONFIG: &str = "/usr/share/mothership/sway.conf";

pub fn config(c: &Ctx) -> Found {
    if c.text(CONFIG).is_none_or(|t| t.trim().is_empty()) {
        return Found::missing(format!("{CONFIG} is not there"));
    }
    if !c.live {
        return Found::ok(CONFIG);
    }
    // of the session's last start
    let r = util::run("timeout", &["5", "journalctl", "-I", "-u", "mship-sway", "-o", "cat", "--no-pager"]);
    if !r.ok() {
        return Found::unknown("the journal didn't answer");
    }
    verdict(&r.stdout)
}

fn verdict(log: &str) -> Found {
    let errors: Vec<&str> = log.lines().filter_map(|l| l.split_once("Error on line ").map(|(_, e)| e)).collect();
    if errors.is_empty() { Found::ok(CONFIG) } else { Found::missing(format!("sway doesn't accept line {}", errors.join("; line "))) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mship_core::check::State;

    #[test]
    fn what_sway_says_is_told() {
        let log = "00:00:00.088 [ERROR] [sway/config.c:814] Error on line 24 'output * bg /x.png fill': Unable to access background file '/x.png' (/etc/sway/config)\n\
                   00:00:00.090 [ERROR] [sway/config.c:440] Error(s) loading config!\n";
        let f = verdict(log);
        assert_eq!(f.state, State::Missing);
        assert!(f.detail.contains("line 24 'output * bg /x.png fill'"), "{}", f.detail);
        assert_eq!(verdict("Found 54 layouts\n").state, State::Ok);
    }
}
