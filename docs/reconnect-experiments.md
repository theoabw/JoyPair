# Joy-Con reconnection experiments, 2026-11-30

## Scope

These experiments tested whether the Joy-Con can be made to reconnect to the existing Windows pairing without a custom driver. They used the reference Windows 11 desktop with the Realtek 8851BE combo adapter (`USB\VID_0BDA&PID_B850`, driver `2.1068.2401.1602`), one left Joy-Con (`PID 2006`) and one right Joy-Con (`PID 2007`), and the shipped 0.4.0 HID code paths.

The tests used a small, separate `hidapi` probe. It is not part of the shipped JoyPair binary. The probe opened the Nintendo HID interface, sent the normal initialization (`0x40 01`, `0x48 01`, `0x03 30`), then sent additional subcommands and observed reports.

JoyPair itself was stopped before the clean runs. Its configured `auto_repair` was still enabled, and that mattered: one early run was invalidated because JoyPair removed the controller's link key as soon as the reboot disconnected it.

## Commands tested

| Subcommand | Purpose |
| --- | --- |
| `0x08 0x00` | Enable Triggered Broadcom Fast Connect and low-power SLEEP, as the Switch does after every connection |
| `0x05` | Query the page list state, a read-only check for stored host addresses and link keys |
| `0x06 0x01` | Reboot and reconnect in page mode |

The reboot test sent `0x06 0x01`, dropped the HID handle, then polled for the HID interface and for `0x30` input reports. A device node appearing was not treated as success; only live reports counted.

## Results

### `0x08 0x00`

Both controllers acknowledged the command with status `0x80`. Input continued before and after the command:

- Right: 135 `0x30` reports in 2 seconds before, 134 in 2 seconds after.
- Left: 135 before, 134 after.
- The subsequent 5 second reads produced 333 and 334 reports.

No disconnect, error, or report-mode change was observed. The command is safe on this hardware.

### `0x05`

Both controllers returned `01` in the first reply byte. That means the controller reports a host list with addresses and link keys. It does not prove that the current Windows link key is valid, but it does rule out the simple case of a controller that has forgotten every host.

### `0x06 0x01` with JoyPair running

The first reboot test was invalidated by the application:

- The reboot disconnected the right Joy-Con at 23:16:31.
- `BTHUSB` event 10 at 23:16:34 reported that the right controller was no longer paired and its link key was removed.
- A physical button press could not reconnect it because the Windows pairing had been removed.
- JoyPair was configured with immediate unpairing, so it performed the removal itself.

This is a product finding, not a protocol finding: immediate unpairing destroys the state that controller-initiated reconnection needs.

### `0x06 0x01` with JoyPair stopped

The clean run used the right Joy-Con only, with the pairing intact and no application running.

Cycle 1:

- HID node appeared after 6.5 seconds.
- Reads at 6.5, 17.7, and 28.9 seconds returned zero reports, with `ERROR_DEVICE_NOT_CONNECTED` (`1167`) on some attempts.
- At 39.3 seconds, live reports started: 315 `0x30` reports in 5 seconds.
- This was a real reconnect, but it took about 39 seconds.

Cycle 2:

- HID node appeared after 5.5 seconds.
- Reads at 16.0, 27.9, 41.0, 54.1, 67.2, and 80.4 seconds all returned zero reports. Some attempts reported `1167`; later attempts returned no data without an error.
- The device node was present while the HID link was not usable.
- A physical button press did not restore it.
- The run was stopped after more than 80 seconds.

System log during the clean run showed repeated `HidBth` event 2 warnings: "Bluetooth HID device either went out of range or became unresponsive." No `BTHUSB` link-key removal occurred while JoyPair was stopped.

### Pairing recovery

After the failed cycle the controller was still paired in the registry but had no working link. Pairing it again returned `AlreadyPaired`; Windows would not re-establish the link that way. The recovery was:

1. Remove the right controller association with explicit confirmation.
2. Put the controller in SYNC mode.
3. Pair again.

The first re-pair attempt failed with `AuthenticationTimeout`. A second attempt, with the controller held in SYNC mode while the scan was running, succeeded and reported `Paired (0)`. `joypair-cli input --seconds 5` then read the right controller at battery 4/8 with live stick and IMU data.

The left controller was still paired but asleep at the end of the tests.

## Interpretation

The evidence does not support "the Joy-Con cannot reconnect." It does support "this host cannot do it reliably."

- `0x06 0x01` can produce a real reconnect: one cycle did, after about 39 seconds.
- The next cycle failed even with the pairing intact, produced a stale HID node, and did not recover on a button press. That is the same class of failure described in the original report.
- `0x08 0x00` is accepted and should be sent during initialization, but it did not make the second cycle reliable.
- `0x05` says the controller still holds host information. The failure is in link establishment or HID service setup, not simply a controller that forgot its pairing.
- Immediate unpairing is actively harmful. It removes the Windows link key on every disconnect, which guarantees that the controller cannot reconnect until it is paired again.

