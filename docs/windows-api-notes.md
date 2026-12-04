# Windows Bluetooth API notes

## Scope and evidence

JoyPair targets original Nintendo Switch Joy-Con (L) and Joy-Con (R) on Windows 11. Each controller is an independent device, not half of an application-level pairing transaction. The small pairing window is the primary interface; the CLI uses the same backend.

This document records Microsoft API contracts and implementation guidance, not successful hardware results. Research was performed on Linux without a Windows Bluetooth adapter or Joy-Cons. Windows consent behavior, actual Joy-Con pairing ceremony, HID identity correlation, input delivery, persistence, wake, and reconnection remain unverified. See [the hardware validation plan](<hardware-validation.md>) before declaring support.

Nintendo lists original Joy-Con communication as Bluetooth 3.0 in its [specifications](https://www.nintendo.com/my/hardware/switch/modal/specs/joy-con.html?width=960). This is the Classic Bluetooth path, not a BLE advertisement/GATT implementation. Joy-Con 2 and third-party lookalikes are outside the initial validation scope.

## Required behavior

- Pair L or R independently through Windows APIs without opening Settings.
- Use the standard Windows Bluetooth/HID stack as a normal user. Do not install drivers, request elevation, change radio configuration automatically, or disable devices.
- Windows owns the pairing association. Closing the window, exiting the CLI, a scan timeout, sleep, and controller power loss must not remove it.
- Keep remembered pairing, current radio observations, HID interface observation, and actual input usability separate.
- Only an explicit, confirmed Remove action may call `UnpairAsync`. Never unpair as a reconnect, timeout, cancellation, or error-recovery workaround.
- Connect and Disconnect remain unsupported until a documented approach is tested on hardware. Do not label Pair or Remove as those actions.

## Classic discovery with DeviceWatcher

Use `DeviceInformation.CreateWatcher` with `DeviceInformationKind.AssociationEndpoint` and this protocol-scoped AQS selector:

```text
System.Devices.Aep.ProtocolId:="{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}"
```

Microsoft documents the [Classic and LE protocol identifiers and AEP selector construction](https://learn.microsoft.com/en-us/windows/apps/develop/devices-sensors/enumerate-devices-over-a-network). The BLE protocol is a different GUID. Do not use the HID GATT service as the discovery selector for original Joy-Cons. Do not restrict the main watcher to unpaired devices: paired, powered-off devices must still be represented.

Request relevant properties explicitly and tolerate absent values:

| Property | Documented type | Meaning |
| --- | --- | --- |
| `System.Devices.Aep.DeviceAddress` | String | Remote protocol address, used for identity correlation |
| `System.Devices.Aep.IsPaired` | Boolean | Remembered association, source of `Pairing.IsPaired` |
| `System.Devices.Aep.CanPair` | Boolean | Source of `Pairing.CanPair` |
| `System.Devices.Aep.IsPresent` | Boolean | Currently live/discovered by the protocol |
| `System.Devices.Aep.IsConnected` | Boolean | Protocol-level connection observation |
| `System.Devices.Aep.ContainerId` | GUID | AssociationEndpointContainer identity, not a guaranteed PnP container identity |

The [device properties reference](https://learn.microsoft.com/en-us/windows/apps/develop/devices-sensors/device-information-properties) explicitly says paired AEPs are cached and automatically returned by later queries. Finding an AEP does not establish current usability. An absent property is unknown, not false. `IsConnected` is supplementary evidence, not proof of an accessible HID collection or working input.

Use the full AEP ID as the operation target. A familiar name such as `Joy-Con (L)` is a discovery hint and side label, not unique identity or authentication. Multiple controllers can have the same name. Never merge two L controllers or assign a nearby HID device by name alone.

Subscribe before `Start` to Added, Updated, Removed, EnumerationCompleted, and Stopped. Maintain a map keyed by ID and apply updates as partial updates to the existing `DeviceInformation`. Initial EnumerationCompleted does not stop monitoring. Stop returns before the watcher is fully stopped, and queued events may still arrive. Wait for Stopped before restarting the same watcher. Use generation IDs or equivalent ownership so stale callbacks cannot modify a new scan. See [DeviceWatcher lifecycle](https://learn.microsoft.com/en-us/uwp/api/windows.devices.enumeration.devicewatcher).

AEP removal means the endpoint left that watcher result set. It does not itself authorize erasing a remembered pairing. Reconcile remembered state on a new enumeration.

## Custom pairing and ceremonies

Microsoft's [pairing guide](https://learn.microsoft.com/en-us/windows/apps/develop/devices-sensors/pair-devices) documents this sequence:

1. Obtain the selected AEP `DeviceInformation` and its `Pairing.Custom` object.
2. Register `PairingRequested` before starting `Custom.PairAsync`.
3. Advertise only ceremonies the application actually implements.
4. Check `PairingKind` in the handler and respond using the matching Accept overload.
5. Await and interpret the final pairing result. An async operation completing without a transport exception is not necessarily a successful pairing.
6. Remove the handler on every terminal path and re-enumerate pairing and HID state.

A conservative initial implementation supports `ConfirmOnly`. A user pressing Pair authorizes that specific selected controller attempt. The handler may call parameterless `Accept()` only for `ConfirmOnly`. This is a testable baseline, not a claim that every Joy-Con/adapter combination chooses this ceremony.

| Ceremony | Required handling | Initial policy |
| --- | --- | --- |
| `ConfirmOnly` | Confirm intent, then `Accept()` | Supported baseline |
| `ProvidePin` | Obtain the actual device PIN, then `Accept(pin)` | Unsupported without a validated PIN flow |
| `DisplayPin` | Display supplied PIN for entry/confirmation on remote device, then `Accept()` | Unsupported for initial Joy-Con flow |
| `ConfirmPinMatch` | Show supplied PIN and obtain real confirmation it matches the remote device, then `Accept()` | Unsupported for initial Joy-Con flow |
| Credential/address ceremonies | Use corresponding credential/address API and user flow | Outside scope |

The [DevicePairingKinds reference](https://learn.microsoft.com/en-us/uwp/api/windows.devices.enumeration.devicepairingkinds) defines the distinct ceremony actions. [DevicePairingRequestedEventArgs](https://learn.microsoft.com/en-us/uwp/api/windows.devices.enumeration.devicepairingrequestedeventargs) provides `GetDeferral` for asynchronous UI interaction. Acquire a deferral before returning from a callback that needs a UI round trip, and complete it on acceptance, rejection, cancellation, and failure. Do not block the UI thread waiting for pairing.

### Joy-Con PIN caveats

No Microsoft API reference inspected specifies a Joy-Con PIN, guarantees `ConfirmOnly`, or documents a universal Joy-Con ceremony. The application must report the observed ceremony and result rather than claim this is solved from documentation alone.

- Never guess `0000`, `1234`, an empty string, a reversed Bluetooth address, or a PIN copied from Wii controller instructions.
- `Accept()` for ConfirmOnly is not the same operation as `Accept("")` for ProvidePin. A no-PIN ceremony is not evidence that a PIN ceremony accepts an empty PIN.
- A Joy-Con has no screen or conventional numeric keyboard. A requested display/match/input ceremony needs investigation, not a fabricated successful confirmation.
- Supplying only ConfirmOnly may produce `RequiredHandlerNotRegistered` if another ceremony is required. Describe this as an unsupported ceremony and preserve the exact result, not as an instruction to remove and re-pair.
- [DevicePairingProtectionLevel.None](https://learn.microsoft.com/en-us/uwp/api/windows.devices.enumeration.devicepairingprotectionlevel) specifies no minimum protection level. It is not a guaranteed PIN bypass or a replacement for handling the requested ceremony. Do not silently weaken protection to force a pairing result.
- Legacy [BluetoothAuthenticateDevice](https://learn.microsoft.com/en-us/windows/win32/api/bluetoothapis/nf-bluetoothapis-bluetoothauthenticatedevice) treats a null passkey as a request for its wizard, not a documented no-PIN shortcut. [BluetoothAuthenticateDeviceEx](https://learn.microsoft.com/en-us/windows/win32/api/bluetoothapis/nf-bluetoothapis-bluetoothauthenticatedeviceex) uses method-specific authentication callbacks. Neither page supplies a Joy-Con-specific recipe. These are not automatic fallback implementations.

The pairing guide says desktop custom pairing can show Windows-generated consent UI. "Without Settings" is the requirement. "Silent", "no system dialog", and "headless pairing" are not guarantees. A CLI attempt can still require an interactive signed-in Windows session and consent.

### Results, timeouts, and cancellation

Treat `Paired` and `AlreadyPaired` as association outcomes, not HID availability. Preserve other [DevicePairingResultStatus](https://learn.microsoft.com/en-us/uwp/api/windows.devices.enumeration.devicepairingresultstatus) values in diagnostics, including AccessDenied, NotReadyToPair, AuthenticationTimeout, AuthenticationFailure, ProtectionLevelCouldNotBeMet, RequiredHandlerNotRegistered, RejectedByHandler, OperationAlreadyInProgress, and PairingCanceled. Do not collapse all failures into "controller off" or "wrong PIN".

Use a finite application deadline. Keep the WinRT operation object and invoke [IAsyncInfo.Cancel](https://learn.microsoft.com/en-us/uwp/api/windows.foundation.iasyncinfo.cancel) on timeout/cancellation. Dropping a Rust future or timing out a receive channel is not evidence that Windows stopped the operation. Microsoft's [asynchrony guidance](https://learn.microsoft.com/en-us/windows/apps/develop/cpp-winrt/concurrency-2#canceling-an-asynchronous-operation-and-cancellation-callbacks) explains cancellation propagation and potential response latency.

Cancellation is not rollback. The DisplayPin reference explicitly warns pairing can still happen after application cancellation. Report timeout/cancellation, reject late user decisions for that operation, then refresh the OS association state. Do not auto-unpair if a late success appears. Avoid concurrent pair/remove attempts on the same endpoint, and do not start replacement attempts while an earlier operation is still live.

## HID availability and identity

A separate DeviceInterface watcher must observe HID collection arrival/removal independently of the Classic AEP watcher. Microsoft documents [HidDevice selectors and access](https://learn.microsoft.com/en-us/uwp/api/windows.devices.humaninterfacedevice.hiddevice). The native desktop alternative is [finding and opening a HID collection](https://learn.microsoft.com/en-us/windows-hardware/drivers/hid/finding-and-opening-a-hid-collection): obtain the HID class GUID, enumerate present interfaces with SetupAPI, obtain the device path, and open it with CreateFile. Native [device notifications](https://learn.microsoft.com/en-us/windows/win32/devio/registering-for-device-notification) are another arrival/removal option. These user-mode paths do not require a custom driver.

Distinguish the evidence levels:

1. **Paired**: an association exists.
2. **HID interface observed**: a presently enumerated/enabled HID DeviceInterface is correlated to that exact controller.
3. **HID access verified**: opening the intended collection succeeded with the required access.
4. **Input verified**: a bounded input read produced a report attributable to that controller.

An interface arrival is stronger than a pairing flag, but it is not evidence that input was read. A denied/open-failed handle does not necessarily mean the controller is powered off. Other software, access policy, an exclusive handle, a missing profile, or a stale interface can affect it. Watcher failure or ambiguous identity should show Unknown/Unavailable with its reason, not Connected.

Use these identity rules:

- HID `System.Devices.ContainerId` identifies a PnP DeviceContainer.
- `System.Devices.Aep.ContainerId` identifies an AssociationEndpointContainer. The property reference does not promise those two GUID namespaces are interchangeable.
- If an actual PnP `System.Devices.ContainerId` is supplied on a related endpoint/interface, it can be compared with the HID PnP container. Treat absent/null GUIDs as no evidence.
- A stronger bridge is a Bluetooth DeviceInterface watcher using [BluetoothDevice.GetDeviceSelector](https://learn.microsoft.com/en-us/uwp/api/windows.devices.bluetooth.bluetoothdevice.getdeviceselector), requesting its PnP ContainerId and `System.DeviceInterface.Bluetooth.DeviceAddress`. That [Bluetooth address property is documented as String](https://learn.microsoft.com/en-us/windows/win32/properties/props-system-deviceinterface-bluetooth-deviceaddress), not UInt64. Join its exact normalized address to AEP DeviceAddress, then its PnP ContainerId to HID ContainerId. Property availability and the join still need hardware validation.
- Normalize Bluetooth address punctuation/case defensively and reject malformed addresses. Do not use partial address substring matches or display names. If multiple conflicting containers match an address, leave availability unknown.
- Match vendor/product/usage information to the intended collection as an additional check, not as unique physical identity. Two controllers may share these values. Original Joy-Con identifiers and actual collection usage must be recorded on hardware rather than inferred from a Microsoft generic HID example.

For actual input validation, Microsoft recommends continuous input via [ReadFile](https://learn.microsoft.com/en-us/windows-hardware/drivers/hid/obtaining-hid-reports), with bounded/overlapped I/O as needed. Do not continuously poll `HidD_GetInputReport`: Microsoft warns some devices do not support it and may become unresponsive. A read timeout is no report observed, not conclusive proof that pairing failed. Do not send undocumented Joy-Con feature/output reports as an availability probe.

## Persistence, wake, and unsupported controls

Windows pairing and device caches provide the remembered-device baseline. Application preferences may remember labels, but must never fabricate current pairing state from an application file. On launch, rescan OS state; on sleep/resume, refresh watchers and invalidate stale availability. Powered-off controllers may remain paired and visible as cached AEPs indefinitely.

`BluetoothDevice` exposes [ConnectionStatus and ConnectionStatusChanged](https://learn.microsoft.com/en-us/uwp/api/windows.devices.bluetooth.bluetoothdevice). Its documented public methods do not expose a general Classic HID Connect/Disconnect pair. Closing an object or HID handle releases that application's resources; it is not a proven remote disconnect. Pairing an already paired controller is not a proven reconnect command.

[BluetoothSetServiceState](https://learn.microsoft.com/en-us/windows/win32/api/bluetoothapis/nf-bluetoothapis-bluetoothsetservicestate) is also not an approved connect/disconnect substitute. Microsoft says enabling/disabling a service installs/removes the corresponding driver. Do not toggle HID service state, disable/enable PnP devices, remove bonds, toggle the radio, or use undocumented IOCTLs to emulate these buttons.

The initial UI should explain: "Connect and Disconnect are not supported yet. Wake the controller manually; JoyPair observes whether its HID interface appears." That text must not promise successful reconnection. Automatic reconnect behavior and persistent pairings after controller sleep, host sleep, reboot, and use with another host need the hardware matrix.

### Reconnect attempts do not establish the link

On the reference Windows 11 desktop, a paired controller that went to sleep never produced a new Bluetooth link when a button was pressed. The System log showed only `HidBth` warnings that the device went out of range, and the BTHENUM device arrival time stayed at the original pairing. This is consistent with the controller not paging the host, or the host adapter not accepting the page.

Three documented candidates were tested against physical Joy-Cons and none created a link:

| Attempt | Result |
| --- | --- |
| `DeviceInformationPairing.PairAsync` on an already-paired endpoint | `AlreadyPaired`; no link, no HID |
| `BluetoothSetServiceState` with the HID service GUID | `ERROR_INVALID_PARAMETER` (87); no link |
| `BluetoothEnumerateInstalledServices` (SDP query) | returned service data; no lasting link |

The host radio accepted incoming connections (`BluetoothIsConnectable` true) and was discoverable, so a disabled "allow connections" setting was not the cause. No documented user-mode call in the inspected surface forces a Classic HID connection.

The adapter was a Realtek 8851BE combo card exposed as `USB\VID_0BDA&PID_B850`, driver `2.1068.2401.1602` from April 2024, and Windows logged `BTHUSB` event 18, "cannot store Bluetooth authentication codes (link keys) on the local adapter". That warning plus the observed behavior points at the adapter firmware or driver, not at the app.

Consequences for the product:

- Do not claim that a button press reliably reconnects a paired controller on every adapter.
- Do not remove, reset, or re-pair a device to recover a link unless the user has enabled the explicit opt-in automatic modes described below.
- Do not add a custom Bluetooth or HID driver: the failure is before HID, and a replacement profile needs a signed kernel driver and administrator install.
- The honest options are an updated vendor driver, a different adapter known to handle Classic HID reconnect, or preventing the disconnect in the first place.

### Opt-in automatic modes

When the adapter cannot reconnect, a fresh pairing is the only recovery that was verified on the reference machine. JoyPair offers to automate that cycle only when the user turns it on and confirms the destructive half:

- **Immediate unpairing** removes the Windows pairing on the first observation where Windows positively reports the Joy-Con as disconnected. There is no grace period. Unknown link evidence never triggers removal, connected controllers and non-Joy-Con devices are untouched, and the radio being off stops all automatic removal.
- **Automatic pairing** pairs an unpaired Joy-Con that reports it can pair and appears in SYNC mode. When enabled, it covers any discovered Joy-Con, not only the controller whose pairing was just removed. A failed attempt is retried after 30 seconds while the controller remains visible, and a fresh pairing is held until Windows reports a live link so it is not removed immediately.
- A missing `System.Devices.Aep.IsPresent` value is not treated as absence, and a missing `DeviceAddress` is derived from the AEP ID suffix when possible.

This is a deliberate tradeoff, not a fix for the underlying adapter behavior: while immediate unpairing is on, a sleeping controller has no saved pairing and must be put in SYNC mode to come back.

Live observation on the reference machine: while an unpaired Joy-Con was in SYNC mode, the AEP reported `Pairing.CanPair = true` and `IsPaired = false`, but `System.Devices.Aep.IsPresent` and `System.Devices.Aep.DeviceAddress` were absent. An auto-pair gate that required presence therefore never fired. The implementation now treats `CanPair` as the eligibility signal, parses the remote address from the AEP ID suffix when the property is missing, and rejects only known mismatches or ambiguous same-side candidates. This is a Windows property-availability quirk, not a documented guarantee.

### Optional HID input and virtual gamepad

The optional input layer is separate from pairing and off by default:

- It opens the HID collection with usage page 1 and usage 5 for Nintendo vendor `0x057E`, product IDs `0x2006` (Joy-Con L), `0x2007` (Joy-Con R), and `0x2009` (Pro Controller).
- It sends output report `0x01` subcommands `0x40` (IMU on), `0x48` (vibration on), and `0x03` (standard full input mode `0x30`). Reports are decoded from the first 49 bytes; Windows may pad a read to the caller's buffer size.
- Battery, buttons, 12-bit sticks, and the first IMU frame are decoded without SPI calibration, so stick center and IMU values are labeled uncalibrated. A future version can read SPI factory calibration.
- Virtual output uses the ViGEmBus device interface through `vigem-client`. The driver is optional and installed separately. A newly plugged target can reject updates with `ERROR_NO_MORE_ITEMS` (259) while it initializes; those errors are retried instead of treated as fatal.
- The layer does not implement the DSU UDP motion server, rumble output, keyboard remapping, DualShock 4 emulation, HidGuardian, or SNES/N64 controllers.

Input and XInput behavior was informed by BetterJoy by David Khachaturov (MIT). See the repository `NOTICE` file.

## Normal-user and packaging limits

Use the current signed-in user's desktop session and fail clearly on AccessDenied. Microsoft WinRT reference pages include app capability requirements, particularly `bluetooth`, and `HidDevice` has manifest device capability requirements for app-container scenarios. Do not assume UWP manifest declarations and an unpackaged Rust desktop executable have identical access rules. Validate the actual packaged/unpackaged artifact as a non-admin account before claiming install-free support. Consent and policy are not defects to bypass with elevation.

No Windows hardware behavior in this document has been executed or validated in the Linux research environment.
