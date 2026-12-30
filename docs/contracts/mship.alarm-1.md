# mship.alarm 1.x

The VM's alarms ring on time while it and the phone sleep. Handle `alarm:0`, shared: every VM has its own next alarm, no assignment.

- **Works:** the guest's clock with an alarm (crosvm), one timer of the phone for the earliest alarm of all sleeping VMs.
- **Works:** on nio and polaris the phone's RTC wakes phone and VM for a sleeping PixelOS; on nio an alarm of the Clock app came 5 ms after it was due.
- **Not verified:** on polaris, how late an alarm of an app comes.
- **Not implemented:** an alarm that switches the phone on.

## Guest view
With the slot, the platform's real-time clock has an alarm that wakes the system: an ARM PL031 (`arm,pl031`; Linux: `rtc-pl031`, `/dev/rtc0`), with an
interrupt. There is no agent and no message. The guest's kernel uses it like a phone's: Linux's `alarmtimer` programs it for the next
`CLOCK_REALTIME_ALARM`/`CLOCK_BOOTTIME_ALARM` timer before each suspend (Android's AlarmManager, systemd's `WakeSystem=`).

- The clock counts whole seconds, UTC, from the phone's clock.
- The alarm is an interval from the moment it is set: a change of the phone's clock while the guest sleeps doesn't move it.
- An alarm in the past, or due while the guest is on its way down, is due at once: the guest runs again.
- The guest's `CLOCK_BOOTTIME` includes the time it slept. Its wall clock is right after the resume.
- A guest that is switched off, or was killed, has no alarm.

## Caps
`accuracy_ms` (1000: never earlier, at most this much later than set, once the phone runs), `early_ms` (3000: the VM is resumed this long before the alarm, so
that it runs when it is due), `from_power_off` (false).

`wake` (every handle that can wake has it, [hardware-handles.md §2c](../hardware-handles.md#2c-what-wakes-the-phone)): whether the alarm works
while the phone is suspended.

## A phone that can't wake for it
No alarm is lost for the battery: while a sleeping VM has an alarm set, a phone whose `wake` says no stays awake (the VM itself still sleeps). Settings ›
Power votes and `mship power` name the reason.

## Slot
`"alarm": {"contract": "mship.alarm", "version": "1.0", "required": false}`. A VM without it has the
platform's plain clock, a PL030 without an alarm: older guests may have no other driver.

**History:** 1.0 (2026.1) initial.

**Implementation:** crosvm's PL031 (`host/gpu/patches/crosvm/0015-pl031-rtc-with-alarm.patch`) sends the time left until the alarm with `vm.sleep` as the guest
suspends. mothershipd (`crates/mothershipd/src/alarm.rs`, `power.rs`) keeps it per VM and sets one `CLOCK_BOOTTIME_ALARM` timer 3 s before the
earliest; the kernel programs the phone's RTC for it at each suspend. When it runs out, mothershipd resumes the VMs that are due and no
other. crosvm asks for the wake itself if its guest is still suspended when the alarm is due (mothershipd was restarted meanwhile).