The 39 second success makes a protocol-only workaround plausible, but not dependable. The stale node followed by `1167` points at the Windows HID or adapter link, not at a missing subcommand alone. A custom driver could add a host-initiated connection path, but it would still use the same Realtek firmware and Microsoft stack. It is not justified until a known-good adapter is tested.

## Recommended next steps

1. Stop treating immediate unpairing as the default recovery. Preserve the pairing and attempt a reconnect first. Unpair only when the user explicitly asks.
2. Send `0x08 0x00` during initialization. It is safe, it matches the Switch, and it costs one subcommand.
3. Add a bounded reconnect action that sends `0x06 0x01` while a HID handle is open, then waits and reports whether live reports return. Do not report success because a PnP node exists.
4. Add a `0x05` diagnostic so the app can report whether the controller still has a host list.
5. Test a known-good USB Bluetooth adapter with the same controllers before considering a profile driver.
6. Test the same Realtek adapter under Linux with `btmon` and `ReconnectMode`. No Bluetooth adapter was available on the Linux development VM, so this was not run.

## Full HCI capture, 2026-12-01

A second round captured raw HCI rather than only application reports. Wireshark 4.7.4 `etwdump` converted a BTHPORT ETL into HCI H4. The BTHPORT trace was started with the `HCI`, `HCIRAW`, and `L2CAP` keyword bits (`0xE000000000000003`). Two tracing-only registry values were set for the capture:

- `MaxEtwBytes = 1024`
- `EtwDropLargeEvents = 0`

`EtwLogSensitiveData` was left disabled. The `Link Key Request Reply` appears malformed in Wireshark because Windows redacts the key parameters by default. That is a capture artifact, not evidence that the command is malformed on the wire.

### Right Joy-Con sleep and wake

The controller initiated connection attempts for the right Joy-Con address over roughly 130 seconds. For each attempt the host sent `Accept Connection Request`, followed by `Link Key Request Reply` and the usual link setup commands. The capture shows:

- six `Accept Connection Request` commands for the right Joy-Con;
- one `Connect Complete` event at 64.1 seconds;
- no HID L2CAP channel on PSM `0x0011` or `0x0013`;
- one 364-byte L2CAP CID `0xf088` packet, consistent with SDP;
- repeated controller-initiated retries about every 11 seconds;
- no successful HID report stream.

The connection was accepted repeatedly, but link establishment did not complete until one late attempt, and HID was never brought up.

### Left Joy-Con with RtkBtManServ stopped

`RtkBtManServ` was stopped with rollback files exported first. The left Joy-Con was then put to sleep and woken. The HCI result was the same shape:

- `Accept Connection Request` for the left address at 21.0 seconds;
- `Link Key Request Reply`;
- `Remote Name Request Complete`;
- no `Connect Complete` and no HID L2CAP channels in the capture window.

Stopping the Realtek device-manager service did not change the failure.

### Interpretation

The failure is below the HID profile. Windows and the controller exchange connection and link-key commands, but the link does not complete. A replacement `HidBth` profile driver cannot fix this stage, because it is never reached. The remaining suspects are:

- link-key storage or authentication in the Windows Bluetooth port and Realtek firmware;
- the Realtek lower filter `RtkBtFilter`;
- the adapter's link establishment behavior;
- the host stack's key handling.

The recurring `BTHUSB` event 18 reports that Windows cannot store authentication codes on the local adapter. The controller-side host list was present (`0x05 = 01`), so this is not a controller that forgot its pairing. A host stack that stores link keys on the host and supplies them on demand, such as Linux BlueZ, is the next comparison.

## Kernel-layer tests, 2026-12-01

### RtkBtManServ stopped

The service was stopped with driver and registry rollback exported first. A left Joy-Con sleep and wake still ended with `Accept Connection Request`, `Link Key Request Reply`, `Remote Name Request Complete`, and no `Connect Complete` or HID L2CAP channels. The user-mode Realtek service is not the cause.

### RtkBtFilter removed

`RtkBtFilter` was removed from the adapter's `LowerFilters`, and the machine was rebooted. The Realtek adapter and both Joy-Con PnP nodes came back. Both controllers remained paired but their Windows Bluetooth links stayed disconnected, and button presses produced no HID reports. The filter removal did not improve reconnection.

The filter and service were then restored, the machine was rebooted again, and both controllers were re-paired. Both are usable again.

### HID device node restart

The BTHENUM parent node and the Bluetooth HID service node for the right Joy-Con were restarted individually through `pnputil`. Neither created a `HID-compliant game controller` child for that controller, and no input returned. The stale HID interface cannot be repaired by restarting the existing node; re-pairing is still required.

### Linux through WSL2 USB/IP

WSL2 on kernel 6.18.33 has `btusb` and the RTL8851B firmware path. The adapter was attached through `usbipd`. Linux reached `btusb`, found the firmware, and began the Realtek download, but the firmware command failed with `-32`, and the `vhci_hcd` connection closed. The adapter returned to Windows and `usbipd` was uninstalled.

This is a USB/IP transport failure, not a verdict on native Linux. The firmware upload did not complete over the virtual host controller.

## Windows and Linux firmware images differ

