//! mothershipOS core: what every part of mothershipOS agrees on.
//!
//! - [`version`]: contract versions (MAJOR.MINOR) and mothershipOS releases (YYYY.N)
//! - [`contracts`]: every contract, platform and manifest schema mothershipOS has shipped since V1
//! - [`manifest`]: VM manifests (`vm.json`), [`package`]: how a VM is installed (`mothership-package.json`)
//! - [`installed`]: what was installed, and whether it is still that
//! - [`vmdata`]: every place that keeps something of a VM, for its removal
//! - [`vmconf`]: the user's settings for a VM (its name, its memory limit)
//! - [`status`]: host status and settings as mothershipd reports them
//! - [`api`]: the mothershipd API (requests, replies, events, topics), [`client`]: a client for it
//! - [`check`]: the self check's result, [`programs`]: the external programs and their packages
//! - [`sway`]: sway's IPC
//! - [`meter`]: measuring many times a second, and the counters mothershipd hands on for it
//! - [`ctl`]: the device services' control sockets, [`crosvm`]: a running crosvm's
//! - [`protection`]: what protects each speaker in the phone, and whether it does now
//! - [`hold`]: the home keys, held; [`fdstore`]: descriptors that outlive a service
//! - [`uevent`]: the kernel's events (uevents, inotify, network, processes) and waiting for them

pub mod api;
pub mod check;
pub mod client;
pub mod contracts;
pub mod crosvm;
pub mod ctl;
pub mod fdstore;
pub mod gesture;
pub mod hold;
pub mod handle;
pub mod installed;
pub mod manifest;
pub mod meter;
pub mod package;
pub mod pool;
pub mod programs;
pub mod status;
pub mod sway;
pub mod uevent;
pub mod version;
pub mod vibrator;
pub mod vmconf;
pub mod vmdata;
pub mod vmm;
pub mod vmnet;
pub mod backlight;
pub mod device;
pub mod protection;

/// This mothershipOS release (the repo's `VERSION` file; a test keeps them equal).
pub const RELEASE: &str = "2026.1";
