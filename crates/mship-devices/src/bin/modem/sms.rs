//! SMS as QMI WMS delivers them: incoming messages and delivery reports, for the guest as `+CMT` / `+CDS`. A modem gives
//! them to WMS clients only, also when it has an AT port. A guest's `AT+CNMA` acknowledges either.
//!
//! Messages and TLVs: libqmi data/qmi-service-wms.json. Numbers and texts are never logged.

use mship_devices::qrtr::{tlv, tlv_u8};

/// WMS Set Routes (0x0032): every point-to-point class is transferred to us, not stored, and we acknowledge it. Delivery
/// reports have no class but a switch of their own (0x10).
pub fn routes(reports: bool) -> Vec<Vec<u8>> {
    // message type (0 point-to-point), class (0-3, 4 none), storage (0xff none), action (2 transfer only)
    let mut list = 5u16.to_le_bytes().to_vec();
    for class in 0..5u8 {
        list.extend_from_slice(&[0, class, 0xff, 2]);
    }
    let mut t = vec![tlv(0x01, &list)];
    if reports {
        t.push(tlv_u8(0x10, 1));
    }
    t
}

/// A message WMS transferred: an SMS-DELIVER or an SMS-STATUS-REPORT.
#[derive(Debug, PartialEq, Eq)]
pub struct Incoming {
    pub must_ack: bool,
    pub txn: u32,
    /// without an SMSC address in front
    pub tpdu: Vec<u8>,
}

impl Incoming {
    /// WMS event report (0x0001) TLV 0x11: ack indicator u8 (0: we must), transaction id u32, format u8, length u16, TPDU.
    pub fn parse(v: &[u8]) -> Option<Self> {
        let txn = u32::from_le_bytes(v.get(1..5)?.try_into().ok()?);
        let len = u16::from_le_bytes(v.get(6..8)?.try_into().ok()?) as usize;
        Some(Self { must_ack: v[0] == 0, txn, tpdu: v.get(8..8 + len)?.to_vec() })
    }

    /// A delivery report (TP-MTI 2, 23.040 9.2.3.1)?
    pub fn report(&self) -> bool {
        self.tpdu.first().is_some_and(|b| b & 3 == 2)
    }

    /// For the guest: the PDU gets an empty SMSC address. `+CDS` has the TPDU's length, as in 27.005 and the simulator.
    pub fn line(&self) -> Option<String> {
        if !self.report() {
            return crate::radio::cmt(&self.tpdu);
        }
        let hex: String = self.tpdu.iter().map(|b| format!("{b:02X}")).collect();
        Some(format!("+CDS: {}\r\n00{hex}", self.tpdu.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mship_devices::qrtr::{QMI_INDICATION, QmiMsg, qmi_encode};

    // From +15550100, 2026-12-13 12:00.
    /// "Grüße ÄÖÜ" in the GSM alphabet
    const UMLAUTS: &str = "040891515510000000622131210000040947B9DF53066DB95E";
    /// UCS-2, with a character of two units
    const UCS2: &str = "040891515510000008622131210000040E017D006C007501650020D83DDE42";
    /// part 1 of 2 (reference 0x42): "Teil ", and three octets of data
    const PART: &str = "440891515510000000622131210000040C050003420201A8E5341B04";
    const PART_DATA: &str = "44089151551000000462213121000004090500034202010102FF";
    /// the report for reference 42: delivered
    const REPORT: &str = "062A0891515510006221312100000462213121001004" /* + TP-Status */;

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
    }

    /// The TLV of an event report with this TPDU.
    fn event(ack: u8, tpdu: &[u8]) -> Vec<u8> {
        [&[ack, 0x2a, 1, 0, 0, 6][..], &(tpdu.len() as u16).to_le_bytes(), tpdu].concat()
    }

    /// What the guest reads for an indication.
    fn wire(tpdu: &[u8]) -> String {
        let m = QmiMsg::decode(&qmi_encode(QMI_INDICATION, 0, 0x0001, &[tlv(0x11, &event(0, tpdu)), tlv_u8(0x12, 1)])).unwrap();
        let i = Incoming::parse(&m.tlvs[&0x11]).unwrap();
        assert_eq!((i.must_ack, i.txn), (true, 0x12a));
        String::from_utf8(crate::radio::wire(&i.line().unwrap())).unwrap()
    }

    #[test]
    fn messages() {
        for pdu in [UMLAUTS, UCS2, PART, PART_DATA] {
            assert_eq!(wire(&bytes(pdu)), format!("+CMT: 0\r00{pdu}\r"));
        }
        // the longest user data
        let long = [&bytes(PART_DATA)[..16], &[140, 5, 0, 3, 0x42, 2, 1], &[0xff; 134]].concat();
        assert_eq!(wire(&long).len(), "+CMT: 0\r00\r".len() + 2 * 157);
    }

    #[test]
    fn delivery_reports() {
        for status in ["00", "30", "46"] { // delivered, still trying, expired
            let pdu = format!("{REPORT}{status}");
            assert_eq!(wire(&bytes(&pdu)), format!("+CDS: 23\r00{pdu}\r"));
        }
    }

    #[test]
    fn cut_short() {
        let v = event(1, &bytes(UMLAUTS));
        assert!(!Incoming::parse(&v).unwrap().must_ack);
        for n in 0..v.len() {
            assert_eq!(Incoming::parse(&v[..n]), None, "{n}");
        }
        assert_eq!(Incoming::parse(&event(0, &[])).unwrap().line(), None);
    }

    #[test]
    fn route_list() {
        let list = [1, 22, 0, 5, 0, 0, 0, 0xff, 2, 0, 1, 0xff, 2, 0, 2, 0xff, 2, 0, 3, 0xff, 2, 0, 4, 0xff, 2];
        assert_eq!(routes(true), [list.to_vec(), vec![0x10, 1, 0, 1]]);
        assert_eq!(routes(false), [list.to_vec()]);
    }
}