The Windows Realtek package and Linux ship different `RTBTCore` ROM patches:

| Image | Size | SHA-256 prefix | Header payload length |
| --- | --- | --- | --- |
| Windows `rtl8851b_bt_fw_rom_patch.dat` | 56,736 bytes | `ba5b4b252a04d5a2` | `0xDD71` |
| Linux `rtl8851bu_fw.bin` | 49,760 bytes | `7fcf88c00b2548a5` | `0xC231` |

Both start with the `RTBTCore` magic and share the same tail structure, but the patch build and length differ. The Windows build has additional payload. This means the filter-removal test was not a clean comparison of the same firmware: without `RtkBtFilter`, the Windows driver may not have loaded the normal Win patch at all. The no-improvement result cannot be attributed to the filter alone.

It also means a native Linux test would change both the host stack and the firmware image. If native Linux works, the next step must separate those variables, for example by running standard BlueZ and then the HCI user channel with the same Linux firmware.

## Windows raw HCI with BTstack and WinUSB, 2026-12-01

The built-in Realtek Bluetooth function was bound to WinUSB and BTstack's Windows WinUSB port was used against it. This removed the Windows Bluetooth stack from the adapter for the duration of the test.

Changes required to make the probe work:

- Add `0BDA:B850` to BTstack's Realtek firmware table.
- Compile the Realtek chipset code into the Windows WinUSB port.
- Select product ID `0xB850`, set the firmware folder, and enable custom pre-init.
- Enable SSP auto-accept and a required encryption key size of 7.
- Remove `ENABLE_SCO_OVER_HCI` because the adapter does not expose the expected isochronous interface.
- Fix the Windows transport command path. It set the USB control-transfer length to `sizeof(size)` instead of `size`, so every HCI command was sent as a four-byte transfer.
- Provide both `rtl8851bu_fw` and `rtl8851bu_config` in the working directory. The firmware was the Windows `RTBTCore` image; the config was the six-byte Linux config. Without the config file, the loader read the firmware and then failed silently.

Result:

- BTstack reached `BTstack up and running on <local-bd-addr>`.
- The right Joy-Con paired over BTstack.
- `SSP User Confirmation Request` was auto-accepted.
- `HID Host connected` and `HID Descriptor available` were printed.
- No manual Windows Bluetooth pairing was involved; WinUSB owned the adapter.

The first connection was real, but reconnection was not solved. The supervisor's direct `hid_host_connect` attempts returned `0x04` (page timeout) after the controller left the connected state. Putting the controller in SYNC mode did not make those direct pages succeed in that run. The simple HID host demo has no Joy-Con-specific inquiry or reconnection policy, so it is not a 100-cycle solution.

The Realtek driver was restored by deleting the WinUSB package, reinstalling `rtkfilter.inf`, scanning for hardware, and starting `RtkBtManServ`. No reboot was required. Both Joy-Cons were re-paired to Windows and verified with live input.

### Connectable page scan

A second WinUSB run added `gap_connectable_control(1)`, interlaced page scan, and page-scan activity to the HID host. The right Joy-Con paired and connected again. Pressing SYNC to disconnect produced a real `HID Host disconnected` event. The reconnect supervisor then received `0x0c` (command disallowed) on every retry and never re-established the link.

That is not a valid sleep/wake test because SYNC can put the controller into pairing mode. It does show that page scan alone is not the missing piece. A proper manager still needs inquiry, connection-state timing, and controller-state handling.

The Realtek driver was restored again without a reboot. Both Joy-Cons were re-paired to Windows; the right controller was verified with live input. The left controller's link was connected but its HID child was stale at the end of the test.

### Joy-Con sleep subcommand attempt

A third probe added the Joy-Con output report `0x01`, subcommand `0x06`, argument `0x00`, scheduled three seconds after the HID descriptor. That is the normal sleep command the console uses.

The controller did not accept the host page at startup in that run, so the HID descriptor never became available and the sleep command was never sent. No sleep/wake result was produced. The same connection-policy failure remains.

The Realtek driver was restored again without a reboot. Both Joy-Cons were re-paired to Windows and verified with live input.

### Harness pacing fix, code only

The combined harness was changed to sleep one controller at a time. It now waits for the selected controller to disconnect, retries up to three times if it remains connected, then sleeps the other controller, and only then waits for both button wakes. The cycle loop remains in one process.

The build succeeds. The revised harness has not been bound or run. No driver change was made in this step.

The harness timer was then consolidated to a single scheduled callback, with a 30 second wake timeout and per-controller measurements. The incoming-connection timestamp is recorded and the HID-connected timestamp prints the reconnect duration in milliseconds. A guard prevents duplicate timer scheduling.

The revised timing build has not been bound or run. No driver change was made in this step.

A further static check found that every sleep report used packet number 0. Joy-Con subcommands use a cycling packet number, so retries could be ignored. The harness now keeps a per-controller packet counter and advances it on each sleep request.

The timing and packet-number build has not been bound or run. No driver change was made in this step.

### One-bind sequential cycle attempt

