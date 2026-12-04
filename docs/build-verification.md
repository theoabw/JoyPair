# Build verification

Recorded 2026-11-30 for the 0.4.0 GPUI prototype with the optional controller input layer. The live Windows observations from earlier versions are kept because they still define the Bluetooth constraints.

## 0.4.0 checks performed

- `cargo fmt --all -- --check`: passed.
- `cargo test --locked --all-targets`: 68 host tests passed (59 shared model/input/UI/config tests, 3 CLI parsing tests, 6 process-isolated logging tests). The example targets contain no tests.
- `cargo clippy --locked --all-targets -- -D warnings`: passed.
- `cargo check --locked --all-targets --target x86_64-pc-windows-gnu`: passed.
- `cargo clippy --locked --all-targets --target x86_64-pc-windows-gnu -- -D warnings`: passed. This compiles the Windows Bluetooth worker, the tray, the GPUI Windows backend, the HID input worker, and the ViGEm client; it does not execute them.
- `cargo build --locked --target x86_64-pc-windows-gnu --bins` (debug): passed. Debug GPUI builds compile HLSL at runtime, so the Linux cross-build does not need the Windows SDK shader compiler.
- Native Windows release build: passed on the reference Windows 11 desktop with Rust 1.100.1, Visual Studio 2022 17.12.4, and the Windows 11 SDK. `joypair.exe` is 9,486,848 bytes and `joypair-cli.exe` is 1,805,312 bytes.
- Windows application icon: a multi-size icon is embedded as resource ID 1, the ID GPUI loads for its window class. `LoadImage` on the built executable returned a valid `HICON` for ID 1, and `ExtractAssociatedIcon` returned the same icon. The desktop shortcut points at the executable and uses its icon. The Windows tray uses the same 32x32 RGBA mark.
- Windows launch, window render, and settings layout: passed with the 0.4.0 release build. The GPUI window reported `Bluetooth is on`, showed both Joy-Cons as separately linked and paired, and rendered the pairing view and the new Input & gamepad view. The input view showed the warning, live controllers, both opt-in controls, merge and swap, ViGEmBus detection, the merged output badge, and the BetterJoy credit. The window was moved to a second monitor for capture, then minimized; no pairing or removal operation was sent during the input checks.
- Linux design preview: not captured in this environment. The window builds and the pure UI state tests pass; the research VM has no reliable GPUI presentation path, so the native Windows launch is the visual check.

### Ad hoc controller input check

The debug build was run on the reference Windows 11 machine with two physical Joy-Cons connected over Bluetooth:

- `joypair-cli input` opened both controllers and decoded reports. It showed Joy-Con (L) at battery 6/8 and Joy-Con (R) at 4/8, near-center sticks, and changing raw IMU values. Button chips stayed neutral while no button was held.
- `joypair-cli input --virtual` created a merged virtual pad. Windows listed `Xbox 360 Controller for Windows` and `XInputGetState` returned success, increasing packet numbers, and live left/right stick values while the physical sticks moved. A driver-side `ERROR_NO_MORE_ITEMS` (259) during target startup is retried instead of being reported as a failure.
- The GPUI input view rendered the optional-layer warning, both controllers, battery bars, stick pads, button chips, raw IMU, the four opt-in controls, the ViGEmBus status, the merged output badge, and the BetterJoy credit.
- The owner's saved config was restored after the check.

This is ad hoc evidence, not completion of the formal hardware checklist. Rumble, DSU motion, key remapping, DS4, HidGuardian, and SNES/N64 were not implemented or tested.

### 0.4.0 changes under test

- The window is a native GPUI application. `eframe` and egui are no longer dependencies.
- Immediate unpairing and automatic pairing remain independent, opt-in, and off by default; the old `grace_seconds` key is ignored.
- A separate **Input & gamepad** view is off by default. It monitors HID reports, can create a virtual Xbox 360 controller through ViGEmBus, supports merged or split Joy-Cons, and can swap A/B and X/Y.
- The view warns that Steam Input, recent SDL, and native controller backends may already handle Joy-Cons and that a virtual pad can duplicate input.
- BetterJoy (MIT) and the public reverse-engineering notes are credited in the README, NOTICE, and input view.

### Build restriction

GPUI 0.2.2 compiles Windows release shaders with `fxc.exe` on the build host, so a `--release` cross-build from Linux fails when it looks for `shaders_bytes.rs`. Build the release on Windows. A debug cross-build compiles the shaders at runtime and works on Windows 11, which ships `d3dcompiler_47.dll`.

## Live Windows observations

The 0.1.0 executable was copied to the Windows 11 desktop over SSH and launched by the owner. The window opened, listed a paired and disconnected Joy-Con (R), and reported HID unknown. The machine had been woken over Wake-on-LAN that same session.

