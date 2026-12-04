# Direct HCI Architecture and Research Summary

This document explains why JoyPair includes an optional, pure-Rust Bluetooth Classic **Direct HCI** backend (`src/direct_hci/`) alongside its native Windows pairing/auto-repair path, what alternatives were investigated and rejected, and how the implementation works across Windows and Linux without paid driver signing or proprietary firmware redistribution.

For the full chronological lab log, HCI captures, `bthport.sys` disassembly notes, and measurements, see [Reconnection experiments](reconnect-experiments.md).

---

## 1. The Problem: Why Joy-Cons Fail to Reconnect on Windows

Pressing a normal button on a sleeping Nintendo Switch Joy-Con puts the controller into **Page Mode**: the Joy-Con actively pages the host Bluetooth address stored in its SPI `0x2000` pairing table and initiates the Bluetooth Classic ACL and HID L2CAP channels itself.

On affected Windows adapters — documented in detail on the Realtek RTL8851BE (`USB\VID_0BDA&PID_B850`) — stock Windows fails at the baseband link layer before HID is ever reached:

1. **Stock `bthport.sys` forces a Role Switch to Master (`role = 0x00`) on every incoming connection.**
   - Disassembly of Windows 11 `bthport.sys` confirmed that both `HCI_Accept_Connection_Request` (`0x0409`) command builders hardcode the `Role` parameter byte to `0x00` from a zeroed register.
   - Live ETW captures confirmed that `HKLM\SYSTEM\CurrentControlSet\Services\BTHPORT\Parameters\Slave Role COD Masks` works in the **opposite** direction (it forces matching remote device classes *into* the remote Slave role, making Windows insist even more aggressively on becoming Master via `HCI_Switch_Role 0x080B`). Neither `Slave Role COD Masks` nor `RoleChangeEnabled` can change `0x0409` to `role = 0x01`.
2. **After the forced Role Switch, the Joy-Con stalls and times out.**
   - On the RTL8851BE, forcing `role = 0x00` causes the Joy-Con to open and configure `HID-Control` (`PSM 0x0011`), then go silent until Supervision Timeout (`reason = 0x08`) ~10 seconds later without opening `HID-Interrupt` (`PSM 0x0013`).
   - Because the failure happens below HID, neither user-mode WinRT calls, nor a replacement `HidBth` driver, nor stopping `RtkBtManServ`, nor removing `RtkBtFilter` fixes it.

JoyPair's existing native Windows **Immediate unpairing + Auto-pair** workflow (`src/bluetooth/auto_repair.rs`) remains completely intact because it requires no driver changes and is the most reliable workaround when staying on the stock Windows Bluetooth stack.

---

## 2. Evaluated Solutions and Tradeoffs

