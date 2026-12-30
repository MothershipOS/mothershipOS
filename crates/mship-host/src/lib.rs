//! mothershipOS host operations (run as root, by mothershipd): what the phone's settings and status pages need.
//! Every function returns the shapes in [`mship_core::status`] or a [`util::Error`] with a message for the user.

pub mod bt;
pub mod cpu;
pub mod power;
pub mod region;
pub mod resources;
pub mod ssh;
pub mod util;
pub mod vm;
pub mod vmnet;
pub mod wifi;

use mship_core::status::{GuardState, HostStatus, SshSummary, WifiStatus};

/// The part of the host status that other programs (NetworkManager, systemd) are asked for.
#[derive(Debug, Clone)]
pub struct Network {
    pub wifi: WifiStatus,
    pub ssh: SshSummary,
}

pub fn network() -> Network {
    let wifi = wifi::status();
    Network { ssh: ssh::summary(wifi.ip.as_deref()), wifi }
}

/// The home screen's summary.
pub fn host_status(net: Network, guard: Option<&GuardState>) -> HostStatus {
    HostStatus {
        wifi: net.wifi,
        owners: wifi::owners(),
        cpu: cpu::status(guard),
        brightness: power::brightness(),
        battery: power::battery_status(),
        ssh: net.ssh,
    }
}
