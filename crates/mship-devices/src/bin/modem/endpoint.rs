//! Where the modem's data comes out: the network device its packets go through, and what the modem is told about it.
//!
//! Two kinds, found by their device in /sys/class/net:
//! - `mhi_hwip0`: an external modem's hardware data channel (MHI IP_HW0: PCIe endpoint, interface 4, channels 100/101), QMAP;
//! - `rmnet_ipa0`: a modem inside the SoC, behind the IPA (embedded endpoint, interface 1), QMAPv4: the driver has the
//!   hardware add and check checksum headers, and has no other way (IPA before 4.5).
//!
//! device.json `modem.data` says otherwise: `{"device", "type": "pcie" | "embedded" | <number>, "interface", "rx", "tx",
//! "qmap": 1 | 4, "datagrams", "bytes"}`, what is left out as found; `false`: no data. Without a device nothing is set up:
//! a modem must never be told of an endpoint that isn't there.

use std::path::Path;

use mship_devices::qrtr::{QmiMsg, tlv, tlv_u8, tlv_u32};
use serde_json::Value;

pub const NET: &str = "/sys/class/net";
const PCIE_DEV: &str = "mhi_hwip0";
const IPA_DEV: &str = "rmnet_ipa0";
/// QMI data endpoint types
const EP_PCIE: u32 = 3;
const EP_EMBEDDED: u32 = 4;
/// WDA data aggregation protocols
const QMAP: u32 = 5;
const QMAPV4: u32 = 8;
/// what rmnet puts before an uplink packet with QMAPv4: the MAP header and the checksum header
const V4_HEADERS: u32 = 8;

/// A QMI request: message id, TLVs.
pub type Request = (u16, Vec<Vec<u8>>);

#[derive(Debug, Clone, PartialEq)]
pub struct Endpoint {
    pub dev: String,
    kind: u32,
    iface: u32,
    /// the pipes' numbers for DPM Open Port, the modem's rx and tx; None: the port needs no opening, or nobody knows them
    pipes: Option<(u32, u32)>,
    /// WDA aggregation protocol, both ways
    qmap: u32,
    /// downlink aggregation: datagrams, bytes
    datagrams: u32,
    bytes: u32,
}

impl Endpoint {
    fn pcie() -> Self {
        Self { dev: PCIE_DEV.into(), kind: EP_PCIE, iface: 4, pipes: Some((101, 100)), qmap: QMAP, datagrams: 32, bytes: 31744 }
    }

    /// The vendor's figures for the SDM845 (netmgr_config.xml: protocol 8, 10 datagrams, 8192 bytes). The IPA driver's
    /// receive buffer is 8192 bytes and it closes a frame before that by itself.
    fn embedded(net: &Path) -> Self {
        // the driver's names are the AP's: what the AP sends into is what the modem receives from (as ModemManager)
        let id = |new: &str, old: &str| {
            let d = net.join(IPA_DEV).join("device");
            [new, old].iter().find_map(|f| std::fs::read_to_string(d.join(f)).ok()?.trim().parse::<u32>().ok())
        };
        let pipes = id("endpoint_id/modem_tx", "modem/tx_endpoint_id").zip(id("endpoint_id/modem_rx", "modem/rx_endpoint_id"));
        Self { dev: IPA_DEV.into(), kind: EP_EMBEDDED, iface: 1, pipes, qmap: QMAPV4, datagrams: 10, bytes: 8192 }
    }

    fn info(&self) -> Vec<u8> {
        [self.kind.to_le_bytes(), self.iface.to_le_bytes()].concat()
    }

    /// DPM Open Port: 0x11 hardware data ports (type, interface, rx, tx).
    pub fn open_port(&self) -> Option<Request> {
        let (rx, tx) = self.pipes?;
        let port: Vec<u8> = [1u8].into_iter().chain([self.kind, self.iface, rx, tx].iter().flat_map(|v| v.to_le_bytes())).collect();
        Some((0x20, vec![tlv(0x11, &port)]))
    }

