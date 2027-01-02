//! mship-home: mothershipOS's home screen and the VMs' pages, drawn by mship-liquid.
//!
//! - [`model`]: what the UI knows: VMs and their states, battery, time
//! - [`daemon`]: where it comes from and where requests go: mothershipd ([`broker`]) or a simulation ([`sim`])
//! - [`input`]: fingers and keys
//! - [`keep`]: the UI's own choices, over a restart
//! - [`sample`]: what the Performance page reads from the phone itself
//! - [`ui`]: the screens: model and input in, a [`mship_liquid::scene::Scene`] out; knows neither GL nor Wayland
//! - [`backend`]: who owns the surface and the event loop
//! - [`term`]: the shell behind the terminal's page
//! - [`args`]: the command line

pub mod args;
pub mod backend;
pub mod broker;
pub mod daemon;
pub mod gauge;
pub mod icons;
pub mod input;
pub mod keep;
pub mod model;
pub mod sample;
pub mod sim;
pub mod term;
pub mod ui;
