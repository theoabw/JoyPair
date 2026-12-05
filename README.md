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

Windows has a long-standing Bluetooth quirk where Joy-Cons pair fine once, go to sleep, and then refuse to wake back up on a normal button press on certain adapters (especially Realtek). JoyPair gives you two modes to choose from depending on your hardware and priorities:

## Choosing a mode

### Linux

Download the package for your x86-64 distribution from [GitHub Releases](https://github.com/theoabw/JoyPair/releases/latest). Open a terminal in the download folder and run the matching command. Replace `<version>` with the version in the downloaded filename.

| Distribution | Install or upgrade |
| --- | --- |
| Ubuntu 24.04 LTS or newer | `sudo apt install ./joypair_<version>_amd64.deb` |
| Arch Linux | `sudo pacman -U ./joypair-<version>-1-x86_64.pkg.tar.zst` |

Open **JoyPair** from your app launcher or run `joypair` in a terminal. The package also installs `joypair-cli`. If Bluetooth is inactive on Arch, start it with `sudo systemctl enable --now bluetooth`.

JoyPair starts in Standard Bluetooth mode on a fresh install. Choose **Enable Fast Wake (Polkit)…** on the Controllers screen to set up Fast Wake and virtual controller permissions. If an upgrade prompts you to set up those permissions again, approve the setup in JoyPair.

- **Standard Bluetooth (BlueZ) (default on Linux):** Uses Linux's built-in BlueZ + `hid-nintendo` stack with zero adapter disruption so Bluetooth headphones, mice, and keyboards keep working. Includes a 60-second **+ Pair Joy-Con** auto-pair window (with proper SSP bonding, `Trusted`, and `Connectable`), one-click **Fast Page Scan (`fast-connectable`)** via Polkit so sleeping Joy-Cons wake on a normal button press, one-click **Disconnect**, Nintendo `/dev/hidraw` `uaccess` udev rules for live input preview & Steam Input, Cemuhook DSU, and optional `/dev/uinput` Xbox 360 or `/dev/uhid` DualShock 4 + Motion Sensors output.
- **Instant Wake Mode (Direct HCI) (recommended when 2+ Bluetooth adapters are detected):** Claims one Bluetooth adapter over Linux `HCI_CHANNEL_USER` (one-click Polkit setup grants `CAP_NET_ADMIN` + `/dev/uhid` & `/dev/uinput` access, then reclaims automatically across restarts/reboots with zero prompts) for ~270 ms normal-button wakes, Sleep-on-Quit, and **Native Joy-Con (`/dev/uhid`)** passthrough (`057E:2006/2007/2009` with real Steam Joy-Con detection, native gyro, and raw Nintendo HD Rumble). Works on a single adapter if you don't use Bluetooth for other devices; otherwise a second adapter keeps BlueZ free for headphones, mice, and keyboards.

### Windows 11

#### Option 1: Instant Wake Mode (Direct HCI)

Talks directly to a USB Bluetooth adapter over Microsoft's inbox `WinUSB.sys` driver instead of going through Windows `bthport.sys`. No Zadig, no test-signing, no custom kernel drivers, and no bundled proprietary firmware.

- **Best for:** Reliable ~200 to 460 ms normal-button wakes on adapters where Windows drops sleeping Joy-Cons. Works best with a cheap dedicated USB Bluetooth dongle so your PC's built-in Bluetooth stays free for headphones and mice.
- **Tradeoffs:** Because `WinUSB.sys` bypasses Windows' Bluetooth HID stack, Windows does not create native Nintendo Switch HID devices. Instead, JoyPair exposes your Joy-Cons as a virtual **Xbox 360** (default) or **DualShock 4 with 6-axis gyro** controller through ViGEmBus, plus an optional **Cemuhook DSU** motion server (UDP 26760) for emulators. You get working gyro and standard 2-motor rumble, but not Nintendo's fine frequency-swept HD Rumble waveforms, and games/Steam will show Xbox or PlayStation prompts instead of Joy-Con icons. See [docs/direct-hci-architecture.md](docs/direct-hci-architecture.md) for the full technical reasoning.

#### Option 2: Standard Windows Bluetooth Mode

Leaves your drivers completely untouched and uses the normal Windows Bluetooth stack, with separate status for pairing, link state, and HID.

- **Best for:** Keeping true native Nintendo Switch HID devices for Steam Input (Joy-Con icons, Steam's own L/R merging and gyro) and Switch emulators that use raw HD Rumble waveforms.
- **Tradeoffs:** Whether a sleeping Joy-Con wakes back up on a normal button press depends entirely on your Bluetooth adapter and Windows driver. If your hardware refuses to reconnect, you have to re-pair with the SYNC button each time (JoyPair's opt-in immediate unpairing and auto-pairing streamline that loop, but cannot force Windows to accept a normal-button wake).

## Quick start (Instant Wake Mode)

1. Download the latest `JoyPair-*-windows-x64.zip` from [Releases](https://github.com/theoabw/JoyPair/releases/latest) and extract it anywhere (no installer needed).
2. Plug in a dedicated USB Bluetooth dongle if you have one (something like an ASUS USB-BT500, TP-Link UB500, or a CSR8510 dongle). That way your built-in Bluetooth keeps working normally for everything else.
3. Run `joypair.exe` and pick **Instant Wake Mode** in **Settings** (or use the setup card on the **Controllers** screen).
4. Click **Set up this dongle...** and approve the UAC prompt. JoyPair binds that dongle to Microsoft's built-in `WinUSB.sys` while leaving the OEM driver in Windows `DriverStore`. You can switch it back anytime with **Restore Windows BT**.
5. Click **+ Pair Joy-Con**, hold the small **SYNC** button on each rail until the LEDs cycle, and wait a couple of seconds for them to pair. Link keys are stored encrypted with Windows DPAPI under `%LOCALAPPDATA%\JoyPair\direct-hci\`.
6. After that, press any normal button on a sleeping Joy-Con to wake it up. Closing the window hides JoyPair to the system tray (you can also turn on **Start JoyPair when I sign in** in **Settings**).

If you only have a single built-in Bluetooth adapter, you can still bind it under **Advanced**. Just keep in mind that Windows Bluetooth will be offline for other peripherals until you click **Restore Windows BT**, and Windows may occasionally ask for a reboot if `BTHUSB` refuses to unload in place.

### Updating JoyPair on Windows

The official Windows ZIP checks GitHub Releases at startup and once a day while JoyPair is running. To opt out, turn off **Automatically check for updates** under **Settings → Software updates**. You can still use **Check for updates** there.

When **Settings · Update ready** appears, open **Settings** and click **Restart to update** when you're done using your controllers. JoyPair verifies the ZIP, updates the executables in the extracted folder, and reopens with your existing settings and pairings.

Extract the ZIP to a folder your Windows account can write to and launch `joypair.exe` from there. If you're upgrading from a version that predates **Software updates**, download and extract the current ZIP once to get the updater.

## Hardware compatibility

Direct HCI is still young. Here is what has actually been tested on real hardware versus what is expected to work:

| Adapter / platform | Warm boot | Cold boot (after full power-off) | Status |
| --- | --- | --- | --- |
| ASUS USB-BT500 (`0B05:190E`, Realtek RTL8761B) on Windows | Verified (4 Joy-Cons, ~350-460 ms wakes) | Verified | Tested (recommended) |
| Built-in Realtek RTL8851BE (`0BDA:B850`) on Windows | Verified (~1.5 s dual pair, fast wakes) | Verified (`RTBTCore` v2 `DriverStore` loader) | Tested |
| Built-in Realtek (`0BDA:4853`) on Linux (Arch + KDE Plasma 6 Wayland, BlueZ 5.88) | Verified (BlueZ `+ Pair Joy-Con`, `fast-connectable` normal-button wakes, `hid-nintendo` + `/dev/hidraw`, `/dev/uinput` Xbox 360, `/dev/uhid` DS4 + Motion Sensors, KDE tray) | Verified (`btusb`) | Tested (recommended for single-adapter Linux) |
| ASUS USB-BT500 (`0B05:190E`) on Linux (`HCI_CHANNEL_USER`, Arch + KDE Plasma 6 Wayland) | Verified (one-click Polkit setup, zero-prompt reclaim across restarts, built-in `hci0` untouched) | Verified (`btusb`) | Tested (recommended for 2+ adapters on Linux) |
| Other Realtek USB (`0BDA:*`, TP-Link UB500) and ROM dongles (CSR8510 / Barrot) on Windows | Supported | Supported (v1/v2 `.bin`/`.dat` or ROM) | Untested, expected to work |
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

Not implemented yet: Switch-specific HD Rumble haptic textures, SPI stick calibration, and custom key remapping.

The HID report layout and mapping logic were informed by [BetterJoy](https://github.com/Davidobot/BetterJoy) by David Khachaturov (MIT). JoyPair is not affiliated with BetterJoy. See [NOTICE](NOTICE) for details.

## Standard Windows Bluetooth Mode

If you want to stay on stock Windows Bluetooth:

1. Switch to **Standard Windows Bluetooth** in **Settings**.
2. Hold **SYNC** on a Joy-Con, wait for `Joy-Con (L)` or `Joy-Con (R)` to show up, and click **Pair**.
3. Pairing status, Bluetooth link state, and HID availability are tracked separately so the UI never pretends a saved pairing is live when it isn't.
4. For adapters that drop sleeping Joy-Cons permanently under Windows, you can turn on **Unpair when a controller disconnects** and/or **Automatically pair any discovered Joy-Con** in **Settings** (both off by default).

## CLI (`joypair-cli`)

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

## Docs

- [Direct HCI architecture and compatibility](docs/direct-hci-architecture.md)
- [Reconnection experiments and `bthport.sys` notes](docs/reconnect-experiments.md)
- [Windows Bluetooth API notes](docs/windows-api-notes.md)
- [Hardware validation checklist](docs/hardware-validation.md)
