<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="resources/joypair.png">
    <source media="(prefers-color-scheme: light)" srcset="resources/joypair-light.png">
    <img src="resources/joypair.png" width="184" height="184" alt="JoyPair logo">
  </picture>
</p>

<h1 align="center">JoyPair</h1>

<p align="center">
  Fast normal-button wake, pairing, and virtual controllers for Nintendo Switch Joy-Cons and Pro Controllers on Windows 11 and Linux.<br>
  Built in pure Rust with <a href="https://gpui.rs">GPUI</a>, BlueZ / Windows Bluetooth, and a Direct HCI Bluetooth Classic engine.
</p>

<p align="center">
  <a href="https://github.com/theoabw/JoyPair/releases/latest"><img src="https://img.shields.io/github/v/release/theoabw/JoyPair?style=flat-square&color=5865F2&label=Download" alt="Latest Release"></a>
  <a href="https://github.com/theoabw/JoyPair/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/theoabw/JoyPair/ci.yml?branch=main&style=flat-square&label=CI" alt="CI Status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/theoabw/JoyPair?style=flat-square" alt="MIT License"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2011%20%7C%20Linux-0078D4?style=flat-square" alt="Windows 11 | Linux">
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/screenshot-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/media/screenshot-light.png">
    <img src="docs/media/screenshot-dark.png" width="760" alt="JoyPair Controllers view with two Joy-Cons connected via Instant Wake Mode">
  </picture>
</p>

> [!NOTE]
> **Built largely with AI assistance.** Most of the code, reverse engineering, and documentation in this repository was written with AI coding agents, directed, tested on real hardware, and reviewed by a human. Everything is open source under MIT, so feel free to inspect, audit, or build it from source yourself.

## Getting started

### Linux