| Approach | Works on stock Windows without test-signing? | Cost | Open-source license compatible? | Cross-platform (Windows + Linux)? | Verdict |
| --- | --- | --- | --- | --- | --- |
| Registry tweak in `bthport.sys` (`Slave Role COD Masks`, `RoleChangeEnabled`) | Yes | $0 | N/A | Windows only | **Impossible** — `role = 0x00` is hardcoded in `bthport.sys`. |
| Custom KMDF lower filter driver on `BTHUSB` (rewriting `0x0409` / `0x080D`) | Only with EV cert + Microsoft WHQL attestation | ~$300–500/yr | Yes | Windows only | **Rejected** — violates $0 requirement; test-signing breaks anti-cheat. |
| Embedding BTstack over WinUSB | Yes (`WinUSB.sys` is inbox-signed) | Commercial license required for commercial distribution | GPL / non-commercial | Yes | **Used as proof-of-concept only** — validated the protocol (12/12 wakes, 269 ms avg), not shipped in JoyPair. |
| **Pure-Rust minimal HCI + L2CAP host over inbox `WinUSB.sys` (Windows) & `HCI_CHANNEL_USER` (Linux)** | **Yes** (uses Microsoft's inbox `WinUSB.sys`) | **$0** | **100% MIT** | **Yes** | **Selected for JoyPair (`src/direct_hci/`).** |

---

## 3. The Four Proven Protocol Invariants

Testing on the built-in Realtek RTL8851BE (`0BDA:B850`) proved that four specific HCI/L2CAP behaviors are required for fast, retry-free normal-button wake (verified at **12/12 wakes, 217–307 ms, 269 ms avg, 0 retries** in the WinUSB prototype):

1. **Accept incoming connections as Slave (`HCI_Accept_Connection_Request`, `role = 0x01`)**
   - Avoids the baseband Role Switch that stalls the Joy-Con between `HID-Control` and `HID-Interrupt`.
2. **Disable Sniff Mode and Role Switch in Link Policy (`0x0000`)**
   - Both `Write_Default_Link_Policy_Settings(0x0000)` and per-handle `Write_Link_Policy_Settings(0x0000)`. Prevents mid-handshake `Mode Change` (Sniff) and `Encryption Key Refresh Complete` events during the ~130 ms Control-to-Interrupt window, which otherwise caused intermittent ~11-second retries (`reason = 0x13`).
3. **Passive, spec-compliant Interlaced Page Scan during wake**
   - `Write_Page_Scan_Type(0x01)` (Interlaced) and `Write_Page_Scan_Activity(interval = 0x0080, window = 0x0024)` (80 ms interval, 22.5 ms window, satisfying Bluetooth Core Spec Vol 4 Part E §7.3.47 `window <= interval / 2`).
   - Do **not** run outgoing host paging or periodic inquiry while waiting for a normal-button wake — a sleeping Joy-Con is in Page Mode (not Page Scan), so outgoing pages always time out (`0x04`) and starve the local Page Scan receiver.
4. **Wait passively for incoming `HID-Interrupt` (`PSM 0x0013`)**
   - Do **not** proactively initiate `PSM 0x0013` from the host after `HID-Control` (`PSM 0x0011`) opens; doing so triggers `L2CAP Connection Response - Pending` deadlocks. The Joy-Con opens `PSM 0x0013` itself ~130 ms after `HID-Control` configures.

Additional Joy-Con protocol findings verified via `0x21` ACKs and SPI reads:

- Standard Bluetooth SSP (Just Works + General Bonding) already populates the Joy-Con's SPI `0x2000` pairing entry (`magic = 0x95`); manual subcommand `0x01` Bluetooth pairing is unnecessary.
- Sending 49-byte `OUTPUT 0x01` reports during initialization — `0x02` (Device Info), `0x03 0x30` (standard full input mode), `0x40 0x01` (IMU), `0x48 0x01` (vibration), `0x30` (player LEDs), and **`0x08 0x00`** (Broadcom Fast Connect / `SLEEP` low-power mode) — configures the controller for reliable button wake.

---

## 4. Architecture Overview

JoyPair implements only the narrow subset of Bluetooth Classic required for Joy-Con and Pro Controller HID: HCI command/event framing, SSP Just Works pairing, L2CAP ACL reassembly and signaling for `PSM 0x0011` and `PSM 0x0013`, and Joy-Con HID report/subcommand handling.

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

    subgraph Input["Existing JoyPair Input Pipeline (src/input/)"]
        Proto["protocol.rs\n(0x30 parser, buttons, sticks, battery, IMU)"]
        Sink["VirtualGamepadSink\n(ViGEmBus Xbox 360 on Windows)"]
    end

    WinUSB --> FW
    LinuxHCI --> FW
    FW --> HCI
    HCI <--> L2CAP
    HCI <--> Store
    L2CAP --> Proto
    Proto --> Sink
```

### Module Breakdown

- `src/direct_hci/mod.rs` — OS-agnostic `HciTransport` trait, `BdAddr`, redacted `LinkKey` (never printed in `Debug`/`Display`), `AdapterInfo`, `DirectHciEvent`, and cross-platform `list_adapters()` / `open_transport()`.
- `src/direct_hci/hci.rs` — Pure-Rust `HciHost` state machine implementing the 4 protocol invariants, standard `HCI_Inquiry (0x0401)` with Struct-of-Arrays multi-device parsing, SSP Just Works + General Bonding, auto-detection of Joy-Con (L) / Joy-Con (R) / Pro Controller via `0x02` Device Info, ACK-driven setup queue with retries, Switch-style P1–P4 player LEDs, early-ACL race buffering, 500 ms `HID-Interrupt` stall recovery, and graceful `0x06 0x00` sleep-on-exit.
- `src/direct_hci/l2cap.rs` — ACL packet fragmentation/reassembly (ignoring Broadcom 0-length continuation flush packets), minimal L2CAP signaling (`PSM 0x0011` / `0x0013`), 50-byte L2CAP HID `OUTPUT 0x01` framing (`0xA2` + 49B), and `0x21`/`0x30` report parsing.
- `src/direct_hci/store.rs` — Persistent per-adapter link-key store (`%LOCALAPPDATA%\JoyPair\direct-hci\keys_<MAC>.bin` on Windows, `$XDG_DATA_HOME/joypair/direct-hci/keys_<MAC>.bin` on Linux). Protected with Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`) on Windows and `0600` file permissions on Linux.
- `src/direct_hci/firmware.rs` — Cold-boot firmware handling without redistributing proprietary binaries (supports both Realtek v1 `"Realtech"` and v2 `"RTBTCore"` containers from Windows `DriverStore`; strictly rejects non-EPatch files such as `.dll`s).
- `src/direct_hci/driver_winusb.rs` — Non-destructive in-app Windows inbox `WinUSB.sys` bind and 1-click **Restore Windows BT** via `SetupDi` + `DiInstallDevice`, with rollback backup of `ClassGUID`/`LowerFilters`, `DeviceInterfaceGUIDs` provisioning, one-shot UAC elevation (`--direct-driver-op`), and an 8-second fail-fast timeout on `pnputil /disable-device`.
- `src/direct_hci/transport_winusb.rs` — Windows `WinUSB.sys` transport with per-pipe `OVERLAPPED` I/O, `DeviceInterfaceGUIDs` path resolution, and `GUID_DEVCLASS_BLUETOOTH` enumeration so standby radios on multi-adapter PCs remain visible.
- `src/direct_hci/transport_linux.rs` — Linux `AF_BLUETOOTH` + `BTPROTO_HCI` + `HCI_CHANNEL_USER` H4 socket transport and `/sys/class/bluetooth/hci*` enumerator.
- `src/direct_hci/service.rs` — Background worker owning `auto_run` (auto-start on launch + replug recovery), bounded 60-second `+ Pair Joy-Con` window, and `VirtualGamepadSink` integration.

