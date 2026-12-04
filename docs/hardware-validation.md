# Windows 11 hardware validation

## Current status

Not run. Research and documentation were produced on Linux without Joy-Cons or a Windows Bluetooth adapter. A successful Linux test, cross-compilation, or Windows executable launch does not prove Bluetooth discovery, pairing, HID availability, or reconnection works.

The experiments below are for a person at a Windows 11 computer. Do not run pairing/removal remotely or automatically. Use normal user permissions, the installed Microsoft Bluetooth/HID stack, and no added drivers. A standard Windows consent dialog is allowed; opening Settings to pair is not part of the acceptance path.

See [API notes and sources](<windows-api-notes.md>) for the contracts behind these experiments. Connect and Disconnect remain unsupported. Do not enable them based on an anecdotal wake success.

## Record the environment first

Use original Switch Joy-Con (L) and (R). Record controller model/firmware if known, Windows edition/build, adapter model/driver version, whether third-party controller tools are running, and whether the executable is packaged or unpackaged. Do not install such tools just for this test. Record any existing filters/remappers because they may alter HID observations.

Keep a nearby Switch from taking the controllers during the test, without changing PC pairing state as a workaround. Charge the controllers first. Do not imply that pairing the PC cannot affect another host's controller association.

Run these read-only commands in a normal Windows PowerShell session:

```powershell
Get-ComputerInfo -Property WindowsProductName, WindowsVersion, OsBuildNumber
Get-PnpDevice -Class Bluetooth -PresentOnly |
    Select-Object Status, FriendlyName, InstanceId
```

