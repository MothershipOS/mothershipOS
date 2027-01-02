# What the GTK shell could do

Every function of `mship-shell`, the screen before `crates/mship-home`: ticked where mship-home has it, else named as missing.

A line reads: `- [ ] what is seen or done | op / topic, fields, values | source | notes`.
Sources are files of its `src` unless a path is given (`file:line` as of the commit that added this file, 0cc39aa).
`-` means no mothershipd op (done locally or by the UI alone).
`BUG:` is what the GTK shell does wrong: have the function, not the fault.

## Home (the shell's first page)

- [x] Large clock | `region.status` `clock24`: true `%H:%M`, false `%-I:%M %p` | main.rs:360 | redrawn at each new minute and at least every 10 s (main.rs:332); not while unseen. BUG: `clock24` is read once at start and on the Region page; new: ui/home.rs status line: small, top right of every screen, not large; 12 h without AM/PM; `region.status` asked on connecting, on becoming seen and after a change
- [x] Date, then battery `87%`, with ` ⚡` while charging | topic `host` `battery.present/capacity/status="Charging"` | main.rs:362,374 | `%A %-d %B`; no battery: date alone; new: battery and bolt in the status line (ui/home.rs), the date beside the battery in the power sheet (ui/power.rs)
- [x] "Phone" row with one line of state, opens the Phone page | topic `host` | main.rs:218,397 | parts joined ` · `: battery %, Wi-Fi, CPU mode; `…` until known; new: ui/home.rs: the status line and the settings button instead of a row; the line under the title says how many VMs run
- [x] Wi-Fi in that line: `Wi-Fi lent to <name>` / SSID / `Wi-Fi <state>` / `Wi-Fi off` | `host.wifi.owner!="host"`, `.owner_name`, `.state="connected"`, `.ssid`, `.radio` | main.rs:382 | connected without SSID: `Wi-Fi`; new: ui/pages/phone.rs Wi-Fi tile (`<name> has it`, SSID, `not connected`, `off`); bars in the status line (ui/home.rs)
- [x] CPU mode in that line: Cool / Balanced / Performance / Custom, plus ` (throttling)` | `host.cpu.profile`, `.throttled` | main.rs:390 | no profile: Custom; new: ui/pages/phone.rs Performance tile: `Fast` for performance, `slowed down` when throttling
- [x] Every VM's folder is listed with its name, broken ones too | topic `vms` | main.rs:413 | order: running first, then those with vm.json, then by id; new: ui/home.rs, model.rs; on purpose ordered by folder, broken ones last, so that a pill stays where it is
- [x] VM icon: phone or computer | `VmInfo.manifest` | main.rs:430 | BUG: the VM's page decides by other rules (vm.json `kind="android"` or id `pixelos`, vm.rs:302); new: icons.rs: the VM's own picture (user's, store's, folder's), else a drawn one; the same on its page
- [x] VM state `starting…` / `stopping…` / `repairing…` / `removing…` | `VmInfo.busy` + `…` | main.rs:420 | wins over every other state; new: ui/pill.rs
- [x] VM state `asleep · a key or the mouse wakes it` | topic `power` `participants[vm].state="suspended"` and running | main.rs:418,422 | new: ui/pill.rs: `asleep` with a moon; what wakes it isn't said
- [x] VM state `running · has the screen` / `running` / `stopped` | topic `handover` `holders.display` = `/var/lib/mothership/vms/<id>` | main.rs:424 | new: ui/pill.rs: `on the screen` / `running` / `off`
- [x] ` · something stopped working: tap for more` on a running VM | `handover.states[group]` with `trouble` and `vm` = it | main.rs:429 | new: ui/pill.rs: `<label> trouble`; why is on its page
- [x] Tap a VM: its page (broken ones too, to remove them) | - | main.rs:431 | new: ui/pill.rs: the pill or its edit drop opens its sheet (ui/vmpage.rs)
- [x] Start a stopped VM from the list | `vm.start vm=<id>` | main.rs:454,460 | toast `Starting <name>…`; hidden while busy; VMs run side by side; new: ui/pill.rs play drop; no toast, the pill says `starting…`
- [x] Show a running VM from the list | `vm.show vm=<id>`, answer `message?` | main.rs:451,465 | a message becomes a toast; new: ui/pill.rs show drop, ui/mod.rs
- [x] Stop a running or sleeping VM from the list | `vm.stop vm=<id>` | main.rs:449,452,474 | toast `Stopping <name>…`, no question asked. BUG: Show and Stop stay while the VM is `stopping`; new: ui/pill.rs stop drop; on purpose asks `Stop?` first; no toast, the pill says `stopping…`
- [x] Wake a sleeping VM from the list | `vm.wake vm=<id> reason="user"` | main.rs:448,479 | toast `Waking <name>…`; new: show on a sleeping pill wakes it first (ui/mod.rs); its sheet has Wake
- [x] Hint: tap a VM for its page; `Holding the <key> for N s returns here.` | - (`mship_core::device::home_key_name`, `home_hold_s`) | main.rs:228 | key: `assist key` N=3, or `volume up and down keys` N=1, or `key <n>`; no sentence without a key; new: ui/mod.rs says how to come back at the first Show, ui/vmpage.rs on a running VM's sheet; no hint about tapping, the pill has an edit drop
- [x] Without mothershipd: `mothershipd is not running` / `VMs cannot be started or shown` | - | main.rs:409 | only when no `vms` was ever received and not connected; new: ui/home.rs: `mothershipd isn't running`
- [x] Field `Find VMs to install`: Enter opens the store searched for it, field cleared | - | main.rs:230 | not focused when the page appears (keyboard would cover it); new: ui/add.rs: `search the store` in the + sheet
- [x] "VM store" row: `find, install and update VMs` / `1 update available` / `N updates available` | `store.status` `updates.len()` | main.rs:241,347; store.rs:31 | asked every 60 s and on becoming seen; errors silent; new: ui/add.rs `VM store` row; the count also under the title and on the Phone page; asked on connecting, each minute and on opening +
- [x] Power key held: dialog "Power" with Cancel, Restart, Power off | topic `keys` `power_menu` (a counter; a rise opens it) | main.rs:291,590 | body `These VMs are shut down first: a, b.` or empty; one at a time; only the whole shell, not `--page`; new: ui/power.rs, the Phone sheet; no Cancel button: a tap beside it, a pull down or Back

## Phone page

- [x] "Performance": `CPU, memory, GPU, power, temperatures; CPU mode` | - | settings.rs:38 | new: ui/pages/phone.rs, a tile with mode and temperature
- [x] Connections: "Wi-Fi" `networks`, "Bluetooth" `devices, pairing`, "SSH" `remote login` | - | settings.rs:40 | new: ui/pages/phone.rs: Wi-Fi and Bluetooth tiles, SSH row
- [x] Device: "Battery" `charging, charge limit`, "Display" `brightness, scale, screen & sleep`, "Region & time" `country (Wi-Fi rules), time zone, clock` | - | settings.rs:46 | shown also without that hardware; new: ui/pages/phone.rs: Battery tile, Display and Region & time rows; without a battery no tile
- [x] "Self check": `is everything there to install and run VMs` | - | settings.rs:52 | new: ui/pages/phone.rs
- [x] "Hardware" overview (own section below) | topics `handover`, `handles`, `vms` | settings.rs:54,75 | new: ui/pages/phone.rs
- [x] "Terminal": `host shell` | - | settings.rs:56 | new: ui/pages/phone.rs
- [x] "About": `system information` | - | settings.rs:59 | new: ui/pages/phone.rs
- [x] "Power" row `running VMs are shut down first` with Restart and Power off (own section below) | - | settings.rs:61 | new: ui/pages/phone.rs: a Power button that opens the Phone sheet (ui/power.rs)

## Performance

- [x] "CPU mode" row `Cool / Balanced / Performance, clocks per core cluster` opens CPU & performance | - | system.rs:162 | new: ui/pages/performance.rs, the mode is chosen on the page itself
- [x] Says: updated every 2 s, graphs show the last 2 minutes, each VM's use is on its page | - | system.rs:170 | 60 samples (ui.rs:113); sampled only while page is open and shell seen; new: gauge.rs, CPU, memory and GPU 30 times a second (`[graph]` in theme.toml), power, network and storage 4 times, processes and sensors every 2 s, the last 10 s; only while a curve is seen
- [x] CPU total `N %` with graph 0..100 | - (`/proc/stat`: busy = total - idle - iowait) | system.rs:18,224 | `…` until the second sample; new: ui/pages/performance.rs
- [x] Each cluster's clock `A55 1.80 GHz · A77 … · prime …` | - (`cpuN/cpufreq/scaling_cur_freq`, first CPU of the cluster) | system.rs:222 | `prime`: 3+ clusters, the last one, at most 2 CPUs; new: ui/pages/performance.rs
- [x] Load bar and number per core, grouped by cluster (name under its first core) | - | system.rs:141,226 | no `%` sign on the numbers; new: ui/pages/performance.rs, the name is centred under its cluster
- [x] Memory `X.X of Y.Y GB`, `available A GB · swap s of S GB`, graph | - (`/proc/meminfo`; used = MemTotal - MemAvailable; GB = kB/1048576) | system.rs:231 | graph top = total; new: ui/pages/performance.rs
- [x] `GPU (Adreno NNN)` load `N %`, clock `F MHz`, graph 0..100 | `resources` `gpu_ns`, `t`: delta/dt, capped 100; clock from `/sys/class/devfreq/*.gpu/cur_freq` | system.rs:188 | name falls back to `GPU`; needs two answers; errors silent; new: ui/pages/performance.rs; counted by mothershipd (topic `meter`), an older one is asked every 2 s and the card says so
- [x] Battery power `N.N W`, `charging` / `from the battery`, graph (own scale) | - (`power_supply` Battery `power_now` µW absolute, `current_now` > 0 = charging) | system.rs:237 | no battery: 0.0 W; new: ui/pages/performance.rs; no battery: no card
- [x] Temperatures `CPU n °C · GPU n °C · video n °C · battery n °C` | - (thermal zones, highest per type prefix, only -40..150 °C) | system.rs:87,241 | missing kinds left out; new: ui/pages/performance.rs, a row each
- [x] Network (Wi-Fi + USB): total rate, `↓ rx · ↑ tx`, graph | - (`/proc/net/dev`: the Wi-Fi interface and `usb0`) | system.rs:45,244 | units B/s, KB/s, MB/s, GB/s in 1000s; one decimal, none for B/s (ui.rs:199); new: ui/pages/performance.rs
- [x] Storage: total rate, `read r · write w`, graph | - (`/proc/diskstats`, whole `sdX` disks, sectors x 512) | system.rs:60,246 | new: ui/pages/performance.rs
- [x] "Video decoder (Venus)" `core clock N MHz` | `resources` `venus_hz` / 1e6 | system.rs:192 | `…` while 0. BUG: keeps the last clock when it returns to 0; shown on phones without Venus; new: ui/pages/performance.rs, `idle` at 0, no row without a decoder
- [x] Top 6 processes, "% of one core": name, `N % · pid P`, busiest first | - (`/proc/<pid>/stat` utime+stime / CLK_TCK / dt) | system.rs:180,249 | new: ui/pages/performance.rs

## CPU & performance (from Performance)

- [x] Mode: Cool, Balanced, Performance, Custom | `cpu.profile name="cool"/"balanced"/"performance"` | settings.rs:523,559 | choosing Custom sends nothing. BUG: it then shows Custom until the next update; new: ui/pages/performance.rs; Custom is only offered while it is set
- [x] Text for the mode: Cool "Coolest and longest battery: lower clocks, ramps up only under heavy load and drops back quickly; slows down further above 70 °C." Balanced "Scales with the load, prime core a little below its top clock; slows down above 80 °C." Performance "Every core at full clock all the time. Runs hot: only the kernel slows it down, at 90 °C." Custom "Set per cluster below; no temperature limit." | `CpuStatus.profile` | settings.rs:450 | BUG: "no temperature limit" is wrong, `cpu.set` keeps the former mode's limit; new: ui/pages/performance.rs, own shorter texts, true for Custom
- [x] ` Throttling now: N °C.` after that text | `.throttled`, `.hottest` | settings.rs:482 | new: ui/pages/performance.rs
- [x] A group per cluster: `Efficiency cores (A55 ×4)`, `Performance cores (A77 ×3)`, `Prime core (A77)`, `Cores (..)` | - (`mship_core::device::clusters`, `cluster_label`) | settings.rs:530 | slowest first; none: only mode and temperatures; new: ui/pages/performance.rs, behind "Details"
- [x] Current frequency `X  (hardware min – max)` | `policies[].cur, hw_min, hw_max` kHz | settings.rs:488 | >= 1000000 kHz `%.2f GHz`, else whole MHz (ui.rs:195); new: ui/pages/performance.rs
- [x] Governor of a cluster, from those it has | `cpu.set policy="policyN" governor=<g> max_khz=<current choice>` | settings.rs:536,572 | makes the mode Custom; new: ui/pages/performance.rs
- [x] Maximum frequency of a cluster, from its table | `cpu.set` same fields, `max_khz` from `policies[].freqs` | settings.rs:538,572 | BUG: shows the CPU guard's lowered cap while throttling, and changing the governor saves that cap as the user's; new: ui/pages/performance.rs, keeps the user's cap (`policies[].set_max`), not the guard's
- [x] Temperatures: one row per zone group, e.g. `CPU 0`, `GPUSS`, `N °C` | `temps{zone:°C}`, grouped by the text before the first `-`, highest | settings.rs:506 | cpu first, then by name (`10` sorts before `2`); new: ui/pages/performance.rs, in number order
- [x] Live while open | `cpu.status` once, then subscribe topic `cpu` (mothershipd reads it every 4 s), unsubscribe on leaving | settings.rs:579 | new: ui/pages/performance.rs

## Power votes (diagnostic, from About)

- [x] Raw table, monospace, selectable: `sleep ALLOWED/BLOCKED` and a `blocker` line each | topic `power` and `power.get` `sleep.allowed, .blockers` | system.rs:282 | title of the group `mship.power`, "mothershipd power state, live"; new: ui/pages/performance.rs, as cards, no raw table and nothing to select
- [x] `floors cpu=high …`, `applied cpu.policy0=<kHz> gpu=<Hz> codec=-`, `cpu guard limit= hottest= throttled= caps=` | `floors, applied, guard` | system.rs:287 | `-` when empty, `None` without a limit; new: ui/pages/performance.rs
- [x] Per participant `[id]  name`: state, may_sleep, demand, source, seq, `updated Ns ago`, reason | `participants{}` (`state` active/idle/screen_off/sleeping/suspended/unknown) | system.rs:294 | `-` without update time or reason; new: ui/pages/performance.rs
- [x] `slept N times, S s; woken by user=1 …` | `slept[id].sleeps, .asleep_ms/1000, .wakes` | system.rs:304 | only for those that slept; new: ui/pages/performance.rs
- [x] Without data: `mothershipd: NOT CONNECTED (not running, or restarting)` | - | system.rs:283 | new: ui/pages/performance.rs
- [x] "VM actions": per VM participant its id, state, and `Sleep now` | `vm.sleep vm=<id> by_guest=false alarm_ms=null` | system.rs:327 | toast `Putting <name> to sleep…`; not for mothershipOS or ids without a folder; new: ui/pages/performance.rs
- [x] ... or `Wake` for a suspended one | `vm.wake vm=<id> reason="user"` | system.rs:331 | toast `Waking <name>…`; new: ui/pages/performance.rs
- [x] Changes at once; ages and temperature move | topic `power`, plus `power.get` every 2 s | system.rs:347 | new: ui/pages/performance.rs

## Wi-Fi

- [x] Switch "Wi-Fi" | `wifi.radio on=true/false` → WifiStatus; shows `radio` | settings.rs:264,296 | off-limits while lent; a failure shows as a toast and the 4 s poll corrects the switch; new: ui/pages/wifi.rs, shows what was asked while at work, goes back and says why under the switch; off asks first when SSH is open on the connected Wi-Fi
- [x] Connected: SSID, `ip · N dBm · 2.4 GHz/5 GHz` | `wifi.status` `state="connected"`, `ssid, ip, signal, freq` (MHz > 4900 = 5 GHz) | settings.rs:146 | BUG: 6 GHz is called 5 GHz; unknown signal reads `0 dBm`; new: ui/pages/wifi.rs, 6 GHz from 5925 MHz; an unknown signal is not said
- [x] Not connected: `Not connected` and NetworkManager's state word | `wifi.status` `state` | settings.rs:153 | new: ui/pages/wifi.rs, the state word only where it says more than the title
- [x] Disconnect button (only when connected) | `wifi.disconnect` | settings.rs:267,307 | new: ui/pages/wifi.rs, asks first when SSH is open on it
- [x] Banner `Wi-Fi is lent to <name>. Take it back to change networks.` with "Take back" | `owner!="host"`; `handover.take items=["internet"]` | settings.rs:142,281 | toast `Wi-Fi is back with mothershipOS`; switch, current row, networks disabled meanwhile, saved ones not. BUG: networks aren't rescanned after; new: ui/pages/wifi.rs, a card with "Take back"; no scan while lent, scans once it is back
- [x] Networks, scanned on opening and by the header's Scan button | `wifi.scan` → `[{ssid,signal,security,band,active,saved}]` | settings.rs:174,271 | `Scanning…`; error is a toast, old list stays; connected first then signal, one per SSID (mothershipd). No text for an empty list; new: ui/pages/wifi.rs, the round button in the bar; says so when none is found; the connected one is on top, not in the list
- [x] Per network: `connected · ` if active, `band · security or "open" · strength`, signal icon | signal %: 76+ excellent, 51..75 good, 26..50 ok, else weak | settings.rs:186 | the active one can't be tapped; new: ui/pages/wifi.rs, also "saved"; an open one says "not encrypted"
- [x] Tap a saved network: joins without asking | `wifi.connect ssid=<s> password=""` | settings.rs:208 | a changed password can only be entered after Forget; new: ui/pages/wifi.rs, after it failed, a tap asks for the password again
- [x] Tap a secured network: dialog with SSID, `Password (WPA2)`, field, Cancel / Connect; Enter connects | `wifi.connect ssid, password` | settings.rs:212 | field focused at once; it has a show/hide eye; no length check; new: ui/pages/wifi.rs, a sheet; Connect from 8 letters (WEP 5); it stays with the reason when wrong; the password is not kept
- [x] Tap an open network: `Open network: traffic is not encrypted. Connect?` | `wifi.connect ssid, password=""` | settings.rs:212 | never joined without confirming; new: ui/pages/wifi.rs, the question sheet; the row says "open, not encrypted"; a saved one joins at once
- [x] Toasts `Connecting to X…`, `Connected to X` (then rescan), `X: <error>` | - | settings.rs:246 | up to 30 s in mothershipd; `Wi-Fi is lent to …; take it back first`; new: ui/pages/wifi.rs, "connecting…" in the row, toast only for success, the reason in the row or on the sheet; a failed new connect is not left saved (mothershipd)
- [x] Saved networks: name, `connected` on the current one, Forget | `wifi.status` `saved[]`; `wifi.forget ssid=<name>` | settings.rs:157,164 | no question asked; no text when none; shown also out of range; new: ui/pages/wifi.rs, asks before forgetting; says so when there is none
- [x] Status live | `wifi.status` every 4 s | settings.rs:317 | BUG: a failing poll toasts every 4 s; new: ui/pages/wifi.rs, every 4 s while the page is seen; a failing one is said once at the top

## Bluetooth

- [x] Switch "Bluetooth" | `bt.power on=<bool>` → BtStatus; shows `powered="yes"` | settings.rs:720,739 | turning it on does not scan; new: ui/pages/bluetooth.rs, switched on, it also searches
- [x] "Visible to other devices": `lets phones and computers find and pair with this device` | `bt.discoverable on=<bool>` (also pairable); shows `discoverable="yes"` | settings.rs:721,746 | disabled while off; new: ui/pages/bluetooth.rs
- [x] "This device": `alias · address` | `bt.status` `alias, address` | settings.rs:639 | new: ui/pages/bluetooth.rs
- [x] No controller: `lent to <VM>` or `no Bluetooth controller`, everything disabled | `present=false`; `handover.holders.bluetooth` = VM folder | settings.rs:621 | BUG: the Scan button stays live; new: ui/pages/bluetooth.rs, nothing else is offered, no search button
- [x] "My devices": name (alias, else name, else MAC), `connected` / `not connected` | `paired[]`, `connected="yes"` | settings.rs:641 | none: `No paired devices` / `pair one from the list below`; section disabled while off; new: ui/pages/bluetooth.rs
- [x] Connect | `bt.connect mac=<mac>` | settings.rs:650 | toast `Connecting…`; error is a raw `org.bluez…` code; new: ui/pages/bluetooth.rs, a tap on the row; the reason in words below it
- [x] Disconnect | `bt.disconnect mac` | settings.rs:648 | new: ui/pages/bluetooth.rs, a tap on the row
- [x] Forget | `bt.remove mac` | settings.rs:656 | no question asked; new: ui/pages/bluetooth.rs, asks first
- [x] "Available devices": scan on opening (if powered) and by the Scan button | `bt.scan` → `[{mac,name,named,rssi}]` | settings.rs:664,754 | `Scanning (10 s)…`; named first then strongest (mothershipd); error is a toast; new: ui/pages/bluetooth.rs
- [x] Per found device: name or `Unnamed device`, `MAC · N dBm` | `named, rssi?` | settings.rs:676 | none: `Nothing found` / `put the other device in pairing mode and scan again`; new: ui/pages/bluetooth.rs, `MAC, strong / good / weak` instead of dBm; unnamed last
- [x] Tap one: `Pair with X?` `The other device must be in pairing mode.` Cancel / Pair | `bt.pair mac` (pairs, trusts, connects) | settings.rs:689 | toasts `Pairing with X…`, `Paired with X` (then rescan), `X: <error or "pairing failed">`; no passkey entry; new: ui/pages/bluetooth.rs, a sheet; a failed pairing says why in words
- [x] Status live | `bt.status` every 4 s, errors silent | settings.rs:760 | BUG: paired rows are rebuilt each time, a tap can be lost; new: ui/pages/bluetooth.rs, rows keep their places; a new search result waits while a row is held

## SSH

- [x] Switch "SSH server" `OpenSSH, port 22` | `ssh.set key="enabled" value="on"/"off"` → SshStatus | settings.rs:367,399 | BUG: a failed `ssh.set` leaves any of these switches in the wrong position; new: ui/pages/ssh.rs, a refused change goes back and says why there; warns in words when open to the network with a password; switching it off asks first
- [x] "Reachable from": `USB only` / `USB and Wi-Fi` | `ssh.set key="listen" value="usb"/"all"` | settings.rs:368,407 | disabled while the server is off; new: ui/pages/ssh.rs, dimmed while off
- [x] "Password login" `off = public keys only` | `ssh.set key="password-auth" value="on"/"off"` | settings.rs:369 | disabled while off; new: ui/pages/ssh.rs
- [x] "Root login" `root can log in with a key (never a password)` | `ssh.set key="root-login" value="on"/"off"` | settings.rs:370 | disabled while off; new: ui/pages/ssh.rs
- [x] "Connect with": `ssh mship@<ip>` with `(USB)` / `(Wi-Fi)`, selectable | `addresses[]` = `"ip (how)"` | settings.rs:343 | empty list: `server is off`; USB is 10.42.0.2; new: ui/pages/ssh.rs, a row per address; left out: selecting the text (there is no clipboard)
- [x] "Set new password" for mship, with an apply button and show/hide eye | `ssh.passwd user="mship" password` | settings.rs:412,417 | toast `Password set`; field emptied at once; `password too short` under 4 characters; new: ui/pages/ssh.rs, a sheet, typed twice; refusals on it
- [x] "Add public key (ssh-ed25519 AAAA…)" with apply button | `ssh.addkey user="mship" key` | settings.rs:425,430 | toast `Key added`; field emptied even if refused (`not an OpenSSH public key`); new: ui/pages/ssh.rs, a sheet; a refused key stays to be corrected; left out: a paste key on the screen keyboard (none exists yet)
- [x] "Authorized keys": their comments, comma separated | `keys.mship[]` (comment, else first 16 characters) | settings.rs:353 | `none`; no way to remove one; root's are not shown; new: ui/pages/ssh.rs, a row each
- [x] Host key fingerprints: type and `SHA256:…`, selectable | `hostkeys[]` = `"TYPE SHA256:…"` | settings.rs:356 | new: ui/pages/ssh.rs, left out: selecting the text
- [x] Loaded on opening | `ssh.status`, once | settings.rs:444 | no polling; if it fails the controls do nothing, without a word after the toast; new: ui/pages/ssh.rs, asked again when the host topic says SSH changed; a failure says why and offers "Try again"

## Battery

- [x] Charge: `N %` with a level bar 0..100 | `battery.status` `capacity` | settings.rs:796,843 | BUG: unknown capacity reads 0 %; done: ui/pages/battery.rs, the charge is liquid in the large tile, unknown reads –
- [x] Status: `Charging` / `On battery` / `Full` / `Plugged in, not charging` / the driver's word, ` · health good` | `status` Charging/Discharging/Full/Not charging, `health` lowercased | settings.rs:797 | BUG: without health it ends in `· health `; done: ui/pages/battery.rs, health is in the Cell tile
- [x] ... `Plugged in, but using more than the charger supplies` | `status="Charging"` and `current<0` | settings.rs:806 | done: ui/pages/battery.rs
- [x] Power: `+1200 mA · 3.912 V · +4.69 W` | `current` mA (`%+.0f`), `voltage` V (`%.3f`), `power` W (`%+.2f`) | settings.rs:810 | done: ui/pages/battery.rs, row "Power"
- [x] Temperature `NN.N °C` | `temp` | settings.rs:811 | done: ui/pages/battery.rs
- [x] Input: `kind · V.VV V · limit N mA` or `not connected` | `charger.online`, `.type` SDP `USB port (PC)`, CDP `USB charging port`, DCP `wall charger`, C `USB-C charger`, other as is, none `unknown`; `.voltage`, `.input_limit_ma` | settings.rs:812 | done: ui/pages/battery.rs, tile "Charger"
- [x] Charge current: `N mA allowed · <type>` / `paused (limit, temperature or switched off)` / `—` | `charger.charge_current_ma` (0 = paused), `.charge_type` lowercased; `—` unplugged | settings.rs:823 | done: ui/pages/battery.rs, tile "Charging": `paused`, the reason is in the large tile
- [x] Charge limit `stop charging at this level`: `Off (charge to 100 %)`, `90 %`, `85 %`, `80 % (best for battery life)`, `70 %`, `60 %` | `battery.set key="end_threshold" value="100"/"90"/"85"/"80"/"70"/"60"` (server takes 50..100); shows `conf.end_threshold` | settings.rs:772,880 | says "The charger follows the battery temperature (its own safe limits)." BUG: a limit not in the list shows as Off; done: ui/pages/battery.rs, `full` for Off, an unlisted limit is shown as it is
- [x] Switch "Charging" `off = run from the charger without charging the battery` | `battery.set key="charging" value="on"/"off"`; shows `conf.charging` | settings.rs:854,884 | done: ui/pages/battery.rs
- [x] Cell: `Li-ion, N mAh design, max 4.45 V` | `full_design_mah` | settings.rs:837 | BUG: 4.45 V is fixed, whatever the phone; done: ui/pages/battery.rs, no `Li-ion` (not reported), no fixed voltage
- [x] No battery driver: Status `battery driver not loaded` | `present=false` | settings.rs:789 | BUG: the rest stays `…` and the limit and switch stay live (`no battery with charge control` after 30 s); done: ui/pages/battery.rs, everything that cannot work is dead with the reason
- [x] Live | `battery.status` once, then topic `host` (every 4 s) | settings.rs:891 | done: ui/pages/battery.rs

## Display

- [x] Brightness slider with `N %` | `brightness.set percent=1..100` (step 1, sent at most every 120 ms while dragged); starts at `host.brightness`, else 50 | settings.rs:1046 | mothershipOS's own level. BUG: no `%` text until dragged; not updated while open; done: ui/pages/display.rs
- [x] Interface scale `mothershipOS (VMs always run 1:1)`: 1.5×, 2× (default), 2.5×, 3× | - | settings.rs:1069 | error is a toast; gone at the next start. BUG: always shows 2×, whatever the scale is; done: ui/pages/display.rs and src/keep.rs: "Size of text and buttons" small / normal / large, kept over a restart
- [x] Says: the power key turns the screen off and on; hold it for the power menu | - | settings.rs:1080 | done: ui/pages/display.rs
- [x] Turn screen off after: 15 seconds, 30 seconds, 1 minute, 2 minutes, 5 minutes, Never | `power.set key="screen_timeout" value="15"/"30"/"60"/"120"/"300"/"0"` | settings.rs:1020,1104 | BUG: another value shows as 1 minute; done: ui/pages/display.rs, an unlisted value is shown as it is
- [x] "Sleep when the screen is off" `when every VM agrees (Power votes)` | `power.set key="sleep" value="on"/"off"` | settings.rs:1083 | done: ui/pages/display.rs
- [x] "Stay awake while connected to a PC" `keeps the USB dev link (SSH) alive` | `power.set key="stay_awake_usb" value="on"/"off"` | settings.rs:1084 | disabled while sleep is off; done: ui/pages/display.rs
- [x] "Double tap to wake" `on mothershipOS's screen; a VM decides for its own` | `power.set key="double_tap_wake" value="on"/"off"` | settings.rs:1085,1036 | hidden while `wake_gestures` is empty; done: ui/pages/display.rs
- [x] Sleep status `N suspends this boot · <decision>` | `power.status` `suspends`, `sleepd` (empty: `idle`) | settings.rs:1040 | decision is e.g. `sleep allowed`, `sleep blocked: …`, `suspend`; done: ui/pages/display.rs, in words, opens the power votes
- [x] "Turn screen off now" | `screen.set on=false` | settings.rs:1125 | done: ui/pages/display.rs
- [x] Live | `power.status` once and every 4 s, poll errors silent | settings.rs:1131 | done: ui/pages/display.rs, a failed poll is said in the page

## Region & time

- [x] Says: the country sets the Wi-Fi regulatory domain (channels and transmit power) | - | settings.rs:946 | new: ui/pages/region.rs
- [x] Country or region: its name, tap to pick | `region.status` `country` (`00` = world) named from `region.countries` | settings.rs:916,937 | the code until the list is there; new: ui/pages/region.rs
- [x] Wi-Fi regulatory domain in force | `wifi_regdom` (none: `unknown`) | settings.rs:921 | new: ui/pages/region.rs
- [x] Time zone, tap to pick; `_` shown as a space | `timezone` | settings.rs:918,939 | new: ui/pages/region.rs
- [x] 24-hour clock switch (also sets Home's clock) | `region.clock24 on=<bool>` → RegionStatus | settings.rs:940,993 | new: ui/pages/region.rs
- [x] Current time `YYYY-MM-DD HH:MM:SS TZ` | `time` | settings.rs:922 | BUG: seconds shown but moved every 4 s; new: ui/pages/region.rs, hours and minutes only, and the date in words
- [x] Live | `region.countries` once, then `region.status`, then every 4 s | settings.rs:999,1008 | poll errors silent; new: ui/pages/region.rs

## Countries (picker)

- [x] Full page "Country or region": `World (most restrictive)` first, then `Name (CC)` by name | `region.countries` → `[{code,name,zones}]`; `00` added by the UI | settings.rs:955,1000 | empty until the answer is there; new: ui/pages/region.rs, titled `Country`
- [x] Field "Search": filters as typed, case-insensitive, anywhere in the label (code too) | - | settings.rs:82,101 | no "nothing found" text; new: ui/pages/region.rs, also without accents; `Nothing found.`
- [x] Tick on the current one | `country` | settings.rs:89 | new: ui/pages/region.rs
- [x] Tap: page closes, country set | `region.country code=<CC or "00">` | settings.rs:961 | toast `Region: <name>`; unknown: `unknown country X`; new: ui/pages/region.rs, no toast: the Region page shows it
- [x] A new country also sets its first time zone unless the present one is among its zones | `region.timezone tz=<zones[0]>` | settings.rs:964 | world has none: zone stays; new: ui/pages/region.rs
- [x] A page, not a drop-down (the keyboard would dismiss a popover); not focused on opening | - | settings.rs:79 | new: ui/pages/region.rs

## Time zones (picker)

- [x] Full page "Time zone": the country's zones first, then `Etc/UTC`, then every zone sorted | zones of `region.countries` | settings.rs:976 | the country's appear twice (and are ticked twice); new: ui/pages/region.rs, `In <country>`, then `Everywhere else` with `Etc/UTC`; none twice
- [x] Search, `_` as space; tick on the current one | - | settings.rs:82,986 | new: ui/pages/region.rs
- [x] Tap: page closes, zone set | `region.timezone tz="Area/City"` | settings.rs:987 | `unknown time zone X` is a toast; new: ui/pages/region.rs, a refusal is said on the Region page

## Hardware overview (on the Phone page)

- [x] Per VM with vm.json (by id): name and the groups assigned to it, by label | `handover.assoc{group:"host" or id}`, `handles.groups[].label` | vm.rs:64 | `nothing assigned`; assigned, not "holds now"; new: ui/pages/hardware.rs; what is lent now is bright
- [x] mothershipOS last, with what it keeps | assoc = `host` or absent | vm.rs:71 | left out when it has nothing; new: ui/pages/hardware.rs, then the VMs without hardware
- [x] Tap a VM's row: its page | - | vm.rs:78 | new: ui/pages/hardware.rs, opens its hardware
- [x] `Every running VM shares: A, B.` | `handles.handles[]` with `lend="every_vm"`, `label` | vm.rs:88 | omitted if none; new: ui/pages/hardware.rs
- [x] Follows changes | topics `handover`, `handles`, `vms` | settings.rs:75 | new: the topics are kept up always, the page draws what they say

## Self check

- [x] Runs on opening, and again by the header button "Check again" (disabled while it runs) | `check.run` → `{areas,items,tests,took_ms}` | selfcheck.rs:145 | `Checking…` (about 1 s); not polled; new: ui/pages/check.rs
- [x] Failure: `The check didn't run` and the error | - | selfcheck.rs:168 | new: ui/pages/check.rs
- [x] Summary: `Everything is there` / `Everything needed is there` / `1 thing doesn't work` / `N things don't work`, with green, yellow, red icon | blocking = items `blocks` + tests `fail`; missing = items `state="missing"` | selfcheck.rs:20 | new: ui/pages/check.rs
- [x] Second line: `N smaller thing(s) · M in order · K not on this phone` | smaller = missing + failed - blocking; `ok`, `not_here` counts | selfcheck.rs:22 | zero parts left out except "in order"; new: ui/pages/check.rs
- [x] Problems grouped by area title, areas with a blocking one first, blocking items first | `items[state=missing]` by `area` | selfcheck.rs:180 | new: ui/pages/check.rs
- [x] Per problem: title and what it stops; red (blocks) or yellow icon | `title, stops, blocks` | selfcheck.rs:51 | folded; new: ui/pages/check.rs; what blocks is open at first
- [x] Opened: `Found`, `Needed`, `Fix`, each selectable to copy | `detail, need, fix` | selfcheck.rs:65 | Fix only when not empty; new: ui/pages/check.rs, the text can't be selected or copied
- [x] Opened: `Matters to` VM names | `vms[]` | selfcheck.rs:71 | new: ui/pages/check.rs
- [x] "Hardware tests" never run: `Not run yet` + "The checks above only look whether everything is there. These tests send data through each piece of hardware." | `tests=null` | selfcheck.rs:103 | they can't be started from here; new: ui/pages/check.rs
- [x] ... else `Run on 2 January, 14:30` | `tests.time` `%-d %B, %H:%M` | selfcheck.rs:106 | new: ui/pages/check.rs
- [x] Per class: `works` / `fails` / `not on this phone` / `to be tried by hand` / `no result`, `: text`, icon | `result` pass/fail/not_here/manual/unknown | selfcheck.rs:109 | failures first, then by hand, then by class; new: ui/pages/check.rs
- [x] Class names: Screen, Touchscreen, Screen on and off, Graphics; others by area title | `display, touch, display-power, gpu`; audio→sound, bt→bluetooth, modem→cellular, gnss→location, camera→cameras, net-shared→internet, keys→buttons | selfcheck.rs:118,132 | else the class itself; new: ui/pages/check.rs
- [x] "The rest", folded with counts: `Can't tell (N)` `only trying it shows`, `Not on this phone (N)` `nothing to repair`, `In order (N)` | `state` unknown / not_here / ok | selfcheck.rs:191 | empty ones left out; new: ui/pages/check.rs
- [x] Opened: each item's title, with its area (and for the first two, what was found) | `area title`, `detail` | selfcheck.rs:86 | new: ui/pages/check.rs
- [x] "Needs attention" on a VM's page: a row per problem, tap opens Self check | `check.run`: blocking items of area `run` with no `vms`, plus missing items naming the VM | selfcheck.rs:210 | hidden when none or on error; asked once per page; new: `check::Notice` (ui/pages/check.rs) on the VM's sheet (ui/vmpage.rs)
- [x] "Needs attention" in the store, likewise | blocking items of area `install` | selfcheck.rs:219 | new: ui/pages/store.rs `attention`, check::Notice; grows in above the list, not while searching

## About

- [x] Device | - (`/sys/firmware/devicetree/base/model`, else `unknown`) | system.rs:369 | read once, not refreshed; done: ui/pages/about.rs
- [x] Kernel `release (machine), KVM at EL2` or `no KVM (EL1): no VMs` | - (uname, `/dev/kvm`) | system.rs:370 | done: ui/pages/about.rs, KVM has its own row
- [x] Memory `N MB free of M MB` | - (MemAvailable, MemTotal /1024) | system.rs:372 | done: ui/pages/about.rs
- [x] Storage `N GB free of M GB` | - (statvfs `/`, GiB rounded down) | system.rs:373 | done: ui/pages/about.rs
- [x] Uptime `H h M min` | - (`/proc/uptime`) | system.rs:374 | done: ui/pages/about.rs
- [x] mothershipOS release | - (`mship_core::RELEASE`) | system.rs:375 | done: ui/pages/about.rs
- [x] "Power votes" `diagnostic: the raw mship.power table` | - | system.rs:381 | done: ui/pages/about.rs, also the way to the self check

## Power (off and restart)

- [x] Restart, with a question `Restart the phone?` Cancel / Restart | `system.reboot` | main.rs:265; settings.rs:62 | body `These VMs are shut down first: a, b.` or `No VM is running.`; new: ui/power.rs; on purpose the Phone sheet is the question (it names who is shut down first), one tap on it restarts
- [x] Power off, with a question `Power off the phone?` | `system.poweroff` | main.rs:265; settings.rs:63 | the confirming button is red; new: ui/power.rs: red button on the same sheet, no second question
- [x] Then a toast `Shutting down the VMs…`, or `Restart` / `Power off` without running VMs | mothershipd stops every VM first | main.rs:284 | new: ui/power.rs: `Shutting down the VMs…`, else `Restarting…` / `Powering off…`
- [x] The same from the held power key, without a second question | `keys.power_menu`; `system.reboot` / `system.poweroff` | main.rs:291 | mothershipd switches to workspace 1 first; new: ui/power.rs, model.rs (`keys.power_menu`); no workspaces any more, the sheet lies over whatever is open

## Store

- [x] Opens from Home, from its search (already filled in), or `--page store[:<search>]` | - | store.rs:199 | search not focused on opening; new: ui/pages/store.rs
- [x] The store's VMs in its order, loaded on opening and by the header's Reload | `store.list` → `{url, vms[], error?}` | store.rs:158,163 | `Loading…`; not polled; new: ui/pages/store.rs, in the store's order within Updates, New, Installed; a list that fails keeps the old one
- [x] Field "Search VMs": filters as typed over name, id, summary, description (trimmed, no case) | - | store.rs:25,200 | new: ui/pages/store.rs
- [x] "Updates" section on top: VMs with an update and no job running | `store.status.updates[]` | store.rs:130,203 | hidden when empty; new: ui/pages/store.rs
- [x] Per VM: icon (48 px), name, two lines of state; a fallback icon | `icon` = local file path (svg, png, jpg, webp) | store.rs:65,133 | new: ui/pages/store.rs, 52 px
- [x] Not installed: `version · size · summary`, Install | `store.install vm=<id>` → StoreStatus | store.rs:61 | empty parts left out; size `N.N GB` from 1 GiB, else `N MB`. BUG: unknown size 0 reads `1 MB`; new: ui/pages/store.rs, size first, left out when unknown; the version is on its page
- [x] Installed and current: `installed <v> · up to date` | `installed{id:version}` | store.rs:56 | no button; new: ui/pages/store.rs; "the store wasn't read yet" before the first check
- [x] Update: `installed <v> · <new> available · size`, Update | `store.install vm=<id>` | store.rs:57 | variants: `installed (version unknown) · …`; same version `a newer <v> available`; no new version number `a new version`; new: ui/pages/store.rs; not offered while the VM runs: it says to stop it first, its page has the button
- [x] Phone lacks programs: `can't be installed: missing on the phone: a, b` | `vms[].missing[]` | store.rs:53 | no button; an installed, current one still shows as installed; new: ui/pages/store.rs, the fix is on its page
- [x] Downloading: `downloading N % · X of Y`, or `downloading…` | `jobs[id]{phase="downloading",done,total}` | store.rs:45 | no button; there is no cancel; new: ui/pages/store.rs, liquid in the tile
- [x] Installing: `installing · <installer's line>` | `phase="installing"`, `detail` | store.rs:48 | new: ui/pages/store.rs
- [x] Failed: `failed: <why>`, Retry | `phase="failed"`; `store.install` again | store.rs:47 | new: ui/pages/store.rs, curl's numbers as sentences
- [x] Install or Update starts without a question; toast `Installing <name>…` | errors: `… is being installed already`, `… is running: stop it first`, `not enough space: <id> needs about N GB free`, `the store has no <id>` | store.rs:75 | new: ui/pages/store.rs, no toast: the row says it, refusals too
- [x] Tap a VM: dialog with name, description (else summary), its state, Close and Install/Update/Retry | - | store.rs:84 | new: ui/pages/store.rs, a page (StoreVm)
- [x] Progress follows | `store.status` at once and every 2 s while open; redrawn only if changed | store.rs:238 | errors silent; goes on while the page is closed (mothershipd); new: the app asks every 2 s while something installs and the screen is seen
- [x] `Checked for updates at HH:MM` | `status.checked` (unix s, 0: none) | store.rs:113 | new: ui/pages/store.rs, "Looked for updates N minutes ago"
- [x] Empty: `The store has no VMs`; no match: `Nothing found` | - | store.rs:128 | new: ui/pages/store.rs
- [x] Unreachable: `Can't reach the store` / `No store set` with the error | `list.error`, `list.url` | store.rs:121 | BUG: a failed request (no mothershipd) says `No store set`; new: ui/pages/store.rs, three different sentences
- [x] "Store" row: its address | `list.url` | store.rs:119,209 | `not set: tap to set the store's address`; new: ui/pages/store.rs
- [x] Tap it: dialog "Store address", "A vmstore server, e.g. https://vmstore.example.org. Empty: mothershipOS's own store.", Cancel / Save | `store.set url=<http(s)://host[:port][/path] or "">`, then `store.list` | store.rs:170 | URL keyboard; a bad one is a toast; new: ui/pages/store.rs, a sheet; a wrong one is refused in it
- [x] "Needs attention" rows (see Self check) | `check.run` | store.rs:206 | new: ui/pages/store.rs, check::Notice

## A VM's page

- [x] Title: the VM's shown name | - (vm.json `name`, user's name over it) | vm.rs:333 | BUG: not updated on a rename; new: ui/vmpage.rs: follows a rename, and can rename
- [x] State `Running` / `Asleep` / `Stopped` / the busy word | `vms`, `power` | vm.rs:348 | busy words unchanged: `starting, stopping, repairing, removing`; new: ui/vmpage.rs, the pill's words: `off`, `running`, `asleep`, the busy word, `didn't start`
- [x] `has the screen` | `handover.holders.display` = its folder, running | vm.rs:356 | new: ui/vmpage.rs: `on the screen`
- [x] Stopped: Start | `vm.start` | vm.rs:377 | toast `Starting <name>…`; errors `… is already running`, `… can't start: <why>`, `…: network: <why>`, `… is being installed`; new: ui/vmpage.rs; no toast; why a start was refused stands on the sheet
- [x] Running: Sleep | `vm.sleep vm by_guest=false` | vm.rs:373 | toast `Putting <name> to sleep…`; `not a running crosvm VM`; new: ui/vmpage.rs; no toast, the state line follows
- [x] Running: Show | `vm.show` | vm.rs:374 | message: `<name> is on the external display` / `<name> shows once a monitor is connected`; new: ui/vmpage.rs, ui/mod.rs
- [x] Running or asleep: Stop | `vm.stop` | vm.rs:371,375 | no question; toast `Stopping <name>…`; new: ui/vmpage.rs; no toast
- [x] Asleep: Wake | `vm.wake reason="user"` | vm.rs:370 | `<id> is not asleep`; new: ui/vmpage.rs
- [x] No actions while busy | `VmInfo.busy` | vm.rs:368 | new: ui/vmpage.rs: `One moment…`
- [x] "Needs attention" (see Self check) | `check.run` | vm.rs:308 | new: ui/vmpage.rs
- [x] "Not working": per hardware group that stopped working, its label and why, red sign, full text | `handover.states` with `trouble` | vm.rs:379 | hidden when none; new: ui/vmpage.rs: amber warning cards
- [x] "Hardware" (next section) | - | vm.rs:313 | new: ui/vmpage.rs row, ui/pages/hardware.rs
- [x] Performance CPU `N % of one core` | `resources.vms[dir=id].ticks` delta / CLK_TCK / dt | vm.rs:417 | every 2 s, and once on opening; `…` until the second answer; new: ui/vmpage.rs CPU tile, which says of how much (all cores)
- [x] Performance Memory `N.N GB` | `vms[].pss_kb` / 1048576 | vm.rs:412 | new: ui/vmpage.rs
- [x] Performance GPU `N %` | `vms[].gpu_ns` delta, capped 100 | vm.rs:418 | new: ui/vmpage.rs
- [x] ... `not running` for all three | VM absent from `resources.vms` | vm.rs:408 | new: ui/vmpage.rs: no tiles while it doesn't run, `–` while there is no reading
- [x] Memory limit switch: `limited` / `none: shares the pool (N.N GB)`, ` · applies at the next start` when running | `vm.memory vm mb=<n>` on, `mb=null` off; pool = MemTotal MB - 1536, at least 1024 | vm.rs:191 | shows `config/vms/<id>.json` `memory_mb` (the package's own cap is not shown). BUG: "running" is taken when the page opens; new: ui/vmpage.rs: on purpose no switch, `no limit` is the step above the largest
- [x] Limit in MB: - / +, or typed | `vm.memory mb=1024..pool`, step 256, page 1024, starts at the limit or the pool | vm.rs:203 | every change is sent; new: ui/vmpage.rs: - / + in steps of 512 MB from 1024; on purpose nothing is typed
- [x] "Repair" `makes its disk and files again what its package says; your data stays` | `vm.repair vm` (answers when done) | vm.rs:226 | toasts `Repairing <name>: this can take minutes…`, `<name> is repaired`; always offered, `… is running: stop it first`; new: ui/vmpage.rs: only while it is off, asks first
- [x] "Update available" with version or `a new version`, Update | `store.status` once on opening: `updates[]`, `available{id}`; `store.install vm=<id>` | vm.rs:426 | hidden otherwise; toast `Updating <name>…`. BUG: no progress, and the button stays; new: ui/vmpage.rs: with progress; only while it is off
- [x] "Remove" `deletes it with all its data · N.N GB come free` | `vm.size vm` → `bytes` | vm.rs:245,261 | without the size until answered; new: ui/vmpage.rs: the size stands in the question (`Frees N GB`), not on the row
- [x] "Remove…" disabled while running or busy (`Stop it first`) | - | vm.rs:354 | the reason is a tooltip, unseen on touch; new: ui/vmpage.rs: the row says `stop it first` / `when it is done`
- [x] Question `Remove <name>?` "<name> is deleted for good, with everything in it: its apps, files and accounts. This can't be undone. N.N GB come free." Cancel (default) / Remove | `vm.size` asked again, then `vm.remove vm` | vm.rs:269 | toasts `Removing <name>…`, `<name> is removed`; the page closes if still shown; new: ui/vmpage.rs: same warning, `Frees N GB`
- [x] A broken VM (no vm.json) has a page too and can be removed | `vm.remove` | vm.rs:298 | new: ui/vmpage.rs: `Damaged: it can only be removed.`
- [x] Follows changes | topics `vms`, `power`, `handover`, `handles` | vm.rs:393 | new: ui/mod.rs, always subscribed

## A VM's hardware

- [x] `With this VM: <test result>.` | - (`vm-tests.json` + the installed record): `not tested on this phone`, `tested on this phone`, `…, doesn't work: <groups>`, `…, not tried by a person yet: <groups>` | vm.rs:184; crates/mship-core/src/check.rs:154 | new: ui/pages/hardware.rs
- [x] `A VM gets its devices while it runs, the screen while it is shown; holding the <key> for N s brings the screen back.` | - | vm.rs:183 | last part only with a home key; new: ui/pages/hardware.rs
- [x] `Every VM shares: A, B.` | handles with `lend="every_vm"` | vm.rs:181 | new: ui/pages/hardware.rs
- [x] "Use as the phone" `screen, buttons, sound, cameras, location, cellular, Wi-Fi, Bluetooth, NFC, USB` | on: `handover.assign item=<group> owner=<id>` for every group it can have except `display-ext`, `internet` | vm.rs:114 | on when it has all of those. BUG: toasts `<name> is the phone` before any answer; new: ui/pages/hardware.rs, "Is the phone", done after every answer
- [x] ... switched off | `handover.assign owner="host"` for every group assigned to the VM | vm.rs:124 | takes `display-ext` and `internet` back too; new: ui/pages/hardware.rs, leaves display-ext and internet; asks first when the VM runs
- [x] Folding categories, which stay open through updates | `Screen & buttons` [display, buttons]; `Sound` [speaker, earpiece, headset, microphone]; `Network` [wifi-2g, wifi-5g, cellular, bluetooth, nfc, internet, usb]; `Camera & location` [cameras, location]; `External display` [display-ext]; `Other` [the rest] | vm.rs:20,130 | empty categories left out; new: ui/pages/hardware.rs, always open, as tiles
- [x] Category summary: `not present` / `this VM` / `mothershipOS` / another VM's name / `mixed` | owners of its `present` groups | vm.rs:138 | new: left out: each tile says who has it
- [x] Switch per group: label and icon | `handover.assign item=<name> owner=<id or "host">`; on = `assoc[name]=id` | vm.rs:156,172 | icon from mothershipd, unknown names get a generic one; new: ui/pages/hardware.rs, a tile; asks first when a running VM has it now
- [x] Its line when this VM has it: `this VM · <state>` | `states[name]` of this VM: `refused, not lent now, lent, waiting for the VM's driver, lent, can't be checked, connected, not used yet, working`, plus `: why` | vm.rs:160; crates/mship-core/src/handle.rs:379 | `this VM` without a state; 3 lines; new: ui/pages/hardware.rs, short on the tile, the reason below; nothing when it simply works
- [x] ... when it can't go there: why, and the switch disabled | `mship_core::handle::can_lend(group, handles, vm.json)`: `<label>: not there now` or the handle's `why`, `the VM needs <contract> <v>, this phone has <v>`, `the VM has no place for it (no <contract> slot in its vm.json)` | vm.rs:110,162 | still switchable off if this VM has it; new: ui/pages/hardware.rs, named once under "Not for <VM>"
- [x] ... else `<owner> has it` | `assoc` | vm.rs:164 | new: ui/pages/hardware.rs
- [x] A refused change is a toast and the switch goes back | error `<label> can't go to <owner>: <why>` | vm.rs:49 | new: ui/pages/hardware.rs, at the tile, no toast

## Terminal

- [x] Open from the Phone page (or `--page terminal`): the open one is focused, else a new one | - | terminal.rs:19 | runs as user mship; new: ui/pages/terminal.rs, term/: from the Phone page or the Phone sheet; one shell, which goes on when left; user mship; no `--page`
- [x] Terminals have a workspace of their own, split, no tab bar | - | terminal.rs | gone on purpose: sway; one shell on a full page, no splits
- [x] On-screen keyboard while a terminal is focused, gone when the focus leaves | - | terminal.rs:37,95 | the window shrinks above it; with `--page` the home screen and page decide for themselves; new: ui/pages/terminal.rs: the keyboard comes with the page, a tap brings it back; the cells take what it leaves
- [x] Closing the last one hides the keyboard and goes back: workspace 1, or `page` if a `--page` window is open | - | terminal.rs:47,113 | new: ui/pages/terminal.rs: `exit` closes the page; a shell that fails says why, with Try again
- [x] Holding the home key leaves the terminal | - (mothershipd homekey) | terminal.rs:1 | new: ui/mod.rs (`keys.home`), mothershipd homekey.rs; the shell runs on
- [x] `--page terminal`: no window of the shell's, ends when the last terminal closes | - | only.rs:124; terminal.rs:80 | none within 20 s: `no terminal window came up`, exit 1; a second call only shows it; gone on purpose: no `--page`, no other window

## Behaviour everywhere: going back, dialogs, keys

- [x] Every page has a back arrow; Escape and the back swipe do the same | - (AdwNavigationView) | ui.rs:67 | no window buttons; new: ui/page.rs back button and swipe from the left edge; a sheet goes by a tap beside it or a pull down; Escape is Back (input.rs), in the terminal it is the shell's
- [x] Escape or Cancel closes a dialog, without doing anything | - | main.rs:277 | new: ui/sheet.rs, ui/cards.rs `Question`
- [x] The keyboard shows while a text field has focus and hides otherwise | - | main.rs:487 | only while the shell's window is active; re-checked on return; new: ui/keyboard.rs, drawn by the UI itself
- [x] Pages never focus a field by themselves | - | main.rs:258; store.rs:253; only.rs:279 | new: no page opens with a field focused (the terminal opens its keyboard)
- [x] Long lists scroll; long names and texts wrap | - | ui.rs:67 | new: ui/scroll.rs, ui/layout.rs
- [x] Dark theme | - | main.rs:517 | new: crates/mship-liquid/theme.toml

## Behaviour everywhere: notices, toasts, errors

- [x] Toasts, 4 s | - | main.rs:100 | new: ui/toast.rs: 4 s and a little more for a long one
- [x] A refused request is a toast with mothershipd's sentence | `{ok:false,error}` | main.rs:104,117 | many polls swallow errors instead (noted per line); new: ui/mod.rs; pages also say it where it was touched
- [x] `mothershipd is not running` / `mothershipd restarted` / `unexpected answer: …` | - | broker.rs:91,192,207 | requests have no timeout; new: broker.rs; an answer that can't be read is only logged
- [x] "Needs attention" on the store and a VM's page | `check.run` | selfcheck.rs:210 | new: ui/pages/store.rs `attention`, ui/vmpage.rs `notice`
- [x] Anything mothershipd changes shows at once on the open page | `subscribe topics=["power","vms","handover","host","handles","keys"]`, `cpu` while its page is open | main.rs:578; broker.rs:62 | new: broker.rs, ui/mod.rs; `cpu` while a page that wants it is open

## Behaviour everywhere: reconnecting and resting

- [x] Lost daemon: retried every 2 s, topics subscribed again | `subscribe` | broker.rs:62 | new: broker.rs
- [x] On loss all state is dropped and pages are told; waiting requests fail | - | broker.rs:80 | lists empty until the daemon is back; new: broker.rs, model.rs: on purpose the last state stays and the home screen says mothershipd isn't running; waiting requests fail
- [x] While unseen nothing is polled or redrawn | seen = `holders.display` is `host` or absent, and `participants.mothershipOS.state != "screen_off"` | main.rs:315; broker.rs:140 | `unsubscribe topics=["host","cpu"]`; timers skip (main.rs:176); new: model.rs, ui/mod.rs, broker.rs (`host` and `cpu` unsubscribed)
- [x] Seen again: what changed is delivered, clock and store line at once | `subscribe` | main.rs:323; broker.rs:140 | `keys` is never held back; new: the store's state is asked for with the clock (ui/mod.rs `learn`)

## Behaviour everywhere: page arguments and "only" mode

- [x] `mship-shell` without arguments: the whole shell | - | only.rs:62 | new: `mship-home` (main.rs)
- [x] `--page phone`, `store`, `store:<search>`, `vm:<id>`, `terminal` | - | only.rs:36 | id: not empty, no leading `.`, no `/`; anything else: message with usage, exit 2; gone on purpose: one program draws every page, there is no `--page` (args.rs)
- [x] One process: a later call hands its page over and ends | - (`$XDG_RUNTIME_DIR/mship-shell-page.sock`, line `<page>\n` → `ok\n`, 10 s) | only.rs:84,99,233 | a dead process's socket is taken over; no `XDG_RUNTIME_DIR`: failure; gone on purpose: one program, nothing to hand over
- [x] The new page replaces the old one, dialogs closed | - | only.rs:252,262 | gone on purpose: one program, nothing to hand over
- [x] Window app_id `mship-shell-page` on workspace `page`, brought to the front | - | only.rs:23,282 | built once `vms` is there, at most 0.5 s wait; gone on purpose: GTK and sway
- [x] Back from the page (arrow, Escape, swipe, close) returns to the home screen | - (`workspace number 1`) | only.rs:180,287 | keyboard hidden; the process ends unless a terminal is open; gone on purpose: no second window; Back goes a page up (ui/page.rs)
- [x] Only mode has no Home, clock, power menu, or subscription to `keys` | - | only.rs:174 | gone on purpose: no such mode
- [x] Development: `MSHIP_SHELL_PAGE=phone/performance/check/store/vm:<dir>` opens that page after 2 s | - | main.rs:604 | anything else: Phone; gone on purpose: `--sim` (args.rs) and examples/shot.rs make the pictures of any page

## ops mothershipd has and the GTK shell never uses

Ops (`crates/mship-core/src/api.rs`):

- `hello` → `{daemon, release, topics}`
- `vm.list` (the shell takes topic `vms`)
- `vm.rename vm name` (empty name: the package's again; 40 characters at most, not another VM's name)
- `vm.display vm on` (the presenter's)
- `handles.list` (topic `handles` is used)
- `handover.status`, `handover.states`, `handover.assoc` (topic `handover` is used)
- `handover.give vm items when`, `handover.release vm`, `handover.toggle`, `handover.screen on`
- `owner.set device="wifi" owner="host"/"vm:<dir>"`
- `screen.toggle`, `screen.status`
- `cpu.guard`
- `power.set_vote` (root only)

Fields and values never sent:

- `power.set key="sleep_delay"` (s with the screen off before suspending, default 10)
- `ssh.passwd user="root"`, `ssh.addkey user="root"`
- `vm.wake reason` other than `user`; `vm.sleep by_guest=true`, `alarm_ms`
- `battery.set end_threshold` between 50 and 59, or any value off the list

Data sent to the shell and never shown:

- `VmInfo.last_stop` (`clean` / `unplugged` / `killed` / `failed`: data may have been lost, or it still runs)
- `VmInfo.package_name, display_mode, output, workspace, memory_mb` (`memory_mb` counts the package's cap too)
- `GroupInfo.summary` (how it is shared, and why it can't wake the sleeping phone); `HandleInfo.service, caps, sharing, direction, wake`
- `PowerState.contract, version`; `SleepStats.last_wake, alarm_ms, irq`
- `WifiStatus.present`; `SshStatus.active` (socket really listening), `keys.root`
- `BtStatus.name, pairable`; `BtDevice.icon, trusted, bonded, rssi`
- `CpuStatus.limit`, `CpuPolicy.cpus, max` (max only as the drop-down's choice)
- `PowerStatus.screen, conf.sleep_delay`; `BatteryStatus.behaviour, end_threshold` (the driver's, not `conf`)
- `HostStatus.owners, ssh`
- `StoreVm.sha256`; `Report.took_ms`, `Item.id`, `Area.icon`

Dead code: `batt_text` (main.rs:497) is called nowhere.