---

## 5. Cold-Boot Firmware Without Blob Redistribution

On Linux, the kernel's `btusb` driver uploads controller firmware before user space opens `HCI_CHANNEL_USER`.

On Windows, when a Bluetooth USB adapter is bound to `WinUSB.sys` across a cold boot (power cycle), some chipsets (such as Realtek RTL8851BE) boot into ROM without their RAM firmware patch loaded. Rather than shipping vendor-copyrighted firmware blobs inside JoyPair:

1. **Warm-boot detection:** `firmware.rs` runs `HCI_Read_Local_Version_Information` first. If the adapter already has RAM firmware active (indicated by a non-ROM LMP subversion), no upload is performed.
2. **Zero-firmware adapters:** CSR and other ROM-complete generic USB dongles require no firmware download and pass straight through.
3. **Local `DriverStore` lookup (Windows):** For Realtek (`VID 0x0BDA`, plus rebranded Realtek dongles such as ASUS USB-BT500 `0B05:190E` and TP-Link UB500 `2357:0604`) adapters that need a cold-boot patch, `firmware.rs` scans the user's own already-installed Windows `%SystemRoot%\System32\DriverStore\FileRepository` (and `System32\drivers`) for matching `.bin`/`.dat` patch files, parses either Realtek v1 (`"Realtech"`) or Realtek v2 (`"RTBTCore"`, used by RTL8851B / RTL8852B) containers, and uploads the extracted patch over HCI vendor command `0xFC20`. Unrecognized files (such as Windows PE `.dll`s) are strictly rejected and never uploaded.

This matches the user's exact hardware revision and avoids redistributing third-party firmware binaries.

---

## 6. Hardware Safety & Compatibility Matrix

Binding a Bluetooth adapter to `WinUSB.sys` on Windows (or claiming `HCI_CHANNEL_USER` on Linux) gives JoyPair exclusive ownership of that radio — the OS Bluetooth stack cannot use that adapter for headphones, mice, or keyboards while JoyPair owns it.

- **Recommended setup (Dedicated USB dongle):** Plug in an inexpensive secondary USB Bluetooth dongle and bind **only** that dongle to `WinUSB.sys` via JoyPair's 1-click in-app setup (no Zadig required). Your PC's built-in Bluetooth remains completely untouched for everyday peripherals, switching takes ~3 seconds with no reboot, and unplugging/replugging resets the dongle in 1 second if ever needed.
- **Single-adapter / built-in fallback (Advanced):** Binding a PC's only Bluetooth adapter works (verified on built-in Realtek RTL8851BE), and is gated behind an explicit Advanced confirmation dialog with a 1-click **Restore Windows BT** button in Settings. On some built-in M.2 adapters, Windows may occasionally require a one-time restart if `BTHUSB` / `DeviceAssociationService` refuses to release the device in-place.

### Hardware Compatibility Summary

