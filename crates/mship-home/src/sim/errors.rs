//! Scene `errors`: whatever would change something is refused, with words the phone could answer with. What only asks is
//! answered as ever. No `_` in the match: a new request has to say which it is.

use mship_core::api::Op;

use super::Sim;

const NO_WRITE: &str = "Read-only file system (os error 30)";

impl Sim {
    /// None: it only asks.
    pub(super) fn refusal(&self, op: &Op) -> Option<String> {
        use Op::*;
        let label = |group: &str| self.handle_list().groups.iter().find(|g| g.name == group).map_or_else(|| group.to_string(), |g| g.label.clone());
        let nm = "Not authorized to control networking.";
        Some(match op {
            Hello | Subscribe { .. } | Unsubscribe { .. } | PowerGet | CpuGuard | Resources | CheckRun | VmList | VmSize { .. } => return None,
            HandlesList | HandoverStatus | HandoverStates | HandoverAssoc | WifiStatus | SshStatus | CpuStatus => return None,
            RegionStatus | RegionCountries | ScreenStatus | PowerStatus | BatteryStatus | BtStatus | StoreList | StoreStatus => return None,

            SetVote { .. } | PowerOff | Reboot => "this is for root".into(),
            VmStart { vm } => format!("{vm} can't start: its disk is not what its package made it"),
            VmRepair { vm } => format!("{vm} is running: stop it first"),
            VmRemove { vm } => format!("{vm} is running: stop it first"),
            VmRename { name, .. } => format!("Another VM is called {name} already."),
            VmStop { vm } => format!("{vm} is not running"),
            VmShow { .. } | VmScreen { .. } => "not a VM directory".into(),
            VmSleep { .. } => "not a running crosvm VM".into(),
            VmWake { vm, .. } => format!("{vm} is not asleep"),
            VmMemory { .. } | VmDisplay { .. } => NO_WRITE.into(),
            HandoverGive { .. } | HandoverTake { .. } | HandoverRelease { .. } | HandoverToggle | HandoverScreen { .. } => "its service isn't running".into(),
            HandoverAssign { item, owner } => format!("{} can't go to {owner}: its service isn't running", label(item)),
            WifiScan | WifiDisconnect | WifiForget { .. } | WifiRadio { .. } => nm.into(),
            WifiConnect { .. } => "Connection activation failed: Secrets were required, but not provided.".into(),
            OwnerSet { .. } => "owner must be host or vm:<vm dir>".into(),
            SshSet { .. } | PowerSet { .. } | RegionClock24 { .. } => NO_WRITE.into(),
            SshPasswd { .. } => "password too short".into(),
            SshAddKey { .. } => "not an OpenSSH public key".into(),
            CpuProfile { name } => format!("unknown profile {name}"),
            CpuSet { policy, .. } => format!("no {policy}"),
            RegionCountry { code } => format!("unknown country {code}"),
            RegionTimezone { tz } => format!("unknown time zone {tz}"),
            ScreenSet { .. } | ScreenToggle | BrightnessSet { .. } => "the panel's brightness can't be set: Permission denied (os error 13)".into(),
            BatterySet { .. } => "no battery with charge control".into(),
            BtPower { .. } | BtDiscoverable { .. } | BtScan | BtConnect { .. } | BtDisconnect { .. } | BtRemove { .. } => "org.bluez.Error.Failed".into(),
            BtPair { .. } => "org.bluez.Error.AuthenticationFailed".into(),
            StoreSet { .. } => "the store's address: http://host[:port] or https://host[:port], optionally with a path".into(),
            StoreInstall { vm } => format!("not enough space: {vm} needs about 6 GB free"),
        })
    }
}