The sequential harness was run with three cycles. Both controllers connected and both descriptors were available. The harness slept the left controller, confirmed disconnect, then slept the right controller and confirmed disconnect. The left-then-right pacing fix worked.

The wake phase printed the prompt, but the 30 second timeout expired before the manual button presses reached both controllers. The incoming connections arrived after the timeout, when the harness had already marked the test failed. No reconnect timing was accepted.

The wake timeout has been raised to five minutes for an interactive run. No further binding was performed.

The harness was then extended with per-controller sleep latency, reconnect duration, an over-two-second counter, and a final summary. It still builds cleanly.

The five-minute timeout and summary build has not been bound or run.

### Continuous page scan for reconnect latency

The manager used page scan activity `0x50, 0x12`, which scans for only part of each interval. For the two-second target, page scanning was changed to `0x1000, 0x1000`, the maximum interval with a full window. This removes host page-scan latency at the cost of continuous radio activity while the manager is running.

The change builds. It has not been bound or run.

### Visible console runner for the next bind

`run-harness.cmd` starts the harness in a visible PowerShell window and tees its output to `harness.log`. This avoids the delay between a chat prompt and a manual button press, which caused the 30 second timeout in the previous session.

The script has not been run. No driver change was made in this step.

### Joy-Con player LED command

Joy-Con player LEDs are not a link indicator. They are set by HID subcommand `0x30`. Windows does not send it, and neither did the probe, so the LEDs staying off is not evidence that the link failed.

The harness now sends subcommand `0x30` when the HID descriptor becomes available: right Joy-Con player 1, left Joy-Con player 2. This gives the next session a visible connection cue.

The LED build has not been bound or run. No driver change was made in this step.

### Automated WinUSB bind and restore

The WinUSB package was exported from the installed `oem38.inf` package into `winusb-package`. Two scripts now handle the adapter without Zadig:

- `bind-winusb.ps1` installs the exported WinUSB package, removes the Realtek package, rescans, and verifies `DEVPKEY_Device_Service = WinUSB`.
- `restore-realtek.ps1` removes the WinUSB package, reinstalls `rtkfilter.inf`, rescans, starts `RtkBtManServ`, and verifies `BTHUSB`.

Both scripts were run successfully through the elevated SSH path with no GUI and no UAC prompt. The driver bind and restore are now automated.

The driver swap still leaves the Windows HID children stale. Both Joy-Cons needed a SYNC re-pair after the bind and restore cycle. That is a controller action, not a driver approval step.

### Normal-button wake failure, 2026-12-03

The automated bind and harness run connected both Joy-Cons, sent both LED commands with status 0x00, and slept both controllers. Sleep latency was 205 ms for left and 250 ms for right.

After the normal button press, no controller-initiated connection arrived within 20 seconds. The HCI capture shows a Write Scan Enable with `0x03`, meaning inquiry and page scan were both enabled. The host was listening. No Connect Request appeared.

The custom sleep command therefore did not lead to a normal-button reconnect in this run. Earlier sessions showed that a SYNC press after sleep does produce an incoming connection with link-key reuse and Encryption Change. The difference is the wake action.

The HCI dump was deleted after the check because it contains link-key material.

### Stale custom link key, 2026-12-03

With the Switch powered off, the controllers were put in SYNC and the manager retried. It found both controllers but the HID connection failed with status `0x66`, which is `L2CAP_CONNECTION_RESPONSE_RESULT_REFUSED_SECURITY`.

The custom stack had an 88-byte link-key TLV from earlier pairings. Windows had since re-paired the controllers with different keys, so the stored custom key was stale. Deleting the TLV allowed the left controller to pair and open HID again. The right controller remained unstable and did not complete, so the normal-button wake test was not rerun cleanly.

The lesson is that the custom TLV must be cleared whenever Windows re-pairs the controllers, otherwise L2CAP refuses the connection with `0x66`.

### Restore script service repair

The first fully automated bind and restore removed the Realtek driver package and reinstalled it, but `RtkBtManServ` was not recreated. The adapter worked on `BTHUSB`, but the Realtek manager service was missing.

`restore-realtek.ps1` now checks for the service, copies `RtkBtManServ.exe` into `System32` if needed, creates the service, starts it, and verifies it is running before reporting success. The service was recreated successfully.

A custom TLV must still be cleared whenever Windows re-pairs the controllers, otherwise L2CAP refuses with `0x66`.

### Host page fallback, code only

Because a normal button did not make the controller page the host, the wake state now alternates host-initiated page attempts every 1.5 seconds when no controller is connecting. It stops inquiry before paging and resumes the normal cycle when a connection opens.

This gives a second wake path if the button puts the controller into page scan rather than making it page the host. The build succeeds and has not been bound or run.

The host-page path was then tested. Both controllers slept, and the host began paging the left controller every 1.5 seconds. Every page returned `0x04` page timeout. The right slot was not reached because the implementation retries the first idle slot. The normal button did not put either controller into page scan, and no controller-initiated connection arrived.

This confirms the wake failure is at the controller state after the sleep command, not at host page scan or page transmit.

