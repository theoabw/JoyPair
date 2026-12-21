# Direct HCI Architecture

This document covers why JoyPair has an optional pure-Rust Bluetooth Classic Direct HCI backend (`src/direct_hci/`) alongside its standard Windows Bluetooth path, what alternatives were tested and dropped, and how the implementation works on Windows and Linux without paid driver signing or bundled firmware blobs.

For the full lab log, HCI/ETW captures, and `bthport.sys` disassembly notes, see [Reconnection experiments](reconnect-experiments.md).

## 1. Why Joy-Cons fail to reconnect on Windows

Pressing a normal button on a sleeping Nintendo Switch Joy-Con puts it into Page Mode. The controller pages the host Bluetooth address stored in its SPI `0x2000` pairing table and opens the ACL and HID L2CAP channels itself.

On affected Windows adapters (verified in detail on the Realtek RTL8851BE, `USB\VID_0BDA&PID_B850`), stock Windows breaks at the baseband link layer before HID even starts:

1. **Stock `bthport.sys` forces a Role Switch to Master (`role = 0x00`) on incoming connections.** Disassembly of Windows 11 `bthport.sys` confirmed that both `HCI_Accept_Connection_Request` (`0x0409`) command builders hardcode the `Role` byte to `0x00`. Live ETW captures also showed that `HKLM\SYSTEM\CurrentControlSet\Services\BTHPORT\Parameters\Slave Role COD Masks` works in the opposite direction: it forces matching remote devices into the Slave role, making Windows push for Master even harder via `HCI_Switch_Role (0x080B)`. Neither `Slave Role COD Masks` nor `RoleChangeEnabled` can make `0x0409` send `role = 0x01`.
2. **The Joy-Con stalls after that forced Role Switch.** On the RTL8851BE, forcing `role = 0x00` lets the Joy-Con open and configure `HID-Control` (`PSM 0x0011`), then go silent until Supervision Timeout (`reason = 0x08`) about 10 seconds later without ever opening `HID-Interrupt` (`PSM 0x0013`). Because this happens below HID, user-mode WinRT calls, replacement HID drivers, stopping `RtkBtManServ`, and removing `RtkBtFilter` cannot fix it.

JoyPair keeps its native Windows immediate-unpair and auto-pair path (`src/bluetooth/auto_repair.rs`) intact as the zero-driver-change fallback.

## 2. Alternatives evaluated

| Approach | Works on stock Windows without test-signing? | Cost | License | Cross-platform? | Outcome |
| --- | --- | --- | --- | --- | --- |
| `bthport.sys` registry tweaks (`Slave Role COD Masks`, `RoleChangeEnabled`) | Yes | $0 | N/A | Windows only | Dead end. `role = 0x00` is hardcoded in `bthport.sys`. |
| Custom KMDF lower filter on `BTHUSB` rewriting `0x0409` / `0x080D` | Only with EV cert + WHQL signing | ~$300-500/yr | MIT | Windows only | Dropped. Fails the $0 requirement, and test-signing breaks anti-cheat. |
| Embedding BTstack over WinUSB | Yes (`WinUSB.sys` is inbox-signed) | Commercial license needed for commercial use | GPL / non-commercial | Yes | Proof of concept only (validated 12/12 wakes, 269 ms avg). Not shipped. |
| Pure-Rust minimal HCI + L2CAP host over inbox `WinUSB.sys` (Windows) and `HCI_CHANNEL_USER` (Linux) | Yes | $0 | MIT | Yes | Shipped in `src/direct_hci/`. |

## 3. Four protocol rules that make wake reliable

Testing on the built-in Realtek RTL8851BE (`0BDA:B850`) and ASUS USB-BT500 (`0B05:190E`) pinned down four HCI/L2CAP rules required for fast normal-button wakes:

1. **Accept incoming connections as Slave (`HCI_Accept_Connection_Request`, `role = 0x01`).** Avoids the baseband Role Switch that stalls the Joy-Con between `HID-Control` and `HID-Interrupt`.
2. **Disable Sniff Mode and Role Switch in Link Policy (`0x0000`).** Set both `Write_Default_Link_Policy_Settings(0x0000)` and per-handle `Write_Link_Policy_Settings(0x0000)`. This stops mid-handshake Sniff mode changes and key refreshes during the ~130 ms Control-to-Interrupt window.
3. **Run passive, spec-compliant Interlaced Page Scan when idle, and pause it while playing.** Use `Write_Page_Scan_Type(0x01)` and `Write_Page_Scan_Activity(interval = 0x0080, window = 0x0024)` (80 ms interval, 22.5 ms window, satisfying `window <= interval / 2`) while waiting for wakes. Once all paired controllers are connected, JoyPair disables Page Scan (`0x00`) so the radio spends 100% of its airtime on active links (and uses a light ~3.5% standard scan when 2+ controllers are playing with others still sleeping), restoring Fast Interlaced Page Scan immediately on disconnect, sleep, or pairing. Combined with `link_policy = 0x0000` (no Sniff mode or Role Switch) and no OS background BLE/discovery scans sharing the antenna, this gives Direct HCI noticeably stronger link resilience and usable range than stock Windows Bluetooth on both integrated adapters and USB dongles.
4. **Wait passively for incoming `HID-Interrupt` (`PSM 0x0013`), with bounded retries and recovery.** Do not proactively send `PSM 0x0013` from the host on an incoming wake (Joy-Con firmware ignores it). Normal wakes open `PSM 0x0013` in 60-90 ms. If a dual-controller simultaneous wake occasionally stalls after `HID-Control`, disconnecting the wedged ACL handle at 500 ms lets it re-page immediately (~0.9 s total instead of waiting 10 seconds for its internal timeout). During play, JoyPair sets a 100 ms `Write_Automatic_Flush_Timeout`, gates outbound rumble with `EVT_NUMBER_OF_COMPLETED_PACKETS` flow control, proactively disconnects silent links at 2 seconds, and issues an automatic `HCI_Reset` if multiple links hang simultaneously so controllers can wake right back up.

Other Joy-Con protocol notes verified via `0x21` ACKs:

- Standard Bluetooth SSP (Just Works + General Bonding) already writes the Joy-Con's SPI `0x2000` pairing entry (`magic = 0x95`); manual subcommand `0x01` pairing is not needed.
- Sending 49-byte `OUTPUT 0x01` setup subcommands (`0x02` Device Info, `0x03 0x30` 60 Hz full reports, `0x40 0x01` IMU, `0x48 0x01` vibration, `0x30` player LEDs, and `0x08 0x00` Broadcom Fast Connect / SLEEP) should be ACK-driven with retries, not blasted fire-and-forget.

## 4. Architecture

JoyPair implements only the slice of Bluetooth Classic needed for Joy-Con and Pro Controller HID: HCI command/event framing, SSP Just Works pairing, L2CAP ACL reassembly and signaling for `PSM 0x0011` and `PSM 0x0013`, and Joy-Con HID report handling.

```mermaid
flowchart TD
    subgraph Transport["OS Transport Layer"]
        WinUSB["Windows: transport_winusb.rs\n(Inbox WinUSB.sys, USB Class 0xE0/0x01/0x01)"]
        LinuxHCI["Linux: transport_linux.rs\n(AF_BLUETOOTH + HCI_CHANNEL_USER)"]
    end

    subgraph DirectHCI["Pure-Rust Direct HCI Engine (src/direct_hci/)"]
        FW["firmware.rs\n(Warm-boot LMP check + local DriverStore loader)"]
        HCI["hci.rs\n(HciHost: Role=0x01, Policy=0x0000, SSP, Page Scan)"]
        L2CAP["l2cap.rs\n(ACL reassembly, PSM 0x0011 / 0x0013, 49B OUTPUT 0x01)"]
        Store["store.rs\n(Per-adapter KeyStore: DPAPI on Windows, 0600 on Linux)"]
    end

    subgraph Input["JoyPair Input Pipeline (src/input/)"]
        Proto["protocol.rs\n(0x30 parser, 3-sample IMU avg, stick & IMU SPI cal)"]
        Sink["VirtualGamepadSink\n(ViGEmBus Xbox 360/DS4, DSU, Linux UHID/uinput)"]
    end

    WinUSB --> FW
    LinuxHCI --> FW
    FW --> HCI
    HCI <--> L2CAP
    HCI <--> Store
    L2CAP --> Proto
    Proto --> Sink
```

### Modules

