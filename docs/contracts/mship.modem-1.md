# mship.modem 1.x

The phone's modem for the guest's own, unmodified radio stack: SIM, network registration, signal, calls, SMS,
mobile data. The guest sees the modem Android's emulators are built against (the Cuttlefish modem simulator's AT
dialect) with the phone's real network behind it. The host keeps what the modem needs to live (its firmware, its
remote file system and NV, the SIM's provisioning, the data path), talks to it over QMI, and makes the data calls
itself, so their packets reach the guest's data NIC. Handle `modem:0` (group `cellular`), exclusive: while a VM
holds it, the host has no mobile data.

- **Works:** with the stock Cuttlefish RIL in PixelOS on the nio (LTE): registration, signal, operator, mobile data
  (IPv4) on the VM's NIC, SMS both ways, call signalling both ways. The group can be lent and taken back while the VM
  runs. With Android 17's radio HAL in PixelOS 17 on the polaris (LTE, a modem inside the SoC: QMI over QRTR, data through
  the IPA): SIM, registration, mobile data (IPv4), SMS both ways with umlauts, in several parts and with delivery reports,
  an SMS that arrives while no VM holds the modem, taking it back and lending it again to the running VM.
- **Needs work:**
  - Android 17's radio HAL: calls work both ways (polaris); hanging up before the answer, a second call and emergency calls are untested. It has one data call at a time (no MMS on an APN of its own while another
    is up), and its network type list and an operator search don't work in the HAL itself.
  - Android 17's radio HAL waits 3 s for the network to take an SMS. On a network slower than that Android shows it as not
    sent although it may have gone out. Sent again within 2 minutes, the same text to the same number isn't sent twice: the
    guest gets the first one's reference (unit tested, not seen on a phone). A long SMS sent again by its user does go out
    twice: its parts get a new common reference, and parts of two sendings don't make a whole at the receiver.
  - That HAL then connects anew, and ends itself (init starts it again) if its setup isn't answered within 3 s. While the SMS
    is still open the setup commands that reach the modem (`ATE0Q0V1`, `AT+CMEE=1`, `AT+CFUN?`) are answered from what the modem has
    confirmed since its AT port was opened; the service asks it for all three at that moment (replayed on a PC with the HAL's code, not
    seen on a phone). After a restart of the modem under a running VM the radio may not be on yet when it asks: then `AT+CFUN?` stays
    unconfirmed, and the HAL can still end itself, until something asks again.
  - When the service restarts or crashes under a running VM, systemd keeps the connection of Android 17's radio HAL for it
    (`FileDescriptorStoreMax=`): an open command gets an error, and the VM is lent the modem again. An SMS open at that moment
    may have gone out although Android shows it as not sent. If another VM is lent the modem instead, the first one keeps its
    connection and sees an empty slot. The VM's data calls are set up again as soon as the modem is registered, tried every
    10 s; the HAL can't be told of a call's end, so the VM keeps the address it has, translated to the network's new one
    (SNAT). Connections that were open end: the far side knows the old address. Tested on a PC: the store with systemd, the
    translation with real packets, the rest by unit tests; nothing of it was seen on a phone.
  - After `systemctl stop` and `start`, and after an update from a version without this, the VM has no modem until its flight
    mode is switched on and off, or the VM restarts. The VM's page says so after a minute (see State).
  - At each opening of an AT port the service's first question is `AT+CFUN?`, and an answer without `+CFUN:` is taken for one
    from before (polaris' modem gives such an `OK`). An old `+CFUN:` would not be recognised.
  - The nio is untested with PixelOS 17, and with AT commands passed on one at a time and delivery reports, both of which the service does for every phone.
  - IPv6 and several simultaneous data calls (Android's IMS and MMS APNs) are untested; only IPv4 is routed.
  - The guest's RIL never tells the modem when a data call ends (Cuttlefish's RIL only takes its interface down),
    so a call lives until the guest dials again (reused) or the handle is released.
  - A modem inside the SoC is offered only if it also has an AT port (`/dev/wwan*at*`). A suspend while it is
    lent is untested there.
  - Cell broadcast (emergency alerts) doesn't reach a VM: its channels are accepted and nothing is delivered.
  - A modem that stopped answering is found and reported: unit tested, not seen on a phone.
  - Cell bandwidth and frequency range in `%CGFPCCFG` are not reported (0); cell info lists are the RIL's own.
- **State** (`state <vm>`): `lent` until the modem is up and the guest's radio stack has the AT channel open, `ready` then,
  `working` once the modem answered a command of the guest's since the attach, or a data call is up (it says which). Back to
  `lent`, with that reason, while the modem doesn't answer; the handle is then absent.
  `lent` without the guest's radio carries `lost`, the text for the user if it was connected before; not while the modem is
  known to have its radio off (flight mode). The service logs once per incident that the radio is missing for 60 s.
- **Not implemented:**
  - Voice audio: calls are signalled, but the speech path needs the host kernel's voice stack: the vocoder runs on
    the SM8250's ADSP and the SDX55 exchanges speech frames with it over PCIe (a shared mailbox, `voice_mhi`),
    steered over an ADSP-to-SDX55 IPC link (MHI satellite channels). None of that exists in mainline; plan in
    `devices/nio/docs/voice.md`.
  - A slot on `efi-virt-arm64` (its guests, ModemManager, need a transport).

## Guest view
- **Control:** an AT command channel (the platform says which; `cuttlefish-arm64`: a vsock stream to the host,
  port 9600, the port Cuttlefish's RIL finds in `androidboot.modem_simulator_ports`) speaking the dialect of
  Cuttlefish's modem simulator (`device/google/cuttlefish/host/commands/modem_simulator`), so the stock
  Cuttlefish RIL works unchanged:
  - **Lines (1.1):** a command ends with CR. Every line to the guest, answers and unsolicited results alike, ends with one
    CR: no LF, nothing in front, no empty lines (not V.250's CR LF). The SMS prompt is `> ` and CR. Values have no
    quotes, except where given below. Final results are `OK` and `+CME ERROR: <n>` with an `<n>` the simulator has: an
    `ERROR` or another code of the modem's arrives as 4, its `NO CARRIER`, `BUSY` and `NO ANSWER` as 30. Android 17's
    radio HAL (goldfish) takes nothing else and hangs on an answer it doesn't know; Android 16's RIL takes both forms.
  - **Two radio stacks (1.1):** the simulator's dialect is read in two ways. A guest that sends `AT+CEREG=<n>` is Android
    17's radio HAL (the older RIL never does) and gets: the technology in `+CTEC` as a bit (LTE 32, not 5) and in `%CGFPCCFG` as an index (LTE 5, not 32); on connecting
    `+CFUN: 0` and `+CFUN: 1` (look at the SIM again), then registration, technology and signal unasked, and those again
    after `AT+CFUN=1`; a data call by `AT+CGDCONT` and `AT+CGCONTRDP=<cid>` alone, answered with the APN in
    quotes and one DNS server, or with an error: a second APN beside an active
    one, the APN `ims`, or a call that isn't up after 2 s (the next try gets it).
  - **Network, from the modem's state:** `AT+CSQ` (the simulator's 22 values: GSM, LTE RSSI/RSRP/RSRQ/RSSNR,
    WCDMA, NR SS-RSRP/RSRQ/SINR; INT_MAX = not available), `AT+CTEC?` / `=?` / `=<current>,<preferred mask>`
    (technology index: 0 GSM, 1 WCDMA, 5 LTE, 6 NR; setting the mask sets the modem's mode preference),
    `AT+CREG` / `+CGREG` / `+CEREG` (`?` and `=<n>`; with n=2 `<stat>,"<lac/tac>","<cell>",<AcT>`, AcT 3 GSM,
    6 WCDMA, 7 LTE, 11 NR), `AT+COPS?` (`0,2,<numeric>`, without service
    `0,0,0`) and the simulator's three-format query (long, short, numeric; without service `+CME ERROR: 30`).
  - **Identity:** `AT+CICCID` (the card's ICCID), `AT+CGSN` and `AT+CGSN=2` (the modem's IMEI).
  - **Unsolicited, on change:** `+CREG:` / `+CGREG:` / `+CEREG:` (per their `<n>`), `+CTEC: <technology>`,
    `+CSQ:` (signal: the modem reports crossings of thresholds around Android's signal levels),
    `%CGFPCCFG: <status>,<bandwidth>,<technology>,<frequency range>,<cid>` per active data call (status 1 the
    serving cell; with an NR leg next to LTE, EN-DC / 5G NSA, a second line with status 2 and technology NR;
    bandwidth and frequency range 0 = unknown).
  - **SMS:** incoming SMS arrive as `+CMT: 0` (as the simulator, no length) and the PDU (empty SMSC address `00`, then the TPDU);
    `AT+CNMA` (or `=1`) acknowledges, `AT+CNMA=2` refuses (the network retries later). `AT+CNMI` is answered
    `OK` (delivery is always on). Sending is standard (`AT+CMGS`, PDU up to Ctrl-Z or ESC). The delivery report a sent SMS asked for
    arrives as `+CDS: <length of the TPDU>` and its PDU, in the same form; it needs no acknowledgement. An SMS that arrives while no VM holds the modem is refused,
    so the network keeps it and delivers it later (when is the network's choice; about 5 minutes on the one tried).
  - **Calls:** `RING` at every change of a call (look at the calls again), also when the guest's own call rings at the other
    end and is answered there; the guest lists calls with `AT+CLCC` (voice calls only), answers with `ATA`, dials with
    `ATD<number>;`, hangs up with `ATH` / `AT+CHLD`. Android 17's radio HAL gets the `OK` to its `ATD` as soon as the modem has the call.
    A call that is hung up is looked for in the modem's own list until it is gone, and ended by its id meanwhile (QMI), then with
    `AT+CHUP` if it is the only one; as long as it lives `AT+CLCC` lists it, and the service's log says so. No other call is ended.
    If the modem hasn't answered `AT+CLCC` after 1.5 s and has no call (QMI), it is answered `OK`, an empty list. The list
    carries the caller's number as the modem gives it; a number that is withheld or unavailable is empty, with type 128.
    The service's log says whether an incoming call's number is there, withheld or unavailable, and what the network says
    about diversions; never the number.
  - **Data calls are the host's.** `AT+CGDCONT=<cid>,"<type>","<apn>",...` defines a context (the host keeps it;
    the modem's own profiles are not touched). `ATD*99***<n>#` starts the context defined last (the simulator's
    RIL dials 1 for it), `AT+CGACT=1,<cid>...` the named ones: answered `OK` or an error, never `CONNECT`.
    `AT+CGACT=1,0` is `OK` and does nothing; `AT+CGACT=0[,<cid>...]` ends the guest's calls; `AT+CGDATA` is an
    error. `AT+CGACT?` lists the active ones, `AT+CGDCONT?` gives an active context's address as
    `"<address>/<prefix length>"`, `AT+CGCONTRDP=<cid>` its gateway and DNS servers (space separated).
  - **Everything else** is standard 3GPP TS 27.007 / 27.005 / V.250 as the phone's modem implements it (SIM access
    and PIN, call control, DTMF, USSD, supplementary services, SMS sending, network selection, radio power).
- **Data:** one network device (the platform says which; `cuttlefish-arm64`: eth0, the guest's
  `buried_eth0`). A data call's address is the guest's on that device; its packets go to the mobile network and
  back without NAT (but for a call kept over a restart of the service, see Needs work). The guest configures the address itself (from the context answers above); the host answers
  ARP for every address on that link, so a gateway, any or none, works. IPv4 in 1.0.
- **No negotiation message:** the AT channel has no hello. Major and minor versions are pinned by the manifest
  slot.

## Caps
`at` (`cuttlefish-modem-simulator`), `data` (`ipv4`), `slots` (SIM slots), `voice` (`signalling`: no speech path, see Not implemented),
`sms` (`3gpp`), `nr` (`nsa`).

## Attached / empty
- **Empty:** the guest talks to a modem without a SIM card and without service: network queries answer "not
  registered", SIM commands `+CME ERROR: 10`, dialing `+CME ERROR: 30`, `AT+CGSN=2` 15 zeros, settings `OK` (Android: radio on, no SIM;
  nothing retries).
- **Attach:** the guest's connection is closed once, so its stack reconnects and initializes the modem itself
  (fresh on attach: no call, no data call of the guest's; the modem's own state, registration and SIM stay as
  they are).
- **Asleep:** the channel stays open while the VM is suspended. An incoming call or SMS wakes the VM (`vm.wake`, reason `call`; data for it:
  `network`), its lines wait in the channel. Not implemented: they wait until something else wakes the VM. Whether the modem wakes the
  phone: the handle's `wake` ([hardware-handles.md §2c](../hardware-handles.md#2c-what-wakes-the-phone)).
- **Release (any reason):** every call is hung up (`AT+CHUP`) and looked for until it is gone, the radio is switched on again (`AT+CFUN=1`: a guest
  may have turned it off; not where the modem may not be online, see `power.rs`), the guest's data calls end, the guest's connection is closed and the slot is empty.
  Packets in flight are lost; nothing the guest started completes.
- **Host default afterwards:** the host's own mobile data comes back (if enabled).
- The SIM's provisioning, the modem's power and its recovery, its SMS routing and its voice domain (circuit
  switched preferred: no IMS) are never the guest's.

**History:** 1.0 (2026.1) initial. 1.1 (2026.1): how lines end, `AT+CGSN=2`, `RING` when a call ended, `+CMT: 0`, Android 17's radio HAL.

**Implementation:** `mship-modem` (`crates/mship-devices/src/bin/modem`, `mship-modem.service`):
- `main.rs`: an external modem's QRTR TFTP service (`/lib/firmware/qcom/sdx55m`, `/var/lib/mothership/modem/readwrite`),
  NV write-back from the kernel's Sahara dumps to `mdm1m9kefs1`/`2` (originals kept in
  `/var/lib/mothership/modem/efs-backup`), SIM provisioning and ICCID (QMI UIM), IMEI (DMS), incoming SMS (WMS:
  transfer routes, acks), call events (VOICE), voice domain CS preferred (NAS, until the modem's next power cycle),
  the host's data (`cell0`, QMI WDS on QMAP mux 1, metric 700), a VM's data calls as WDS sessions by APN on mux
  10+cid (`cellvm<cid>`), routed in the kernel to the VM's `cellular` interface (vm.json `"network"`, `crates/mship-core/src/vmnet.rs`) (policy routing, proxy ARP, forwarding chain
  `MSHIP_CELL` kept ahead of `mship-vm-net`'s).
- `nas.rs`: the network from QMI NAS (serving system, signal info with thresholds, PLMN names).
- `endpoint.rs`: the data endpoint, found by its network device: `mhi_hwip0` (PCIe, QMAP) or `rmnet_ipa0` (embedded, QMAPv4
  with checksum headers; a session's MTU is at most 1492). Without one the modem is sent no data setup.
- `power.rs`: the radio switched on once per start of the modem, if the port says so (device.json `modem.online`). A modem
  inside the SoC goes online only while its data endpoint is there and up: it crashes otherwise. That holds for a guest's
  `AT+CFUN=1` too, which is then an error.
- `health.rs`: after 3 requests in a row without an answer nothing more is sent, and one probe decides within 10 s whether the
  modem is dead. It is back when it says anything, or when its services come back.
- `radio.rs`: the dialect (pure: commands to answers / modem pass-through, state changes to unsolicited results,
  the empty slot).
- `at.rs`: transport (vsock guests, the modem's WWAN AT port; of several the first that answers `AT`).

Control socket `/run/mothership/modem.sock` (`attach <vm>`, `detach <vm> [reason]`, `status` with the network
summary, `error` while the modem doesn't answer, `radio_off` with why the radio stays off, `data_path`; `calls`: how many there are, only asks; `end-calls`: ends every call), mothershipd group `cellular` (lent while the VM runs). Kernel side (nio): `devices/nio/kernel/patches/0025`-
`0027` (MHI for a flashless SDX55, the Sahara image and EFS server), policy routing in the host config. Bring-up
notes: `devices/nio/firmware/nio-sdx55m/README.md`.