A further run added the full Joy-Con setup sequence before sleep: set report mode 0x30, enable IMU, enable vibration, and set the player LED. All four subcommands returned success on both controllers. Sleep latency stayed around 208 ms left and 234 ms right.

The normal button still did not make either controller reconnectable. Host pages continued to return 0x04 page timeout. Full initialization therefore does not change the sleep/page-scan behavior.

The public protocol notes describe `0x06 0x00` as disconnect/sleep with page scan, and `0x01`, `0x02`, and `0x04` as reboot/reconnect or pair modes. The observed controller does not enter page scan after `0x00` under this stack, despite the description.

The next candidates are a full-length 49-byte output report, the `0x06 0x01` reboot/reconnect mode, and the `0x06 0x04` HOME mode. None has been tested.

The reverse-engineering notes also show that the Switch sends subcommand `0x08 0x00` after every connection. That sets Triggered Broadcom Fast Connect and LPM mode to SLEEP, which is required for normal-button wake. The probe had never sent it.

The setup sequence now sends `0x08 0x00`. The first test could not start because the WinUSB bind left a pending reboot, so the adapter did not reach HCI. This command is the strongest remaining candidate and needs a clean reboot and one test.

The Realtek driver was restored again without a reboot. Both Joy-Cons were re-paired to Windows and verified with live input.

### Consolidated two-controller cycle harness, 2026-12-01

A single bind ran a three-cycle harness with both Joy-Cons connected. This avoided the earlier pattern of rebinding for each code change.

The harness connected both controllers and descriptors were available. It then sent the sleep command to both controllers in immediate succession. The left controller accepted it and disconnected. The right controller did not disconnect, so cycle one could not complete and the remaining cycles never ran.

The likely cause is report pacing: two output reports sent back-to-back are not both processed. The harness needs per-controller spacing and retry before it can run the full matrix. The incoming interrupt fallback added for the button wake was not exercised in this run.

The Realtek driver was restored again without a reboot. Both Joy-Cons were re-paired to Windows and verified with live input.

### Incoming HID accept result

A later build stopped inquiry before accepting an incoming connection and logged the accept return value. After the sleep command and button wake:

- Incoming HID connection status 0x00.
- `hid_host_accept_connection` returned 0x00.
- No `HID connected` event followed within seven seconds.
- No two-second reconnect was measured.

With inquiry contention removed, the remaining failure is inside BTstack's incoming HID host acceptance or channel handshake, not in scanning or the radio.

The Realtek driver was restored again without a reboot. Both Joy-Cons were re-paired to Windows and verified with live input.

### Real sleep/wake attempt after the manager fix

The manager sent the right Joy-Con output report `0x01`, subcommand `0x06`, argument `0x00`. The send returned success, and the controller disconnected.

Pressing a normal button then produced a controller-initiated connection. The HCI sequence was:

- Connect Request
- Accept Connection Request
- Connect Complete
- Link Key Request
- Link Key Request Reply
- Encryption Change
- Read Remote Supported Features

That is the first confirmed button wake with the stored link key and encryption on the custom Windows stack. It proves pairing persists across the sleep cycle.

The HID connection then closed before `HID connected`, and a second incoming attempt began. No two-second measurement or completed HID reconnect was obtained.

The Realtek driver was restored again without a reboot. Both Joy-Cons were re-paired to Windows and verified with live input.

### Two-controller inquiry manager, 2026-12-01

A custom `example/joycon_host.c` replaced the fixed-address HID demo. It uses periodic inquiry, per-controller state, incoming HID acceptance, a 500 ms deferred connect after inquiry stops, and a two-controller slot table.

The first build found controllers but the baseband link dropped after 30 seconds because the manager never called `l2cap_init()`. The HCI trace showed `Connect Complete` with status 0, no L2CAP channel, and a remote disconnect after 30 seconds. Adding `l2cap_init()` and `sm_init()` fixed the HID layer.

The next build used invalid periodic-inquiry parameters. `Periodic Inquiry Mode` returned `Invalid HCI Command Parameters (0x12)` because inquiry length 8 was not less than the minimum period 8. The Bluepad32 values `3, 5, 4` are valid.

With valid inquiry the manager found and connected both Joy-Cons. Both printed `HID connected` and `HID descriptor status 0x00`.

The sleep test did not complete. In the final run only the left controller was found and the right did not connect, so the timed sleep command never ran. The manager remains a successful two-controller connection test, not the 100-cycle implementation.

The Realtek driver was restored again without a reboot. Both Joy-Cons were re-paired to Windows and verified with live input.

## Root cause solved on custom stack, 2026-12-03

After a clean reboot cleared the pending driver operations from the earlier WinUSB bind, live HCI captures and Joy-Con telemetry isolated four compounding issues. The first issue explains **both** the native Windows failure (`traces/r5.pcapng`) and the earlier BTstack failure:

### 1. Forced Role Switch on incoming reconnect (`Accept Connection Request` `role = 0x00`)