- `src/direct_hci/mod.rs`: `HciTransport` trait, `BdAddr`, redacted `LinkKey` (never printed in `Debug` or `Display`), `AdapterInfo`, `DirectHciEvent`, and cross-platform adapter helpers.
- `src/direct_hci/hci.rs`: `HciHost` state machine implementing the four protocol rules, dynamic Page Scan (`Pairing`/`FastWake`/`LightWake`/`Playing`), standard `HCI_Inquiry (0x0401)` with Struct-of-Arrays multi-device parsing, SSP Just Works, `0x02` Device Info identification, ACK-driven setup queue with retries (including factory/user SPI stick and IMU calibration reads), `EVT_NUMBER_OF_COMPLETED_PACKETS` ACL TX flow control, 100 ms Automatic Flush Timeout, Switch-style P1-P4 player LEDs, early-ACL race buffering, stale-handle eviction, 500 ms `HID-Interrupt` stall recovery, and `0x06 0x00` sleep-on-exit.
- `src/direct_hci/l2cap.rs`: ACL fragmentation/reassembly (ignoring Broadcom 0-length continuation packets), L2CAP signaling (`PSM 0x0011` and `0x0013`), 50-byte L2CAP HID `OUTPUT 0x01` framing (`0xA2` + 49 bytes), and `0x21`/`0x30` parsing.
- `src/direct_hci/store.rs`: Per-adapter link-key storage (`%LOCALAPPDATA%\JoyPair\direct-hci\keys_<MAC>.bin` on Windows with DPAPI encryption, `$XDG_DATA_HOME/joypair/direct-hci/keys_<MAC>.bin` with `0600` permissions on Linux).
- `src/direct_hci/firmware.rs`: Warm-boot check and local Windows `DriverStore` firmware loader for Realtek v1 (`"Realtech"`) and v2 (`"RTBTCore"`) patch files (`.bin`, `.dat`, and Realtek OEM `.dll` patch containers verified by their 8-byte header magic). Windows PE `.dll`s (`MZ`) are rejected and never uploaded.
- `src/direct_hci/driver_winusb.rs`: In-app Windows inbox `WinUSB.sys` bind and 1-click **Restore Windows BT** using `SetupDi` + `DiInstallDevice`, with rollback backup of `ClassGUID` and `LowerFilters`, `DeviceInterfaceGUIDs` setup, one-shot UAC elevation (`--direct-driver-op`), and an 8-second timeout on `pnputil /disable-device`.
- `src/direct_hci/transport_winusb.rs`: Windows `WinUSB.sys` transport with per-pipe `OVERLAPPED` I/O, `AUTO_CLEAR_STALL`, pipe-reset and ACL framing-desync recovery, `THREAD_PRIORITY_ABOVE_NORMAL` ACL reader thread, `DeviceInterfaceGUIDs` path resolution, and `GUID_DEVCLASS_BLUETOOTH` enumeration so standby radios on multi-adapter PCs still appear.
- `src/direct_hci/transport_linux.rs`: Linux `AF_BLUETOOTH` + `BTPROTO_HCI` + `HCI_CHANNEL_USER` socket transport and `/sys/class/bluetooth/hci*` enumerator.
- `src/direct_hci/service.rs`: Background worker managing auto-start on launch, idle adapter hot-plug refresh, 2-second dead-link disconnect and simultaneous-hang `HCI_Reset` recovery, the 60-second **+ Pair Joy-Con** window, cross-adapter stale-key cleanup, and `VirtualGamepadSink`.

## 5. Cold-boot firmware without shipping blobs

On Linux, the kernel's `btusb` driver loads controller firmware before user space opens `HCI_CHANNEL_USER`.

On Windows, when a Bluetooth USB adapter is bound to `WinUSB.sys` across a full power-off, some chips (like Realtek RTL8851BE) boot into bare ROM without RAM firmware. Rather than bundling copyrighted vendor firmware inside JoyPair:

1. `firmware.rs` runs `HCI_Read_Local_Version_Information` first. If RAM firmware is already active (non-ROM LMP subversion), it skips uploading.
2. ROM-complete dongles (such as CSR8510) need no upload and pass straight through.
3. For Realtek adapters (`VID 0x0BDA`, plus rebranded Realtek dongles like ASUS USB-BT500 `0B05:190E` and TP-Link UB500 `2357:0604`, Insignia NS-PA3BT5A2B22 `6655:8771`), `firmware.rs` scans the user's own installed Windows `%SystemRoot%\System32\DriverStore\FileRepository` (and `System32\drivers`) for matching `.bin`/`.dat` files and Realtek OEM `.dll` patch containers (such as `rtl8761b_mp_chip_bt40_fw_asic_rom_patch_new.dll`). It verifies the 8-byte Realtek v1 (`"Realtech"`) or v2 (`"RTBTCore"`, used by RTL8851B/RTL8852B) container magic before accepting any patch file and uploads the extracted patch via HCI vendor command `0xFC20`. Unrecognized files (such as Windows PE `.dll`s starting with `MZ`) are rejected and never uploaded.

## 6. Hardware safety and compatibility

Binding an adapter to `WinUSB.sys` on Windows (or claiming `HCI_CHANNEL_USER` on Linux) gives JoyPair exclusive ownership of that radio. The OS Bluetooth stack cannot use it for headphones, mice, or keyboards while JoyPair owns it.

- **Dedicated USB dongle (recommended):** Bind only a secondary USB Bluetooth dongle. Your built-in Bluetooth stays untouched, switching takes about 3 seconds without a reboot, and unplugging/replugging resets the dongle immediately if anything ever gets stuck.
- **Single built-in adapter (Advanced):** Works (verified on built-in Realtek RTL8851BE), and sits behind an explicit confirmation dialog with a 1-click **Restore Windows BT** button in Settings. Windows may occasionally require a reboot if `BTHUSB` or `DeviceAssociationService` refuses to release the internal radio in place.

| Hardware / platform | Warm boot | Cold boot (after power-off) | Status |
| --- | --- | --- | --- |
| ASUS USB-BT500 (`0B05:190E`, Realtek RTL8761B), Windows | Verified (4 Joy-Cons, ~350-460 ms wakes) | Verified | Tested (recommended) |
| Built-in Realtek RTL8851BE (`0BDA:B850`), Windows | Verified (~1.5 s dual pair, fast wakes) | Verified (`RTBTCore` v2 `DriverStore` loader) | Tested |
| Built-in Realtek (`0BDA:4853`), Linux (Arch + KDE Plasma 6 Wayland, BlueZ 5.88) | Verified (BlueZ `+ Pair Joy-Con`, `fast-connectable` normal-button wakes, `hid-nintendo` + `/dev/hidraw`, `/dev/uinput` Xbox 360, `/dev/uhid` DS4 + Motion Sensors) | Verified (`btusb`) | Tested (recommended on single-adapter Linux) |
| ASUS USB-BT500 (`0B05:190E`), Linux (`HCI_CHANNEL_USER`) | Verified (one-click Polkit setup, zero-prompt reclaim across restarts, built-in `hci0` untouched) | Verified (`btusb`) | Tested (recommended on 2+ adapter Linux) |
| Other Realtek USB (`0BDA:*`, TP-Link UB500, Insignia NS-PA3BT5A2B22) and ROM dongles (CSR8510 / Barrot), Windows | Supported | Supported (v1/v2 `.bin`/`.dat` or OEM `.dll` patch containers, or ROM) | Untested, expected to work |
| Intel (`8087:*`), Broadcom (`0A5C:*`), MediaTek (`0E8D:*`), Windows | Expected to work | Cold-boot firmware upload not implemented yet | Experimental |

## 7. CLI usage

```powershell
# List Bluetooth adapters and driver status
.\joypair-cli.exe direct adapters

# Bind or restore inbox WinUSB on Windows (triggers UAC)
.\joypair-cli.exe direct bind --adapter 0B05:190E
.\joypair-cli.exe direct restore --adapter 0B05:190E

# Pair new Joy-Cons (hold SYNC) with ViGEmBus virtual Xbox 360 pad
.\joypair-cli.exe direct run --pair --virtual --sleep-on-exit

# Normal-button wake using saved link keys
.\joypair-cli.exe direct run --virtual --sleep-on-exit
```

On Linux, JoyPair's GUI provides one-click Polkit setup (or use `joypair-cli` directly):