| Hardware / Platform | Warm Boot | Cold Boot (after full power-off) | Status |
| --- | --- | --- | --- |
| **ASUS USB-BT500 (`0B05:190E`, Realtek RTL8761B)** — Windows WinUSB | Verified (4 Joy-Cons, ~350–460 ms wakes) | Verified (ROM/resident) | **Live-verified (Recommended)** |
| **Built-in Realtek RTL8851BE (`0BDA:B850`)** — Windows WinUSB | Verified (1.5 s dual pair, ~270–400 ms wakes) | Verified (`RTBTCore` v2 `DriverStore` loader) | **Live-verified** |
| **Other Realtek USB (`0BDA:*`, TP-Link UB500 `2357:0604`)** — Windows WinUSB | Supported | Supported (v1 `"Realtech"` & v2 `"RTBTCore"` `.bin`/`.dat`) | **Expected to work (untested)** |
| **Zero-firmware / ROM USB dongles (CSR8510, Barrot, generic)** — Windows WinUSB | Supported | Supported (no upload needed) | **Expected to work (untested)** |
| **Intel (`8087:*`), Broadcom (`0A5C:*`), MediaTek (`0E8D:*`)** — Windows WinUSB | Expected to work | **Not yet implemented** (vendor cold-boot firmware upload needed) | **Experimental** |
| **Linux (`HCI_CHANNEL_USER`)** | Compiles cleanly (`btusb` handles firmware) | Compiles cleanly (`btusb` handles firmware) | **Needs live Linux test + `uinput` gamepad sink** |

---

## 7. CLI & GUI Usage

In the GPUI desktop app (`joypair.exe`), Instant Wake Mode is designed as a **one-and-done background experience**:
- Auto-starts Direct HCI on launch (and self-heals on dongle replug).
- Single-instance mutex (`Local\JoyPairSingleInstance`) so launching `joypair.exe` while minimized in the tray simply focuses the existing window.
- Optional **Start JoyPair when I sign in** (`--minimized`) and **Keep running in system tray when closed**.
- Single **+ Pair Joy-Con** 60-second pairing button; afterwards, pressing any normal button on a paired Joy-Con wakes it automatically with Switch-style P1–P4 player LEDs.

CLI commands (`joypair-cli.exe`):

```powershell
# List detected Bluetooth adapters and driver status
.\joypair-cli.exe direct adapters

# Non-destructive inbox WinUSB bind and 1-click restore (Windows, UAC elevated)
.\joypair-cli.exe direct bind --adapter 0B05:190E
.\joypair-cli.exe direct restore --adapter 0B05:190E

# First-time pairing (hold SYNC on each Joy-Con), with ViGEmBus virtual Xbox 360 pad:
.\joypair-cli.exe direct run --pair --virtual --sleep-on-exit

# Subsequent runs (normal button press wake using stored link keys, no SYNC needed):
.\joypair-cli.exe direct run --virtual --sleep-on-exit
```

On Linux, stop BlueZ on the target adapter and bring the interface down before opening `HCI_CHANNEL_USER` (requires `CAP_NET_ADMIN` or `sudo`):

```sh
sudo hciconfig hci0 down
sudo ./joypair-cli direct run --pair --adapter hci0
```

---

## 8. Current Implementation Status

In keeping with JoyPair's honesty policy, here is what is verified today versus what remains future work:

- **Live-verified on Windows 11 hardware (pure-Rust JoyPair GUI + CLI):**
  - Root cause (`role = 0x00` forced Master switch + link policy + passive interlaced Page Scan + incoming `HID-Interrupt`) and `bthport.sys` disassembly / ETW captures.
  - **Dedicated USB dongle (`ASUS USB-BT500`, `0B05:190E`)**: in-app inbox `WinUSB.sys` bind & 1-click restore (~3 s, no reboot), 4 Joy-Cons paired (2 pairs), simultaneous normal-button wakes in ~350–460 ms, Switch-style P1/P2 player LEDs, DPAPI link-key persistence, ViGEmBus merged Xbox 360 output, and built-in Windows Bluetooth preserved for other peripherals.
  - **Built-in M.2 adapter (`Realtek RTL8851BE`, `0BDA:B850`)**: in-app inbox `WinUSB.sys` bind (~6.7 s) & 1-click restore, cold-boot `"RTBTCore"` v2 firmware upload from Windows `DriverStore` (56,677 bytes), fast dual-Joy-Con pairing (~1.5 s), and normal-button wakes.
  - **Automated test suite**: 87/87 unit & integration tests passing, 0 panicking `.unwrap()`s in library/GUI production code.
- **Remaining / future work:**
  - Live hardware verification on native Linux (`HCI_CHANNEL_USER`) and adding a Linux `uinput` virtual gamepad sink.
  - Cold-boot Windows `DriverStore` firmware uploaders for Intel (`0x8087`), Broadcom (`0x0A5C`), and MediaTek (`0x0E8D`) adapters.
  - DSU motion server (UDP 26760), HD rumble, and per-controller stick/IMU calibration.