Both native Windows (`HCI_Accept_Connection_Request`, opcode `0x0409`, parameter `Role = 0x00` / Become Master) and the earlier BTstack harness (`hci_set_master_slave_policy(HCI_ROLE_MASTER)`) forced a baseband Role Switch to Master/Central when accepting an incoming connection from a waking Joy-Con on the Realtek RTL8851BE (`0BDA:B850`).

After that Role Switch, the Joy-Con opened and configured `HID-Control` (`PSM 0x0011`), then went silent and dropped with Supervision Timeout (`reason = 0x08`) about 10 seconds later without ever opening `HID-Interrupt` (`PSM 0x0013`).

Changing to **`Role = 0x01` (Remain Slave / Peripheral)** immediately restored normal-button reconnects (~217–371 ms).

### 2. Host-initiated `HID-Interrupt` deadlock

An earlier BTstack patch in `src/classic/hid_host.c` proactively called `l2cap_create_channel(..., PSM_HID_INTERRUPT)` from the host as soon as incoming `HID-Control` opened. On a normal-button wake, the Joy-Con replied `L2CAP Connection Response - Pending (0x0001)` and deadlocked until supervision timeout (`0x08`).

Reverting to the standard Bluetooth HID Host flow (waiting passively for the Joy-Con to initiate `PSM 0x0013`, which arrives ~130 ms after `HID-Control` finishes configuring) eliminated the deadlock.

### 3. Page Scan starvation and out-of-spec Interlaced Page Scan parameters

During the wake phase, the earlier harness ran continuous 5.12 s outgoing `hid_host_connect()` pages (always returning `0x04` Page Timeout because a sleeping Joy-Con wakes in Page Mode, not Page Scan) interleaved with Periodic Inquiry. That starved the adapter's Page Scan receiver so incoming Joy-Con pages were missed.

In addition, `gap_set_page_scan_activity(0x1000, 0x1000)` combined with `PAGE_SCAN_MODE_INTERLACED` violated Bluetooth Core Spec Vol 4 Part E §7.3.47 (`Page_Scan_Window <= Page_Scan_Interval / 2`). Switching to strictly passive Page Scan during wake (no outgoing paging, no inquiry, Inquiry Scan disabled) with valid interlaced parameters `(0x0080, 0x0024)` (80 ms interval, 22.5 ms window; `Command Complete` status `0x00`) caught every incoming button press.

### 4. Sniff Mode and Role Switch link policy

With `LM_LINK_POLICY_ENABLE_SNIFF_MODE | LM_LINK_POLICY_ENABLE_ROLE_SWITCH` enabled under `HCI_ROLE_SLAVE`, the Joy-Cons triggered `Mode Change` (Sniff) and `Encryption Key Refresh Complete` events during the ~130 ms gap between `HID-Control` and `HID-Interrupt`. In an earlier 3-cycle run, 3 of 8 reconnects dropped with `reason = 0x13` and retried after ~11 seconds (`max_ms = 11584`, `avg_ms = 4524`).

Setting **default and per-handle link policy to `0x0000`** (neither Sniff Mode nor Role Switch permitted) eliminated those retries completely.

### Verified Joy-Con telemetry (49-byte `OUTPUT 0x01` + `0x21` ACKs)

On both Joy-Con (L) and Joy-Con (R):

- Setup subcommands `0x03 0x30`, `0x40 0x01`, `0x48 0x01`, `0x30 <led>`, `0x08 0x00`, and sleep `0x06 0x00` all returned `0x21` ACK status `0x80`.
- Subcommand `0x05` (`Get page list state`) returned `0x01` on both controllers.
- SPI `0x5000` (shipment low-power flag) read `0xff` on both (Fast Connect / `SLEEP` active).
- SPI `0x2000` (pairing table) contained active `magic = 0x95` with the host's Bluetooth address populated via standard Bluetooth SSP. **Subcommand `0x01` manual pairing over Bluetooth is not required.**

### Verified 5-cycle normal-button wake results

With all four fixes applied (`Role = 0x01`, link policy `0x0000`, passive interlaced Page Scan `(0x0080, 0x0024)`, standard incoming `HID-Interrupt` wait, 49-byte `OUTPUT 0x01` reports) on the built-in Realtek RTL8851BE (`0BDA:B850`):

```text
SUMMARY cycles=5 reconnects=12 over_2000ms=0 max_ms=307 avg_ms=269
```

| Phase | Joy-Con (L) | Joy-Con (R) |
| --- | --- | --- |
| Startup wake (stored key, no SYNC) | 307 ms | 298 ms |
| Cycle 1 | 241 ms | 289 ms |
| Cycle 2 | 250 ms | 271 ms |
| Cycle 3 | 245 ms | 288 ms |
| Cycle 4 | 217 ms | 262 ms |
| Cycle 5 | 294 ms | 274 ms |

- **Reconnect success:** 12 / 12 on normal button presses, zero SYNC presses, zero retries.
- **Reconnect latency:** min 217 ms, avg 269 ms, max 307 ms (`0` over 2000 ms).
- **Sleep latency (`0x06 0x00` to disconnect `0x13`):** 115–176 ms.

The Realtek driver stack (`BTHUSB` + `RtkBtManServ`) was restored afterward and all link-key `.tlv` and HCI dump files were deleted.

