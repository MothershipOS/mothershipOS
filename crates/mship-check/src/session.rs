//! The phone's screen as mship-screen knows it: the panel is there and somebody draws on it, or it is switched off.

use mship_screen::UI;
use mship_screen::client::Client;
use mship_screen::proto::State;

use crate::{Ctx, Found};

pub fn panel(c: &Ctx) -> Found {
    if !c.live {
        return Found::unknown("only the running phone can be asked");
    }
    let Some(output) = &c.parts.panel else { return Found::unknown("no built-in screen to ask about") };
    match Client::connect().map_err(|e| format!("mship-screen doesn't answer: {e}")).and_then(|mut s| s.state()) {
        Ok(s) => verdict(&s, output),
        Err(e) => Found::missing(e),
    }
}

fn verdict(s: &State, output: &str) -> Found {
    let who = |w: &str| if w == UI { "the home screen".to_string() } else { format!("the VM {w}") };
    let Some(o) = s.output(output).filter(|o| o.connected) else { return Found::missing(format!("mship-screen has no connected {output}")) };
    match &o.lent {
        Some(w) => Found::ok(format!("{output}: {} has it{}", who(w), if o.on { "" } else { ", switched off" })),
        None => {
            let turn = o.front.as_deref().map_or("nobody's".into(), |w| format!("{}'s", who(w)));
            Found::missing(format!("{output}: nobody draws on it, it is {turn} turn"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mship_core::check::State as Is;
    use mship_screen::proto::Output;

    #[test]
    fn the_panel_needs_somebody_who_draws_on_it() {
        let of = |lent: Option<&str>, connected: bool, on: bool| State {
            outputs: vec![Output { name: "DSI-1".into(), connected, front: Some(UI.into()), lent: lent.map(Into::into), shown: true, on }], inside: false,
        };
        for (s, is, word) in [
            (of(Some(UI), true, true), Is::Ok, "the home screen has it"),
            (of(Some("pixel"), true, false), Is::Ok, "the VM pixel has it, switched off"),
            (of(None, true, true), Is::Missing, "it is the home screen's turn"),
            (of(Some(UI), false, true), Is::Missing, "no connected DSI-1"),
        ] {
            let f = verdict(&s, "DSI-1");
            assert!(f.state == is && f.detail.contains(word), "{s:?}: {f:?}");
        }
    }
}