    /// WDA Set Data Format: raw IP in QMAP both ways, the downlink's aggregation.
    pub fn data_format(&self) -> Request {
        (0x20, vec![tlv_u8(0x10, 0), tlv_u32(0x11, 2), tlv_u32(0x12, self.qmap), tlv_u32(0x13, self.qmap), tlv_u32(0x15, self.datagrams),
                    tlv_u32(0x16, self.bytes), tlv(0x17, &self.info())])
    }

    /// The modem's answer to it. It may settle for another protocol: with checksum headers on one side only no packet
    /// would be understood.
    pub fn agreed(&self, m: &QmiMsg) -> Result<(), String> {
        let other = [0x12, 0x13].into_iter().filter_map(|t| m.u32(t)).find(|p| *p != self.qmap);
        match other {
            Some(p) if self.checksums() => Err(format!("the modem takes data format {p}, {} has {}", self.dev, self.qmap)),
            _ => Ok(()),
        }
    }

    /// WDS Bind Mux Data Port.
    pub fn bind(&self, mux: u8) -> Request {
        (0xa2, vec![tlv(0x10, &self.info()), tlv_u8(0x11, mux)])
    }

    pub fn embedded_kind(&self) -> bool {
        self.kind == EP_EMBEDDED
    }

    /// Its device is switched on: only then does anything take what the modem sends.
    pub fn up(&self, net: &Path) -> bool {
        let f = std::fs::read_to_string(net.join(&self.dev).join("flags")).unwrap_or_default();
        f.trim().strip_prefix("0x").and_then(|h| u32::from_str_radix(h, 16).ok()).is_some_and(|f| f & 1 != 0)
    }

    fn checksums(&self) -> bool {
        self.qmap == QMAPV4
    }

    /// `ip link add`: a session's rmnet link on it.
    pub fn link(&self, name: &str, mux: u8) -> Vec<String> {
        let mux = mux.to_string();
        let mut a = vec!["link", "add", name, "link", &self.dev, "type", "rmnet", "mux_id", &mux];
        if self.checksums() {
            a.extend(["ingress-deaggregation", "on", "ingress-mapv4-checksum", "on", "egress-mapv4-checksum", "on"]);
        }
        a.into_iter().map(String::from).collect()
    }

    /// The MTU of a session's link: the network's, less if the device's own (1500 behind the IPA) leaves no room for the
    /// headers: rmnet refuses it then.
    pub fn mtu(&self, network: u32, net: &Path) -> u32 {
        if !self.checksums() {
            return network;
        }
        let dev = std::fs::read_to_string(net.join(&self.dev).join("mtu")).ok().and_then(|m| m.trim().parse::<u32>().ok()).unwrap_or(1500);
        network.min(dev.saturating_sub(V4_HEADERS))
    }

    pub fn describe(&self) -> String {
        let kind = match self.kind {
            EP_PCIE => "PCIe".into(),
            EP_EMBEDDED => "embedded".into(),
            k => format!("type {k}"),
        };
        format!("{} ({kind} endpoint, interface {})", self.dev, self.iface)
    }
}

/// The port says its modem is inside the SoC, whether or not its device is there.
pub fn said_embedded(said: &Value) -> bool {
    said["type"] == "embedded" || said["type"] == EP_EMBEDDED
}