## Native Windows `bthport.sys` slave-role investigation, 2026-12-03

Once `Role = 0x01` was proven to be the decisive fix, we tested whether stock Windows (`bthport.sys`) could be configured via registry to accept incoming Joy-Con connections as Slave, avoiding WinUSB or any second adapter.

### Live ETW test of `Slave Role COD Masks` and `RoleChangeEnabled`

The Windows registry contains `HKLM\SYSTEM\CurrentControlSet\Services\BTHPORT\Parameters\Slave Role COD Masks`, which defaults to 24 bytes covering three Class-of-Device `(mask, value)` pairs (`00001F00/00000400`, `00200000/00200000`, `00040000/00040000` for Audio/Video, Audio, and Rendering).

Appending a fourth entry matching Peripheral/Gamepad (`mask = 0x00001F00, value = 0x00000500`) and restarting the adapter (`pnputil /restart-device`) took effect immediately without a reboot, and proved the registry key works in the **opposite** direction:

- `Slave Role COD Masks` lists remote device classes that Windows forces **into the remote Slave role** (meaning Windows insists even harder on becoming Master).
- In the live BTHPORT ETW capture, Windows still sent `HCI_Accept_Connection_Request` with `Role = 0x00`, and then actively sent `HCI_Switch_Role (0x080B, Role = 0x00 Become Master)` twice and cleared the Role Switch bit in `Write Link Policy Settings (0x000E)`.

### Disassembly of `bthport.sys`

Inspecting `C:\Windows\System32\drivers\bthport.sys` (x86-64) confirmed that **both** `HCI_Accept_Connection_Request` (`0x0409`) command builders hardcode the `Role` parameter byte to `0x00` from a zeroed register:

- Site 1 (`0x140038a6a`): `xor r15d, r15d` -> `mov BYTE PTR [rbp-0x67], r15b` (`0x00`)
- Site 2 (`0x1401453ec`): `xor r14d, r14d` -> `mov BYTE PTR [rsp+0x69], r14b` (`0x00`)

Testing `RoleChangeEnabled = DWORD 0` likewise had no effect on `0x0409`. Neither registry values nor rebooting can make stock `bthport.sys` accept incoming connections with `Role = 0x01`. All test registry entries were restored to their original values immediately after the test.

## 2026-12-07 follow-up: Dual-Joy-Con stability, Linux `btmon` comparison, and Master/Sniff experiments

Extended dual-Joy-Con play sessions on Windows 11 (both ASUS USB-BT500 `0B05:190E` and integrated Realtek RTL8851BE `0BDA:B850`) showed that while single-piconet outgoing pairings ran cleanly for nearly an hour without hiccups, incoming normal-button wakes (where JoyPair accepts both Joy-Cons as Slave, `role = 0x01`, forming a 2-piconet scatternet) occasionally hit brief silence gaps or link drops roughly every 30-37 minutes as the two unsynchronized Joy-Con Master clocks drifted into phase overlap.

### Linux BlueZ `btmon` reference capture (`0BDA:4853`, BlueZ 5.88, kernel 7.3.6)

To compare directly against a rock-solid dual-Joy-Con stack, we captured a live `btmon` HCI trace on Linux while pairing and waking both Joy-Con (L) and Joy-Con (R) simultaneously under BlueZ 5.88 + `hid-nintendo`:

1. **Single Master piconet:** BlueZ sets `Write Default Link Policy = 0x000F` (Role Switch, Hold, Sniff, and Park enabled), never overrides Link Policy per handle, and accepts incoming wakes with `Accept Connection Request (role = 0x00)` (Central/Master). Even when the second Joy-Con's initial pre-connect role switch failed with `status = 0x35`, leaving Role Switch enabled allowed it to complete an autonomous `Role Change -> Central` 185 ms later before authentication and L2CAP began. BlueZ never sent `HCI_Switch_Role (0x080B)`.
2. **Native 15.00 ms Sniff Mode (`0x0018`):** Once HID opened, each Joy-Con placed its ACL link into Sniff Mode (`mode = 0x02`) with a 15.000 ms interval (`0x0018`, 24 slots, 66.67 Hz). Both links stayed continuously in synchronized 15.00 ms Sniff slots while streaming `INPUT 0x30` at 66.5-66.7 Hz (median 15.00 ms, p95 16.0-17.0 ms, zero periodic keepalives, zero `HCI_QoS_Setup` / Flush Timeout / Packet Type overrides). The kernel only sent `Exit Sniff Mode (0x0804)` transiently before host ACL TX.
3. **Handshake details:** BlueZ sent `Write Secure Connections Host Support (0x0C7A = 0x01)`, queried `Read Remote Supported Features (0x041B)` + `L2CAP Information Request (0x0002)` after `Connection Complete`, queried `Read Encryption Key Size (0x1408)` after `Encryption Change`, and sent empty options in `L2CAP Configure Request`. On incoming wakes, the Joy-Con opened `HID-Control`, received `Encryption Key Refresh Complete (0x30)` ~95 ms later, and then opened `HID-Interrupt`.