Two failures from that run shaped 0.1.1:

- **Bluetooth was off and the app said Ready.** The radio state was never checked, so Pair and Remove stayed available and Windows returned a generic removal failure. 0.1.1 reads radio state through the read-only WinRT `Radio` API and blocks mutations unless a powered-on radio was observed.
- **The removal error was misleading.** Windows returned `DeviceUnpairingResultStatus::Failed` (an unknown failure). The app added its own `0x80004005`, which looked like a real Windows diagnostic. 0.1.1 reports the actual result status and separates it from API failures.

A later read-only probe with `BluetoothFindFirstDevice` and `fIssueInquiry = FALSE` found both controllers remembered and authenticated but not connected:

```text
name="Joy-Con (L)" address=... remembered=true authenticated=true connected=false
name="Joy-Con (R)" address=... remembered=true authenticated=true connected=false
```

That is consistent with the pairings persisting while the radio was off. No pairing was changed by the probe.

The 0.1.1 executable was then launched on the same machine. Its log records the version, an initial watcher generation, `Bluetooth radio state changed state=Bluetooth on`, and a second watcher generation after the radio came up. That is live evidence for the radio path, not for pairing or HID input.

## Reconnect investigation

The owner paired both controllers, then reported that a paired controller would not reconnect after it slept and that only removing and re-pairing restored it. A read-only capture during a button press showed no new link: the only events were `HidBth` "out of range" warnings, and the BTHENUM arrival times stayed at the pairing.

Documented reconnect candidates were tested directly and all failed:

- `PairAsync` on the already-paired endpoint returned `AlreadyPaired` and created no link.
- `BluetoothSetServiceState` with the HID service GUID returned `ERROR_INVALID_PARAMETER` (87).
- `BluetoothEnumerateInstalledServices` returned service data without a lasting link.

The adapter is a Realtek 8851BE combo card exposed as USB `VID_0BDA&PID_B850`, driver `2.1068.2401.1602` (April 2024). Windows logs `BTHUSB` event 18, "cannot store Bluetooth authentication codes (link keys) on the local adapter", and Windows Update offered no driver update. The host accepts incoming connections and is discoverable, so this is not the Windows "allow connections" switch.

No custom driver is proposed: the failure is before HID, and replacing the Bluetooth HID profile would require a signed kernel driver and administrator install.

## Earlier auto-repair observations

These predate the immediate behavior in 0.3.0. They are kept as evidence for the destructive half of the cycle.

Auto-repair was enabled on the reference machine. The remove half worked: after both controllers slept, their Windows pairings were removed and the cached device list dropped to the two non-Joy-Con devices.

The automatic pair half did not fire at first. A read-only AEP dump while a controller was in SYNC mode showed `CanPair=true`, `IsPaired=false`, and both `IsPresent` and `DeviceAddress` missing. The candidate gate required presence, so it never selected the controller. 0.2.1 drops that requirement, derives the remote address from the AEP ID suffix when the property is absent, and refreshes discovery immediately and every 3 seconds while waiting for SYNC. A live auto-pair run is still needed to confirm the full cycle and its latency.

0.2.2 shortened the disconnect grace to 5 seconds and no longer restarted discovery mid-enumeration. 0.3.0 removes the grace period entirely and adds automatic pairing for any discovered Joy-Con. The discovery refresh now waits for enumeration to finish, then waits 2 seconds before another attempt.

## Research and review

Microsoft's Classic AEP discovery, custom pairing, unpairing, device-property identity, HID evidence, and read-only radio contracts informed the implementation. Review caught and fixed container-identity assumptions, stale watcher state after failure, cancellation before a mutation, pairing readiness gating, controller actions unnecessarily blocked by discovery, synthetic error codes, and result-versus-reconciliation reporting. The [API notes](windows-api-notes.md) link the primary sources.

## Not verified

The formal physical-controller checklist has not been completed. An ad hoc HID open/read and virtual gamepad run are recorded above, but controller power-off timing, radio off-to-on recovery, desktop consent flow, tray behavior, standard-user API permissions, pairing persistence, and physical adapter-reset recovery are still unverified. Unknown Joy-Con pairing ceremonies may require implementation changes. Connect and Disconnect remain unsupported, and the app no longer claims that a button press will reconnect a paired controller.

DSU motion (UDP 26760), rumble, key remapping, DualShock 4 emulation, HidGuardian, and SNES/N64 support are not implemented. Merged and split mapping, battery, buttons, sticks, and raw IMU have unit coverage and an ad hoc live check, not a completed game-by-game compatibility matrix.

Immediate unpairing and automatic pairing have unit coverage for their decision logic, but the full Windows cycle still needs the physical-controller procedure in [hardware validation](hardware-validation.md).

Use that checklist. A successful cross-build must not be used to mark any hardware row as passed.
