# JoyPair

A lightweight, 100% pure-Rust (MIT-licensed) desktop utility for pairing and waking Nintendo Switch Joy-Con (L), Joy-Con (R), and Pro Controllers on Windows 11 — built with [GPUI](https://gpui.rs), the GPU-accelerated Rust UI framework behind Zed.

JoyPair offers **two modes** so you can choose between zero driver changes or instant, console-like button-press wake:

1. **Instant Wake Mode (Direct HCI — Recommended with a dedicated USB Bluetooth dongle):** Bypasses Windows `bthport.sys`'s forced Master role-switch bug using Microsoft's inbox `WinUSB.sys` driver (no Zadig, no paid signing, no test-signing, no proprietary firmware redistribution). Pair each Joy-Con once, then press **any normal button** to wake them in **~350–460 ms** with Nintendo Switch-style P1–P4 player LEDs, background system-tray operation, and optional Xbox 360 virtual gamepad output via ViGEmBus.
2. **Standard Windows Bluetooth Mode:** Zero driver changes. Uses Windows' built-in Bluetooth stack with honest link/HID state reporting plus opt-in **Immediate unpairing** and **Automatic pairing** for adapters that cannot reconnect sleeping Joy-Cons under Windows.

A console companion (`joypair-cli.exe`) is also included for scripted pairing, input testing, and Direct HCI diagnostics.

---

## Quick Start (Instant Wake Mode)

1. Plug in a dedicated secondary USB Bluetooth dongle (recommended, e.g. ASUS USB-BT500 or a CSR8510/Realtek RTL8761B dongle) so your PC's built-in Bluetooth stays untouched for headphones, mice, and keyboards.
2. Launch `joypair.exe` and choose **Instant Wake Mode** in **Settings** (or follow the one-time setup card on the **Controllers** tab).
3. Click **Set up this dongle...** and approve the one-time UAC prompt. JoyPair binds that adapter to Microsoft's inbox `WinUSB.sys` while keeping your OEM driver untouched in Windows `DriverStore` — you can revert anytime in one click with **Restore Windows BT**.
4. Click **+ Pair Joy-Con**, hold the small **SYNC** button on each Joy-Con rail until its lights cycle, and let them pair. Link keys are saved DPAPI-encrypted in `%LOCALAPPDATA%\JoyPair\direct-hci\`.
5. Done! From then on, press **any normal button** (not SYNC) on a sleeping Joy-Con to wake it automatically. Closing the window hides JoyPair to the system tray (optional **Start JoyPair when I sign in** in **Settings**).

> **Using your built-in Bluetooth adapter instead?** Available under **Advanced** if you only have one Bluetooth radio. Binding your sole adapter pauses Windows Bluetooth for other peripherals until you click **Restore Windows BT**, and Windows may occasionally require a restart if it refuses to unload `BTHUSB` in-place.

---

## Hardware Compatibility (Instant Wake Mode)

| Adapter / Platform | Warm Boot | Cold Boot (after power-off) | Status |
| --- | --- | --- | --- |
| **ASUS USB-BT500 (`0B05:190E`, Realtek RTL8761B)** — Windows | Verified (4 Joy-Cons, ~350–460 ms wakes) | Verified | **Live-verified (Recommended)** |
| **Built-in Realtek RTL8851BE (`0BDA:B850`)** — Windows | Verified (~1.5 s dual pair, fast wakes) | Verified (`RTBTCore` v2 `DriverStore` loader) | **Live-verified** |
| **Other Realtek (`0BDA:*`, TP-Link UB500) & ROM dongles (CSR8510 / Barrot)** — Windows | Supported | Supported (v1/v2 `.bin`/`.dat` or ROM) | **Expected to work (untested)** |
| **Intel (`8087:*`), Broadcom (`0A5C:*`), MediaTek (`0E8D:*`)** — Windows | Expected to work | Cold-boot firmware upload not yet implemented | **Experimental** |
| **Linux (`HCI_CHANNEL_USER`)** | Compiles cleanly (`btusb` loads firmware) | Compiles cleanly | **Experimental (needs live test + `uinput`)** |

Standard Windows Bluetooth Mode works on any Windows 11 Bluetooth adapter with zero driver changes.

---

## Virtual Xbox 360 Gamepad & Input Tester (Optional)

JoyPair includes an optional controller input pipeline (off by default unless enabled in **Settings**):

- **Collapsed per-controller input tester:** Click **Test inputs** on any connected Joy-Con card to inspect live sticks, buttons, battery, and raw IMU data without cluttering the main view.
- **Virtual Xbox 360 controller ([ViGEmBus](https://github.com/ViGEm/ViGEmBus)):** Exposes connected Joy-Cons as an XInput Xbox 360 gamepad — either **merged** (Left + Right as one controller, both showing Player 1 LED 1) or **separate** (individual controllers with sequential P1–P4 LEDs), with optional A/B and X/Y label swap.
- Keep virtual gamepad **off** for Steam Input or games with native Joy-Con support to avoid duplicate input. ViGEmBus is an optional, separately installed kernel driver; JoyPair never installs it for you.

Not yet implemented: DSU motion server (UDP 26760), HD rumble, stick/IMU calibration, key remapping, and DualShock 4 emulation.

Controller input protocol and mapping behavior were informed by [BetterJoy](https://github.com/Davidobot/BetterJoy) by David Khachaturov (MIT). JoyPair is not affiliated with BetterJoy. See [NOTICE](NOTICE) for attribution.

---

## Standard Windows Bluetooth Mode

If you prefer not to switch drivers on any Bluetooth adapter:

1. Switch to **Standard Windows Bluetooth** in **Settings**.
2. Hold **SYNC** on a Joy-Con, wait for `Joy-Con (L)` or `Joy-Con (R)` to appear, and click **Pair**.
3. Windows pairing, Bluetooth link state, and HID availability are reported as separate evidence so JoyPair never claims a saved pairing is connected when it isn't.
4. For adapters where Windows fails to reconnect sleeping Joy-Cons, you can opt in to **Unpair when a controller disconnects** and/or **Automatically pair any discovered Joy-Con** in **Settings** (both off by default).

---

## Console Companion (`joypair-cli`)

Run in PowerShell from the executable folder:

```powershell
# Standard Windows Bluetooth
.\joypair-cli.exe scan --seconds 15
.\joypair-cli.exe watch
.\joypair-cli.exe pair "<full device ID from scan>" --seconds 60
.\joypair-cli.exe remove "<full device ID from scan>" --confirm --seconds 60
.\joypair-cli.exe input --seconds 30 --virtual

# Direct HCI (Instant Wake)
.\joypair-cli.exe direct adapters
.\joypair-cli.exe direct bind --adapter 0B05:190E
.\joypair-cli.exe direct restore --adapter 0B05:190E
.\joypair-cli.exe direct run --pair --virtual --sleep-on-exit
```

---

## Settings, Privacy & Diagnostics

- **Config:** `%LOCALAPPDATA%\JoyPair\config.ini`
- **Direct HCI link keys:** `%LOCALAPPDATA%\JoyPair\direct-hci\keys_<ADAPTER_MAC>.bin` — encrypted with Windows DPAPI (`CryptProtectData`, tied to your Windows user account) on Windows, `0600` permissions on Linux. Link keys are redacted in all logs and `Debug` output.
- **Driver rollback backups:** `%LOCALAPPDATA%\JoyPair\direct-hci\driver-backups.ini`
- **Logs:** `%LOCALAPPDATA%\JoyPair\logs\` (`RUST_LOG=joypair=debug` for verbose output). Review logs before sharing publicly, as they contain Bluetooth device addresses/names.

---

## Build from Source

Install stable Rust 1.99+ and the Windows SDK / Visual Studio C++ Build Tools on Windows:

```powershell
cargo test --locked
cargo build --locked --release --bins
```

Outputs: `target\release\joypair.exe` and `target\release\joypair-cli.exe`. No installer or administrator rights are required to run (UAC is only requested on demand when clicking Bind/Restore WinUSB).

### Linux design preview

```sh
JOYPAIR_PREVIEW=1 cargo run
```

Draws sample controllers from `src/ui/preview.rs` without touching Bluetooth.

---

## Further Reading

- [Direct HCI architecture & hardware compatibility](docs/direct-hci-architecture.md)
- [Reconnection experiments & `bthport.sys` investigation](docs/reconnect-experiments.md)
- [Windows Bluetooth API notes](docs/windows-api-notes.md)
- [Hardware validation checklist](docs/hardware-validation.md)
- [Acceptance checks](ACCEPTANCE.md)