Download the x86-64 package for your distribution from [GitHub Releases](https://github.com/theoabw/JoyPair/releases/latest). In the download folder, run the matching command with the version from the filename.

| Distribution | Install or upgrade |
| --- | --- |
| Ubuntu 24.04 LTS or newer | `sudo apt install ./joypair_<version>_amd64.deb` |
| Arch Linux | `sudo pacman -U ./joypair-<version>-1-x86_64.pkg.tar.zst` |

1. Open **JoyPair** from your app launcher or run `joypair` in a terminal. The package also installs `joypair-cli`. If Bluetooth is inactive on Arch, run `sudo systemctl enable --now bluetooth`.
2. For normal-button wake and virtual controller permissions, choose **Enable Fast Wake (Polkit)...** on the **Controllers** screen. Approve the setup again if JoyPair prompts you after an upgrade.
3. Click **+ Pair Joy-Con** and hold **SYNC** on each controller until the LEDs cycle.

To use Instant Wake instead, select **Instant Wake Mode** in **Settings**, click **Set up for Direct HCI...** on the adapter you want to use, and approve the Polkit prompt if shown. Pair your controllers once the adapter is ready.

### Windows 11

1. Download `JoyPair-*-windows-x64.zip` from [GitHub Releases](https://github.com/theoabw/JoyPair/releases/latest) and extract it to a folder your account can write to.
2. Run `joypair.exe` and choose a mode in **Settings**. See [Choosing a mode](#choosing-a-mode) for the differences.
   - For **Standard Windows Bluetooth**, hold **SYNC** on a Joy-Con, wait for it to appear, and click **Pair**.
   - For **Instant Wake**, plug in a dedicated USB Bluetooth adapter if you share Bluetooth with other devices. Click **Set up this dongle...**, approve the UAC prompt, then click **+ Pair Joy-Con** and hold **SYNC** until the LEDs cycle. Once paired, press any normal button to wake a sleeping Joy-Con.

If you bind your only adapter under **Advanced**, other Bluetooth devices will be offline until you click **Restore Windows BT**. Windows may ask for a reboot when switching drivers.

The Windows ZIP checks for updates at startup and once a day while JoyPair runs. When **Update ready** appears, use **Settings → Software updates → Restart to update**. You can turn off automatic checks or check manually in the same section. If your version predates the updater, download and extract the latest ZIP once.

## Choosing a mode

| Mode | Linux | Windows 11 |
| --- | --- | --- |
| **Standard Bluetooth** | The default. BlueZ keeps the adapter available to other devices. Enable **Fast Wake** for normal-button reconnections. | Keeps the Windows Bluetooth driver and native controller support for Steam Input. Normal-button wake depends on the adapter and driver. |
| **Instant Wake (Direct HCI)** | Reserves one adapter for fast wake, dedicated radio airtime (stronger link stability and usable range), and native Joy-Con output with gyro and HD Rumble. | Uses the built-in WinUSB driver on one adapter for fast wake and dedicated radio airtime (fewer dropouts and better range than stock Windows Bluetooth). Controller output uses virtual Xbox 360 or DualShock 4 devices through ViGEmBus. |

Use a dedicated adapter for Instant Wake if you also use Bluetooth headphones, mice, or keyboards. If Standard Windows Bluetooth fails to reconnect sleeping Joy-Cons, **Unpair when a controller disconnects** and **Automatically pair any discovered Joy-Con** can streamline re-pairing with **SYNC**. See the [Direct HCI architecture](docs/direct-hci-architecture.md) for driver and adapter details.

## Hardware compatibility

Direct HCI is still young. Here is what has actually been tested on real hardware versus what is expected to work:

| Adapter / platform | Warm boot | Cold boot (after full power-off) | Status |
| --- | --- | --- | --- |
| ASUS USB-BT500 (`0B05:190E`, Realtek RTL8761B) on Windows | Verified (4 Joy-Cons, ~350-460 ms wakes) | Verified | Tested (recommended) |
| Built-in Realtek RTL8851BE (`0BDA:B850`) on Windows | Verified (~1.5 s dual pair, fast wakes) | Verified (`RTBTCore` v2 `DriverStore` loader) | Tested |
| Built-in Realtek (`0BDA:4853`) on Linux (Arch + KDE Plasma 6 Wayland, BlueZ 5.88) | Verified (BlueZ `+ Pair Joy-Con`, `fast-connectable` normal-button wakes, `hid-nintendo` + `/dev/hidraw`, `/dev/uinput` Xbox 360, `/dev/uhid` DS4 + Motion Sensors, KDE tray) | Verified (`btusb`) | Tested (recommended for single-adapter Linux) |
| ASUS USB-BT500 (`0B05:190E`) on Linux (`HCI_CHANNEL_USER`, Arch + KDE Plasma 6 Wayland) | Verified (one-click Polkit setup, zero-prompt reclaim across restarts, built-in `hci0` untouched) | Verified (`btusb`) | Tested (recommended for 2+ adapters on Linux) |
| Other Realtek USB (`0BDA:*`, TP-Link UB500, Insignia NS-PA3BT5A2B22) and ROM dongles (CSR8510 / Barrot) on Windows | Supported | Supported (v1/v2 `.bin`/`.dat` or OEM `.dll` patch containers, or ROM) | Untested, expected to work |
| Intel (`8087:*`), Broadcom (`0A5C:*`), MediaTek (`0E8D:*`) on Windows | Expected to work | Cold-boot firmware upload not implemented yet | Experimental |

Standard Bluetooth Mode works with any Windows 11 Bluetooth adapter or Linux BlueZ adapter and does not change drivers.

## Virtual gamepads, gyro, and input tester

Controller input features are optional and live under **Settings**:

- Each connected Joy-Con card stays compact by default (icon, wake time, battery). Click **Test inputs** on any controller to expand live sticks, buttons, and raw gyro/accel values.
- Turning on **Virtual controller** exposes your Joy-Cons as:
  - **Linux:** **Native Joy-Con (`/dev/uhid`)** (default in Direct HCI mode; authentic `057E:2006/2007/2009` Switch HID devices with native `hid-nintendo`, Steam Joy-Con icons, gyro, and raw Nintendo HD Rumble waveforms), **Xbox 360 (`/dev/uinput`)** with force-feedback rumble, or **DualShock 4 + Gyro (`/dev/uhid`)** with `hid-playstation` Motion Sensors & Touchpad. One-click Polkit setup installs `/etc/udev/rules.d/70-joypair.rules` (`uhid`, `uinput`, and Nintendo `hidraw` `uaccess`) and `/etc/modules-load.d/joypair.conf`.
  - **Windows:** [ViGEmBus](https://github.com/ViGEm/ViGEmBus) **Xbox 360 (XInput)** or **DualShock 4 with 6-axis gyro** (`DS4_REPORT_EX`), including standard 2-motor rumble passthrough. ViGEmBus must be installed separately; JoyPair never installs kernel drivers for you.
- Turning on **Cemuhook DSU motion server (UDP 26760)** streams calibrated 6-axis gyro and accelerometer data on `127.0.0.1:26760` for Dolphin, Cemu, Ryujinx, Yuzu, and PCSX2. It works standalone on both Windows and Linux, and exposes either a combined slot (when merged) or individual L/R slots (when split).
- In Standard Bluetooth mode, leave the virtual gamepad off if Steam Input or a game already handles your Joy-Cons directly, otherwise you will get double input.

Direct HCI reads the controller's stored stick and 6-axis IMU calibration (`0x6020` / `0x8026`) for virtual gamepad and DSU output, averages all three 180 Hz IMU samples per 60 Hz report, and pauses Page Scan while all paired controllers are connected so the radio stays dedicated to active gameplay.

Not implemented yet: Switch-specific HD Rumble haptic textures and custom key remapping.

The HID report layout and mapping logic were informed by [BetterJoy](https://github.com/Davidobot/BetterJoy) by David Khachaturov (MIT). JoyPair is not affiliated with BetterJoy. See [NOTICE](NOTICE) for details.

## Windows CLI (`joypair-cli`)

Run from PowerShell in the folder containing `joypair-cli.exe`:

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

## Files, privacy, and logs

- Config: `%LOCALAPPDATA%\JoyPair\config.ini` (Windows) or `~/.local/share/joypair/config.ini` (`$XDG_DATA_HOME/joypair/config.ini` on Linux)
- Direct HCI link keys: `.../direct-hci/keys_<ADAPTER_MAC>.bin` (Windows DPAPI encrypted on Windows, `0600` file permissions on Linux). Link keys are never printed in logs.
- Driver rollback info (Windows): `%LOCALAPPDATA%\JoyPair\direct-hci\driver-backups.ini`
- Linux system rules (created only if you click one-click Polkit setup): `/etc/udev/rules.d/70-joypair.rules` and `/etc/modules-load.d/joypair.conf`
- Logs: `%LOCALAPPDATA%\JoyPair\logs\` (Windows) or `~/.local/share/joypair/logs/` (Linux). Set `RUST_LOG=joypair=debug` for extra detail, and check logs before posting them publicly since they include controller names and Bluetooth addresses.

## Building from source

### Windows 11

You need Rust 1.99+ and the Windows SDK / Visual Studio C++ Build Tools. Make sure `fxc.exe` from the Windows SDK is on `PATH` for release builds (GPUI precompiles its HLSL shaders in release mode):

```powershell
cargo test --locked
cargo build --locked --release --bins
```

This produces `target\release\joypair.exe` and `target\release\joypair-cli.exe`. You do not need to run them as administrator; UAC is only requested if you click Bind or Restore WinUSB.

### Linux (Wayland / X11)

You need Rust 1.99+, `pkg-config`, Wayland/X11 + `xkbcommon` + `fontconfig` + `freetype` + `vulkan` dev headers (e.g. `bluez-utils`, `polkit`, `libcap` at runtime for BlueZ / Polkit setup):

```sh
cargo test --locked
cargo build --locked --release --bins
```

This produces `target/release/joypair` and `target/release/joypair-cli` (with native Wayland/X11 GPUI rendering, KDE Plasma `StatusNotifierItem` tray integration, BlueZ D-Bus + Fast Page Scan support, and Linux `HCI_CHANNEL_USER` + `/dev/uhid` + `/dev/uinput`).

To preview the UI layout without Bluetooth hardware:

```sh
JOYPAIR_PREVIEW=1 cargo run
```

## Contributing

Bug reports, hardware reports, feature requests, and pull requests are welcome. If you'd like to help bring JoyPair to macOS, we'd welcome a PR. If something is broken or missing, feel free to open an issue even if you don't plan to work on it yourself. [Contribution guide](CONTRIBUTING.md) · [Issue tracker](https://github.com/theoabw/JoyPair/issues)

## Docs

- [Direct HCI architecture and compatibility](docs/direct-hci-architecture.md)
- [Reconnection experiments and `bthport.sys` notes](docs/reconnect-experiments.md)
- [Windows Bluetooth API notes](docs/windows-api-notes.md)
- [Hardware validation checklist](docs/hardware-validation.md)