### Windows RTL8851BE (`0BDA:B850`) experiments and findings

We systematically tested whether the BlueZ Master/Sniff recipe or alternative baseband controls could be replicated on Windows RTL8851BE (`0BDA:B850`) over WinUSB:

| Experiment on Windows RTL8851BE (`0BDA:B850`) | Observed result | Verdict |
| --- | --- | --- |
| Post-setup `HCI_Switch_Role (0x080B, Master)` after `0x03 0x30` streaming starts | Role Change succeeds (`status=0x00`), then Joy-Con ACL input freezes ~300 ms later. | Rejected. |
| Pre-streaming `HCI_Switch_Role (0x080B, Master)` after `HID-Interrupt` opens (encryption active) | Role Change succeeds (`status=0x00`), then all `OUTPUT 0x01` setup subcommands time out on both Joy-Cons. | Rejected. |
| Serialized `Set_Connection_Encryption(0)` -> `HCI_Switch_Role (Master)` -> `Set_Connection_Encryption(1)` | Avoids the encrypted-switch cipher desync on ~40% of wakes, but ~60% of Master switches still silently wedge into `reason 0x08` (Connection Timeout), and Realtek returns `status=0x27` (QoS Unacceptable Parameter) to `HCI_QoS_Setup` for both Guaranteed (`type=2`) and Best Effort (`type=1`, `10000 us`), leaving Slave #2 on lazy ~270-360 ms active polling. | Rejected. |
| Single-slot ACL packet restriction (`HCI_Change_Connection_Packet_Type`, `0x3318`: DM1/DH1/2-DH1/3-DH1) | Both Joy-Con (R) and Joy-Con (L) went silent within 2-3 minutes (significantly worse than default `0xCC18`). | Rejected. |
| BlueZ sequence (`Write Default Link Policy = 0x000F`, `Accept Connection Request role = 0x00`, `0x0C7A`, `0x041B`, `L2CAP Info Req 0x0002`, empty `L2CAP Conf Req`) | RTL8851BE still stalls before `HID-Interrupt` on every `role = 0x00` attempt (8/8 stalls), only waking when `status=0x35` falls back to Slave. | Rejected on RTL8851BE. |
| `Accept Connection Request role = 0x01` (Slave) + `Link Policy = 0x0004` (Sniff enabled, Role Switch disabled) + `Exit Sniff Mode (0x0804)` on TX | Both Joy-Cons enter `15.00 ms` (`0x0018`) Sniff Mode cleanly, but when the host is Slave, entering Sniff Mode halts incoming reports ~245 ms later until `Exit Sniff Mode` is sent. | Rejected. Confirms Rule #2 (`0x0000` when Slave). |
| `role = 0x01` + `Link Policy = 0x0000` + Dynamic Page Scan (`0x00` while playing) + 500 ms `0x03 0x30` silent-link nudge + 1.5 s dead-link recovery + automatic `HCI_Reset` on simultaneous dual hang | 100% consistent ~250-310 ms wakes; `0x03 0x30` nudge recovered stalled Joy-Con (R) report streams three times in a 2-hour session (`586-796 ms` silence) without disconnecting; wedged links disconnect at 1.5 s instead of hanging for 30 s. | Shipped in `v0.6.2` / `v0.6.3`. |

These experiments confirm that `15.00 ms` Sniff Mode only streams continuously when the host is Master (`role = 0x00`), and that RTL8851BE's incoming `role = 0x00` `HID-Interrupt` stall is a chip/firmware difference compared to Realtek `0BDA:4853` under Linux BlueZ. On Windows Direct HCI, remaining Slave (`role = 0x01`) with `Link Policy = 0x0000`, pausing Page Scan while playing, nudging silent links at 500 ms with `0x03 0x30`, and disconnecting wedged links at 1.5 s provides the most reliable experience.

## Limits and next steps

The 2026-12-03 findings close the protocol diagnosis on the reference Realtek RTL8851BE (`0BDA:B850`):

- **Proven:** Why stock Windows fails on this adapter (forced `Role = 0x00` Master switch during `HCI_Accept_Connection_Request` plus link-policy behavior), why no registry setting in `bthport.sys` can change it, and the exact 4-part HCI/L2CAP recipe that achieves 12/12 sub-310 ms normal-button wakes on the same radio.
- **Not yet validated:**
  - Live hardware validation of JoyPair's new pure-Rust Direct HCI implementation (`src/direct_hci/`) over WinUSB (the 12/12 benchmark above was measured on the BTstack WinUSB prototype; the pure-Rust engine currently passes 80 automated unit/integration tests and live adapter enumeration, and still needs end-to-end hardware testing).
  - Persistence of link keys across a full Windows reboot and an extended 100-cycle soak test.
  - Multi-vendor adapter matrix (dedicated CSR/generic USB dongles, Intel, Broadcom, MediaTek) and native Linux `HCI_CHANNEL_USER` hardware testing.

See [Direct HCI architecture](direct-hci-architecture.md) for how these findings shape JoyPair's cross-platform Direct HCI design.