Microsoft documents [Get-PnpDevice](https://learn.microsoft.com/en-us/powershell/module/pnpdevice/get-pnpdevice). Keep full IDs locally because Bluetooth addresses can identify personal hardware. Redact them before publishing diagnostics.

## Start the GUI and CLI

From the directory containing the built Windows executables:

```powershell
.\joypair.exe
```

Expected: a small pairing window, not a console-first workflow. It should remain responsive during discovery and a pairing attempt. No elevation prompt, driver installation, or Settings launch is an accepted dependency.

In another normal PowerShell window:

```powershell
.\joypair-cli.exe --help
.\joypair-cli.exe scan --seconds 15
.\joypair-cli.exe watch
```

Stop watch with Ctrl+C when the observation is complete. The CLI accepts `--seconds` in the range 1..300 for scan, pair, and remove. This is the CLI observation deadline, not a guarantee that Windows canceled an in-flight operation by that time. `pair` and `remove` locate their exact AEP ID through discovery first. A discovery deadline is distinct from proof of a pairing result. After any deadline, scan again before deciding whether to retry.

Copy the full AEP ID shown by scan into a quoted variable. Do not use the name as the target:

```powershell
$id = Read-Host 'Paste the full AEP device ID from scan'
```

AEP IDs are identifiers, not PINs. Do not enter a credential in this prompt.

Logs are written per process under `%LOCALAPPDATA%\JoyPair\logs`. Keep them local. List recent logs for the run with:

```powershell
Get-ChildItem -LiteralPath (Join-Path $env:LOCALAPPDATA 'JoyPair\logs') |
    Sort-Object LastWriteTime -Descending |
    Select-Object -First 5 Name, Length, LastWriteTime
```

If those artifacts or command switches are absent in the build under test, record that as a test failure. Do not substitute an invented command.

## Experiment 1: discovery and absent hardware

1. With both controllers unavailable, run a 15-second scan. Cached paired devices may appear, but none should be labeled usable only because it is paired.
2. Put only L into pairing mode with its physical SYNC button. Observe whether a matching Classic AEP appears. Record full ID, address, name, IsPresent, IsPaired, and CanPair where the build exposes them.
3. Repeat with only R. Keep the observations separate.
4. Make the controller unavailable again and observe watch for up to 60 seconds. If no absence transition arrives, record the stale observation and elapsed time. Do not invent an instant-off guarantee.
5. Test an unavailable/disabled local adapter only if a person deliberately makes it unavailable. The app must report empty discovery or a concrete adapter/API error, remain responsive, and never request admin access to repair it.

Pass: discovery targets Classic AEPs, L and R remain independent, cached pairing is not described as a live connection, and absent hardware is handled without crash or endless UI blocking.

## Experiment 0: Bluetooth radio off

The first live attempt on 2026-11-02 began with Bluetooth off. The app then said Ready and allowed Remove, which failed with a generic status. Run this experiment first in any new environment.

1. Turn Bluetooth off in Windows. Launch JoyPair. The window must say Bluetooth is off, not Ready, and Pair and Remove must be disabled before any Windows mutation.
2. Scan while it is off. The window must stay responsive, keep reporting off or unknown, and never ask for elevation or turn the radio on.
3. Turn Bluetooth on manually. Within a few seconds, or after Scan, the radio indicator must change to on and controller actions become available without restarting the app.
4. Repeat with a disabled or hardware-switched radio if the hardware allows it. Disabled and airplane states are not the same observation as off.
5. Record the exact screen text, whether actions were blocked, and the log entries from radio transitions.

Pass: the off state is visible and blocks pairing and removal, no radio state is changed by the app, and turning Bluetooth on recovers without a restart. A build that says Ready while Bluetooth is off fails.

## Experiment 2: pair L independently

Only perform this when the person explicitly intends to create this Windows association. If the controller is already paired, test the already-paired path first. Do not remove its pairing merely to force a first-pair scenario.

With L physically in pairing mode:

```powershell
.\joypair-cli.exe pair "$id" --seconds 60
.\joypair-cli.exe scan --seconds 15
```

Perform the corresponding Pair button test in the GUI on a later appropriate run, not as a concurrent competing attempt.

Record the PairingRequested ceremony if exposed, supported ceremony flags, final DevicePairingResultStatus or HRESULT, elapsed time, consent UI, and subsequent pairing/HID observations. A final status `Paired` or `AlreadyPaired` proves an association outcome only.

Expected baseline: ConfirmOnly can be accepted for the selected controller. This is unverified for Joy-Con hardware. If Windows requires a PIN or another ceremony, preserve the exact error and stop that pairing experiment. Do not enter guessed `0000`, `1234`, a blank PIN, or a reversed address. The generic Microsoft API does not establish a Joy-Con PIN recipe.

Pass: L can be paired without Settings, R is not required or modified, errors are actionable, and HID availability is not fabricated on pairing success. A different required ceremony is a real support gap, not a passed test.

## Experiment 3: pair R independently and check multiple identities

Repeat experiment 2 using R's own AEP ID while L remains paired. Then leave both awake while watching.

Pass: separate paired flags and HID evidence for each physical controller. Pairing R must not remove, relabel, or replace L. If available, repeat with two L controllers or two R controllers to detect name/side-only joins. Product/vendor IDs identify a model, not a unique device.

## Experiment 4: HID evidence and input validation

Use read-only PnP snapshots before pairing, after pairing, while awake, and after the controller is unavailable. These commands provide independent OS observations, not proof of report delivery:

```powershell
$hid = Get-PnpDevice -Class HIDClass -PresentOnly
$hid | Select-Object Status, FriendlyName, InstanceId
$hid | Get-PnpDeviceProperty -KeyName `
    DEVPKEY_Device_ContainerId, DEVPKEY_Device_Parent, DEVPKEY_Device_HardwareIds |
    Select-Object InstanceId, KeyName, Data
```

[Get-PnpDeviceProperty](https://learn.microsoft.com/en-us/powershell/module/pnpdevice/get-pnpdeviceproperty) documents these property queries. Compare changes on the specific controller, not the mere existence of any HID device. A HIDClass devnode snapshot and a HID DeviceInterface notification are related evidence, not identical APIs.

For each controller record:

- AEP ID and normalized Bluetooth address.
- Bluetooth DeviceInterface address and actual PnP ContainerId, if available.
- Correlated HID DeviceInterface path and PnP ContainerId.
- Vendor/product IDs and usage page/usage for the actual collection.
- Arrival/removal timestamps and the GUI/CLI evidence label.

Do not substitute `System.Devices.Aep.ContainerId` for PnP `System.Devices.ContainerId`. They refer to different documented object kinds. If the address/container bridge is missing or ambiguous, Unknown is the correct result.

The current availability model observes HID interfaces. It does not itself establish a successful open or input read. A claim of actual input usability needs an additional bounded native HID probe, not just these snapshots:

1. Use Microsoft's [HID enumeration/open sequence](https://learn.microsoft.com/en-us/windows-hardware/drivers/hid/finding-and-opening-a-hid-collection) to obtain the present collection path and open it as a normal user, sharing access appropriately.
2. Record successful open or the exact Win32 access/sharing error.
3. Make a bounded overlapped `ReadFile` request on the intended input collection while the person presses one button. Cancel outstanding I/O and close the handle on deadline/removal.
4. Record whether a report arrives and changes consistently with that controller, then repeat for the other controller.
5. Do not send undocumented output/feature reports to enable a mode just to manufacture a positive result. If a mode change is required, document and review it as separate functionality.

No `hid-probe` subcommand is currently promised. The native probe above is a follow-up implementation experiment, not an executable feature already delivered. Microsoft warns against using repeated `HidD_GetInputReport` calls as a continuous input strategy in [Obtaining HID Reports](https://learn.microsoft.com/en-us/windows-hardware/drivers/hid/obtaining-hid-reports).

Pass for interface observation: exact physical identity is supported by OS evidence, and removal/unknown observations are represented honestly. Pass for actual input usability: a real open/read succeeds. Do not combine those two pass criteria.

## Experiment 5: persistence and manual wake

After a successful intentional pairing:

1. Close the GUI and CLI. Relaunch and scan with the controller unavailable. The OS pairing should still be reported, with no fabricated current HID availability.
2. Wake the controller manually without Remove or Pair. Observe watch for up to 60 seconds. Record whether HID returns, not an assumed reconnection.
3. Repeat across controller idle/sleep and host sleep/resume. Record observation latency and whether watchers recover.
4. After saving other work, have the person reboot Windows and repeat the unavailable/awake observations.
5. Repeat with the second controller to show independence.

Pass: pairing persists across app exit and power/sleep conditions unless the person explicitly removed it, another host/controller action changed it, or one of the opt-in automatic modes is enabled. A failure to reconnect is a reported limitation. Outside that mode, no automatic unpair/re-pair, radio toggle, service toggle, or device disable/enable is allowed.

Connect and Disconnect stay disabled even if manual wake works. A future implementation requires a documented API, ordinary-user verification, both controllers, persistent pairing before/after, and repeatable tests across at least the target adapter configurations.

## Experiment 8: immediate unpairing and automatic pairing

These modes intentionally remove pairings. Run them only if the person wants that tradeoff.

1. With both controllers paired, enable **Unpair when a controller disconnects** and confirm the warning.
2. Leave one controller connected and let the other sleep. Record whether only the sleeping controller's pairing is removed, and that it happens on the first positive disconnect report rather than after a delay.
3. Let both controllers sleep. Record whether both pairings are removed without waiting for the first controller to be re-paired.
4. Confirm other Bluetooth devices are untouched, and that turning Bluetooth off prevents any removal. Confirm an unknown link state does not remove a pairing.
5. Put the unpaired controller in SYNC mode. Record whether JoyPair pairs it automatically and whether the HID interface appears.
6. Leave immediate unpairing off, enable **Automatically pair any discovered Joy-Con**, and put an unpaired Joy-Con that JoyPair did not unpair in SYNC mode. Record whether it is paired.
7. Repeat one full cycle to catch a retry loop or a stale target. Disable each mode and confirm the corresponding action stops.
8. Close JoyPair while a controller is unpaired and verify it stays unpaired until the person pairs it.

Pass: removals happen only for disconnected Joy-Cons while the radio is on and immediate unpairing is enabled; connected controllers and other devices are untouched; automatic pairing acts only on endpoints named Joy-Con (L) or Joy-Con (R) with `CanPair` evidence; SYNC-mode appearances lead to one automatic pairing, not a loop; disabling stops everything.

## Experiment 9: optional controller input and virtual gamepad

This layer is off by default. Run it only for a game or emulator that cannot use the controller directly.

1. Launch JoyPair with input monitoring off. Confirm the input view says that no controller reports are being read and that pairing still works.
2. Turn on **Read controller input**. Connect Joy-Con (L), Joy-Con (R), and a Pro Controller in turn. Confirm each appears with the correct kind, Bluetooth or USB link, battery, buttons, sticks, and raw IMU values. Sticks and IMU must be labeled uncalibrated.
3. Press every button and move both sticks on each controller. Confirm the pressed chips and stick positions follow the controller, and that releasing them returns to neutral.
4. Turn on **Virtual Xbox 360 controller** with merge enabled. Confirm the window says ViGEmBus was detected and that an Xbox 360 controller appears in Windows' game controllers list. In a simple XInput test, verify face-button positions, D-pad, sticks, shoulder buttons, triggers, Back/Start, and Guide. Then enable **Swap A/B and X/Y** and confirm the labels change while positions do not.
5. Turn merge off. Confirm separate virtual pads appear for the left and right Joy-Con and that each maps its stick and available buttons without claiming a full Pro Controller layout.
6. Disable input monitoring. Confirm the virtual controllers are unplugged and no controller state continues to update.
7. On a machine without ViGEmBus, enable virtual output. Confirm the window says the driver is missing, that pairing and input monitoring still work, and that JoyPair did not try to install a driver.
8. With Steam Input enabled for the controller, observe whether the game sees duplicate input. Record it. The input layer should be turned off when a game or Steam already handles the controller.
9. Close JoyPair while a virtual pad is plugged in and confirm it is removed. If the process is killed, check for a stale virtual controller and document manual removal.

Pass: input monitoring is opt-in, matches HID reports, and stops when disabled. Virtual pads are created only when requested, are reported honestly, and are removed on shutdown. Missing ViGEmBus is a clear non-fatal state. No rumble, DSU motion, key remapping, DS4, or HidGuardian behavior is claimed.

## Experiment 6: deadlines, cancellations, and error paths

- Start a legitimate pair attempt, then make the selected controller unavailable. Verify a finite error/deadline and continued UI responsiveness.
- With an interactive Windows consent request pending, let the person reject it. Record the precise result rather than reporting success or automatically retrying.
- A person can run `pair "$id" --seconds 1` for a short-deadline trial. A discovery timeout might occur before PairAsync starts; do not mistake it for proof of WinRT cancellation.
- Attempt Pair for an already paired controller. It must not unpair it or claim a new HID connection.
- Launch an overlapping attempt only deliberately. Expect serialization or a clear OperationAlreadyInProgress result, not repeated background retries.
- Close the window during an operation. Reopen and scan to reconcile actual state. Cancellation may race with success and is not rollback.
- If a watcher cannot initialize or HID correlation fails, verify the display says unknown/error rather than paired equals connected.

Pass: finite user-visible outcomes, no stale event overriding a later state, no leaked active pairing handler, and no automatic removal of a pairing.

## Experiment 7: explicit removal, last and optional

This deletes the Windows association. Do it only when the person wants that selected controller forgotten. It is not cleanup for earlier experiments and not a workaround for reconnect failure.

GUI: select Remove for the exact device, inspect the confirmation, and cancel once to verify cancellation makes no change. Confirm only if removal is intended.

CLI, only after that decision:

```powershell
.\joypair-cli.exe remove "$id" --confirm
.\joypair-cli.exe scan --seconds 15
```

Pass: only the selected association is removed, the other controller is untouched, the result is reported, and no "Disconnect" terminology hides the persistent effect. An absent controller can still have a remembered association; preserve the exact OS removal result rather than requiring it to be awake without evidence.

## Reconnection experiments

The 2026-11-30 protocol experiments are recorded in [reconnect-experiments.md](reconnect-experiments.md). They found that `0x08 0x00` is safe, that `0x05` reports stored host information, and that `0x06 0x01` can reconnect but is not reliable on the reference Realtek adapter. Immediate unpairing made reconnection strictly worse because it removes the Windows link key on disconnect.

## Evidence table

Copy this table for each Windows/adapter configuration. Keep NOT RUN until the experiment is actually performed.

| Experiment | Result | Evidence or limitation |
| --- | --- | --- |
| Small normal-user GPUI launch | NOT RUN | No Windows runtime available during research |
| Classic L discovery | NOT RUN | Hardware required |
| Classic R discovery | NOT RUN | Hardware required |
| L independent pairing and actual ceremony | NOT RUN | Hardware required |
| R independent pairing and actual ceremony | NOT RUN | Hardware required |
| Distinct AEP/address/PnP/HID identity | NOT RUN | Hardware required |
| Present HID observation and removal | NOT RUN | Hardware required |
| Native HID open and input read | NOT RUN | Additional bounded probe required |
| Persistence after app exit | NOT RUN | Hardware required |
| Controller/host sleep and manual wake | NOT RUN | Hardware required |
| Persistence after reboot | NOT RUN | Hardware required |
| PIN/unsupported ceremony failure | NOT RUN | Actual ceremony required |
| Deadline/cancel and late success reconciliation | NOT RUN | Windows runtime required |
| Explicit selected-device removal | NOT RUN | Optional destructive user decision |
| Immediate unpair after disconnect, including both controllers | NOT RUN | Opt-in destructive mode |
| Auto-pair any discovered Joy-Con in SYNC mode | NOT RUN | Opt-in automatic mode |
| Controller input HID reports and live button/stick/IMU state | NOT RUN | Hardware required |
| Virtual Xbox 360 controller and merged/split Joy-Con output | NOT RUN | ViGEmBus driver and game test required |
| Missing ViGEmBus driver is reported without failing pairing | NOT RUN | Driver-missing machine required |
| Connect/Disconnect | UNSUPPORTED | No verified implementation |

A build or unit-test pass may be recorded separately. It must never change these hardware rows to PASS.