/// The data endpoint there is now (`said`: device.json `modem.data`). Err: none, in words.
pub fn find(net: &Path, said: &Value) -> Result<Endpoint, String> {
    if said == &Value::Bool(false) {
        return Err("this phone's modem has no data path (device.json)".into());
    }
    let n = |k: &str| said[k].as_u64().and_then(|v| u32::try_from(v).ok());
    let kind = match said["type"].as_str() {
        Some("pcie") => Some(EP_PCIE),
        Some("embedded") => Some(EP_EMBEDDED),
        Some(t) => return Err(format!("device.json: modem.data.type {t}: pcie, embedded or a number")),
        None => n("type"),
    };
    let there = |d: &str| net.join(d).exists();
    let dev = said["device"].as_str().or([PCIE_DEV, IPA_DEV].into_iter().find(|d| there(d)));
    let Some(dev) = dev.filter(|d| there(d)) else {
        return Err(format!("no data path to the modem (no network device {})", dev.unwrap_or("mhi_hwip0 or rmnet_ipa0")));
    };
    let mut e = match (dev, kind) {
        (IPA_DEV, _) | (_, Some(EP_EMBEDDED)) => Endpoint::embedded(net),
        (PCIE_DEV, _) | (_, Some(EP_PCIE)) => Endpoint::pcie(),
        _ => return Err(format!("device.json: modem.data.type isn't said for {dev}")),
    };
    e.dev = dev.into();
    e.kind = kind.unwrap_or(e.kind);
    e.iface = n("interface").unwrap_or(e.iface);
    e.pipes = n("rx").zip(n("tx")).or(e.pipes);
    e.qmap = match n("qmap") {
        None => e.qmap,
        Some(1) => QMAP,
        Some(4) => QMAPV4,
        Some(v) => return Err(format!("device.json: modem.data.qmap {v}: 1 or 4")),
    };
    e.datagrams = n("datagrams").unwrap_or(e.datagrams);
    e.bytes = n("bytes").unwrap_or(e.bytes);
    Ok(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mship_devices::qrtr::{QMI_REQUEST, QMI_RESPONSE, qmi_encode};
    use serde_json::json;

    struct Net(std::path::PathBuf);
    impl Net {
        fn new(name: &str, devs: &[&str]) -> Self {
            let d = std::env::temp_dir().join(format!("mship-endpoint-{name}-{}", std::process::id()));
            for i in devs {
                std::fs::create_dir_all(d.join(i)).unwrap();
            }
            std::fs::create_dir_all(&d).unwrap();
            Self(d)
        }
        fn put(&self, f: &str, v: &str) {
            let p = self.0.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, v).unwrap();
        }
    }
    impl Drop for Net {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wire(r: Request) -> Vec<u8> {
        qmi_encode(QMI_REQUEST, 1, r.0, &r.1)
    }

    /// What an SDX55 on PCIe has always been sent, byte for byte.
    #[test]
    fn the_external_modem_gets_what_it_always_got() {
        let n = Net::new("pcie", &["mhi_hwip0", "rmnet_ipa0"]);
        let e = find(&n.0, &Value::Null).unwrap();
        assert_eq!(wire(e.open_port().unwrap()), [
            0, 1, 0, 0x20, 0, 20, 0, 0x11, 17, 0, 1, 3, 0, 0, 0, 4, 0, 0, 0, 101, 0, 0, 0, 100, 0, 0, 0,
        ]);
        assert_eq!(wire(e.data_format()), [
            0, 1, 0, 0x20, 0, 50, 0, 0x10, 1, 0, 0, 0x11, 4, 0, 2, 0, 0, 0, 0x12, 4, 0, 5, 0, 0, 0, 0x13, 4, 0, 5, 0, 0, 0,
            0x15, 4, 0, 32, 0, 0, 0, 0x16, 4, 0, 0x00, 0x7c, 0, 0, 0x17, 8, 0, 3, 0, 0, 0, 4, 0, 0, 0,
        ]);
        assert_eq!(wire(e.bind(11)), [0, 1, 0, 0xa2, 0, 15, 0, 0x10, 8, 0, 3, 0, 0, 0, 4, 0, 0, 0, 0x11, 1, 0, 11]);
        assert_eq!(e.link("cell0", 1).join(" "), "link add cell0 link mhi_hwip0 type rmnet mux_id 1");
        assert_eq!(e.mtu(1500, &n.0), 1500);
        // whatever it answers is taken, as before
        assert!(e.agreed(&answer(8)).is_ok());
    }

    fn answer(p: u32) -> QmiMsg {
        QmiMsg::decode(&qmi_encode(QMI_RESPONSE, 1, 0x20, &[tlv(2, &[0; 4]), tlv_u32(0x12, p), tlv_u32(0x13, p)])).unwrap()
    }

    #[test]
    fn a_modem_in_the_soc() {
        let n = Net::new("ipa", &["rmnet_ipa0", "wlan0"]);
        // no pipe numbers from the driver: the port isn't opened
        assert_eq!(find(&n.0, &Value::Null).unwrap().open_port(), None);
        n.put("rmnet_ipa0/device/modem/tx_endpoint_id", "2\n");
        n.put("rmnet_ipa0/device/modem/rx_endpoint_id", "10\n");
        n.put("rmnet_ipa0/mtu", "1500\n");
        n.put("rmnet_ipa0/flags", "0x80\n");
        assert!(!find(&n.0, &Value::Null).unwrap().up(&n.0));
        n.put("rmnet_ipa0/flags", "0x81\n");
        assert!(find(&n.0, &Value::Null).unwrap().up(&n.0));
        assert!(said_embedded(&json!({"type": "embedded"})) && said_embedded(&json!({"type": 4})) && !said_embedded(&Value::Null));
        let e = find(&n.0, &Value::Null).unwrap();
        assert_eq!(wire(e.open_port().unwrap())[10..], [1, 4, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 10, 0, 0, 0]);
        let (msg, t) = e.data_format();
        assert_eq!(msg, 0x20);
        assert_eq!(t[2..], [tlv_u32(0x12, 8), tlv_u32(0x13, 8), tlv_u32(0x15, 10), tlv_u32(0x16, 8192), tlv(0x17, &[4, 0, 0, 0, 1, 0, 0, 0])]);
        assert_eq!(e.bind(1).1[0], tlv(0x10, &[4, 0, 0, 0, 1, 0, 0, 0]));
        assert!(e.link("cell0", 1).join(" ").ends_with("mux_id 1 ingress-deaggregation on ingress-mapv4-checksum on egress-mapv4-checksum on"));
        assert_eq!((e.mtu(1500, &n.0), e.mtu(1430, &n.0)), (1492, 1430));
        assert!(e.agreed(&answer(8)).is_ok());
        assert!(e.agreed(&answer(5)).is_err());
    }

    #[test]
    fn no_device_no_endpoint() {
        let n = Net::new("none", &["wlan0"]);
        assert!(find(&n.0, &Value::Null).is_err());
        // saying it doesn't make it be there
        assert!(find(&n.0, &json!({"device": "rmnet_ipa0", "type": "embedded"})).is_err());
        let n = Net::new("off", &["rmnet_ipa0"]);
        assert!(find(&n.0, &json!(false)).is_err());
    }

    #[test]
    fn the_port_says_otherwise() {
        let n = Net::new("said", &["rmnet_ipa0", "rmnet7"]);
        let e = find(&n.0, &json!({"rx": 5, "tx": 6, "qmap": 1, "datagrams": 1, "bytes": 2048})).unwrap();
        assert_eq!((e.pipes, e.qmap, e.datagrams, e.bytes), (Some((5, 6)), QMAP, 1, 2048));
        let e = find(&n.0, &json!({"device": "rmnet7", "type": "embedded", "interface": 2})).unwrap();
        assert_eq!((e.dev.as_str(), e.kind, e.iface), ("rmnet7", EP_EMBEDDED, 2));
        for bad in [json!({"device": "rmnet7"}), json!({"type": "usb"}), json!({"qmap": 5})] {
            assert!(find(&n.0, &bad).is_err(), "{bad}");
        }
    }
}
