//! What the UI knows, from mothershipd's topics.

use mship_liquid::scene::Image;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model {
    /// false: mothershipd isn't there, nothing can be started
    pub connected: bool,
    pub vms: Vec<Vm>,
    pub status: Status,
    /// installs from the store in progress
    pub installs: Vec<Install>,
    /// how many VMs have an update
    pub updates: usize,
    /// whether anybody sees this screen: the host has the display and it is on
    pub seen: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Vm {
    /// its folder: never shown when there is a name
    pub id: String,
    /// the user's name for it, else its package's
    pub name: String,
    /// its package's name (what an emptied name goes back to)
    pub package_name: String,
    pub state: State,
    /// it has the phone's screen, or the external one
    pub shown: bool,
    pub image: Option<Image>,
    /// something in it stopped working: (what, why)
    pub troubles: Vec<(String, String)>,
    pub update: Option<String>,
    /// false: its vm.json is missing or broken, it can only be removed
    pub intact: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Off,
    Starting,
    Running,
    Asleep,
    Stopping,
    /// "repairing", "removing", "installing"
    Busy(String),
    /// its last start or stop went wrong, and why; until it is started again
    Failed(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    /// None: no battery
    pub battery: Option<u32>,
    pub charging: bool,
    /// 0..4, None: not connected
    pub wifi: Option<u8>,
    pub clock24: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Install {
    pub id: String,
    pub name: String,
    /// 0..1, None: unknown
    pub progress: Option<f32>,
    pub detail: String,
    pub failed: bool,
}