```sh
./joypair-cli direct adapters
./joypair-cli direct bind --adapter 0B05:190E
./joypair-cli direct run --pair --virtual --virtual-kind switch --sleep-on-exit
./joypair-cli direct restore --adapter 0B05:190E
```

## 8. Output architecture: why ViGEmBus (Xbox 360 / DualShock 4) + DSU instead of native virtual Switch HID

Because Instant Wake Mode talks to the Bluetooth adapter over inbox `WinUSB.sys` instead of Windows `bthport.sys`, Windows does not create native Nintendo Switch HID devices (`VID 057E`, `PID 2006/2007/2009`). That raises a natural question: why not emulate a native Switch HID device in Windows so Steam Input and emulators handle Joy-Cons directly?

Here are the options weighed before choosing the current design:

1. **Shipping a custom Windows virtual HID driver (KMDF or UMDF2 + `vhf.sys`):**
   - Writing a VHF driver is straightforward, but Windows 11 Driver Signature Enforcement and Secure Boot require Microsoft Hardware Dev Center attestation signing (which requires a paid EV code-signing certificate and a registered business entity; individuals cannot enroll).
   - Falling back to `bcdedit /set testsigning on` or disabling Secure Boot breaks common anti-cheat systems (Vanguard, EAC, Faceit) and is an unacceptable UX tradeoff.
   - By contrast, `WinUSB.sys` works at $0 cost because it is already signed by Microsoft and ships inside Windows.
2. **Piggybacking on a third-party signed generic virtual HID driver (such as `libvirtualhid`):**
   - Modern UMDF2/VHF projects like LizardByte's `libvirtualhid` can expose custom HID descriptors on Windows 11, but while the client library is MIT, the Windows driver package and broker are under LB-SAL 1.0 and require a paid personal or commercial license for Windows virtual gamepads. That conflicts with JoyPair's $0, 100% MIT goals.
3. **Interfacing directly with Steam / SDL (`hidapi`):**
   - Steam Input is built on open-source SDL, which on Windows discovers Switch controllers by enumerating real `hidclass.sys` HID interfaces. It does not listen to DSU or custom local IPC.
   - DLL injection or hooking `hidapi` inside Steam would risk anti-cheat (VAC) and antivirus flags, so it is off the table.
4. **Chosen design: ViGEmBus (`Xbox 360` default + opt-in `DualShock 4` `DS4_REPORT_EX`) + Cemuhook DSU (`UDP 26760`):**
   - **Xbox 360 (default):** Zero surprise for PC gamers and works with every XInput title through the free, WHQL-signed ViGEmBus driver.
   - **Virtual DualShock 4 with Gyro (`DS4_REPORT_EX`, opt-in):** Uses the same ViGEmBus driver to submit extended 63-byte DS4 reports with monotonic 187.5 kHz timestamps and calibrated 6-axis gyro/accel (`src/input/ds4.rs`, `src/input/imu.rs`). Steam Input, SDL2/SDL3, Dolphin, Cemu, and Ryujinx all recognize it natively with working gyro. Keeping it opt-in with an explicit note about PlayStation prompts avoids confusing users who expect Xbox prompts.
   - **Cemuhook DSU motion server (`127.0.0.1:26760`, opt-in):** Pure-Rust UDP server (`src/input/dsu.rs`, zero extra dependencies) that streams calibrated 6-axis gyro and accel to Dolphin, Cemu, Ryujinx, Yuzu, and PCSX2. It works with or without ViGEmBus, lets users keep Xbox 360 prompts while still getting emulator gyro, and exposes separate L/R motion slots when Joy-Cons are unmerged.
   - **Rumble passthrough (`src/input/rumble.rs`):** Both Xbox 360 and DualShock 4 modes forward ViGEmBus 2-motor rumble (`large_motor`, `small_motor`) to the Joy-Cons as `OUTPUT 0x10` packets (mapping `large` to the `160 Hz` low band and `small` to the `320 Hz` high band). Because Xbox 360 and DualShock 4 only carry two 8-bit motor strengths rather than raw Switch frequency sweeps, fine Nintendo HD Rumble haptic textures cannot pass through ViGEmBus. Users who specifically need raw Switch HD Rumble waveforms on Windows can use Standard Windows Bluetooth mode instead.
5. **Linux `/dev/uhid` & `/dev/uinput` backend (implemented in `src/input/uhid_linux.rs`, `src/input/uinput_linux.rs`, `src/input/linux.rs`):**
   - Because Linux ships `/dev/uhid` and `/dev/uinput` directly in the kernel at zero cost with no driver-signing barrier, JoyPair on Linux implements:
     - **Native Switch Joy-Con (`/dev/uhid`, default for Direct HCI):** Exposes authentic `057E:2006/2007/2009` Switch Bluetooth HID descriptors with bidirectional raw report passthrough (`0x21`/`0x30` IN, `0x01`/`0x10` OUT) so `hid-nintendo`, Steam Input, and SDL get native Joy-Con icons, gyro, and raw Nintendo HD Rumble waveforms.
     - **DualShock 4 + Gyro (`/dev/uhid`):** Exposes `054C:09CC` USB HID with identity `0x02` IMU calibration, `0x12`/`0xA3` feature replies, and `0x05` rumble so `hid-playstation` binds with Motion Sensors & Touchpad.
     - **Xbox 360 (`/dev/uinput`):** Exposes `045E:028E` with `EV_FF`/`FF_RUMBLE` passthrough.
     - **Standard BlueZ Fast Page Scan (`HCI_CHANNEL_CONTROL`):** On single-adapter Linux PCs, JoyPair defaults to Standard Bluetooth (BlueZ) and uses the Linux Bluetooth Management API (`MGMT_OP_READ_INFO`, `MGMT_OP_SET_CONNECTABLE`, `MGMT_OP_SET_FAST_CONNECTABLE`) so sleeping Joy-Cons wake on a normal button press without taking over the user's only radio.

## 9. Current status

- **Live-verified on Windows 11:**
  - `ASUS USB-BT500 (0B05:190E)`: in-app WinUSB bind and restore (~3 s, no reboot), Realtek `"Realtech"` DriverStore patch upload (`lmp_subver=0x43B2`), 4 Joy-Cons paired, normal-button wakes in ~280-460 ms, Switch-style P1/P2 LEDs, DPAPI key storage, ViGEmBus Xbox 360 / DualShock 4 + DSU output, automatic `HCI_Reset` recovery on baseband hang (~243 ms), and built-in Windows Bluetooth preserved.
  - `Realtek RTL8851BE (0BDA:B850)`: in-app WinUSB bind (~6.7 s) and restore, cold-boot `"RTBTCore"` v2 firmware upload from `DriverStore` (56,677 bytes), dual-Joy-Con pairing (~1.5 s), normal-button wakes (~197-214 ms), and noticeably better range and obstacle tolerance than stock Windows Bluetooth.
- **Live-verified on Linux (Arch Linux, kernel `7.3.6-arch1-2`, KDE Plasma 6 Wayland, BlueZ 5.88):**
  - Native Wayland GPUI rendering, KDE dark/light theme sync, XDG paths & desktop icon, single-instance lock, and pure-Rust KDE `StatusNotifierItem` system tray.
  - Built-in Realtek (`0BDA:4853`) in Standard Bluetooth (BlueZ) mode: 60-second `+ Pair Joy-Con` auto-pairing (`Bonded`, `Trusted`, `WakeAllowed`, `Connectable`), `fast-connectable` (Interlaced Fast Page Scan) normal-button wakes, one-click Disconnect, `/dev/hidraw` `uaccess` udev rules + live `0x30` input/IMU preview, `/dev/uinput` Xbox 360, `/dev/uhid` DualShock 4 + `hid-playstation` Motion Sensors, and Cemuhook DSU.
  - External `ASUS USB-BT500 (0B05:190E)` in Direct HCI mode: automatic 2-adapter detection & recommendation, one-click Polkit setup (`setcap cap_net_admin=ep` + `70-joypair.rules` + `joypair.conf`), zero-prompt reclaim across restarts, and built-in `hci0` untouched on BlueZ.
- **Not yet done:**
  - Cold-boot Windows `DriverStore` firmware loaders for Intel (`0x8087`), Broadcom (`0x0A5C`), and MediaTek (`0x0E8D`).
  - Custom key remapping (Windows ViGEmBus also remains 2-motor rumble; raw HD Rumble waveforms pass through on Linux `/dev/uhid` Native Joy-Con and BlueZ `hid-nintendo`).
