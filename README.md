<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="resources/joypair.png">
    <source media="(prefers-color-scheme: light)" srcset="resources/joypair-light.png">
    <img src="resources/joypair.png" width="184" height="184" alt="JoyPair logo">
  </picture>
</p>

<h1 align="center">JoyPair</h1>

<p align="center">
  Fast normal-button wake and pairing for Nintendo Switch Joy-Cons and Pro Controllers on Windows 11.<br>
  Built in pure Rust with <a href="https://gpui.rs">GPUI</a> and a Direct HCI Bluetooth Classic engine.
</p>

<p align="center">
  <a href="https://github.com/theoabw/JoyPair/releases/latest"><img src="https://img.shields.io/github/v/release/theoabw/JoyPair?style=flat-square&color=5865F2&label=Download" alt="Latest Release"></a>
  <a href="https://github.com/theoabw/JoyPair/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/theoabw/JoyPair/ci.yml?branch=main&style=flat-square&label=CI" alt="CI Status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/theoabw/JoyPair?style=flat-square" alt="MIT License"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2011-0078D4?style=flat-square" alt="Windows 11">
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

## Choosing a mode on Windows

### Option 1: Instant Wake Mode (Direct HCI)

Talks directly to a USB Bluetooth adapter over Microsoft's inbox `WinUSB.sys` driver instead of going through Windows `bthport.sys`. No Zadig, no test-signing, no custom kernel drivers, and no bundled proprietary firmware.

- **Best for:** Reliable ~200 to 460 ms normal-button wakes on adapters where Windows drops sleeping Joy-Cons. Works best with a cheap dedicated USB Bluetooth dongle so your PC's built-in Bluetooth stays free for headphones and mice.
- **Tradeoffs:** Because `WinUSB.sys` bypasses Windows' Bluetooth HID stack, Windows does not create native Nintendo Switch HID devices. Instead, JoyPair exposes your Joy-Cons as a virtual **Xbox 360** (default) or **DualShock 4 with 6-axis gyro** controller through ViGEmBus, plus an optional **Cemuhook DSU** motion server (UDP 26760) for emulators. You get working gyro and standard 2-motor rumble, but not Nintendo's fine frequency-swept HD Rumble waveforms, and games/Steam will show Xbox or PlayStation prompts instead of Joy-Con icons. See [docs/direct-hci-architecture.md](docs/direct-hci-architecture.md) for the full technical reasoning.

### Option 2: Standard Windows Bluetooth Mode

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

## Hardware compatibility

Direct HCI is still young. Here is what has actually been tested on real hardware versus what is expected to work:

| Adapter / platform | Warm boot | Cold boot (after full power-off) | Status |
| --- | --- | --- | --- |
| ASUS USB-BT500 (`0B05:190E`, Realtek RTL8761B) on Windows | Verified (4 Joy-Cons, ~350-460 ms wakes) | Verified | Tested (recommended) |
| Built-in Realtek RTL8851BE (`0BDA:B850`) on Windows | Verified (~1.5 s dual pair, fast wakes) | Verified (`RTBTCore` v2 `DriverStore` loader) | Tested |
| Other Realtek USB (`0BDA:*`, TP-Link UB500) and ROM dongles (CSR8510 / Barrot) on Windows | Supported | Supported (v1/v2 `.bin`/`.dat` or ROM) | Untested, expected to work |
| Intel (`8087:*`), Broadcom (`0A5C:*`), MediaTek (`0E8D:*`) on Windows | Expected to work | Cold-boot firmware upload not implemented yet | Experimental |
| Linux (`HCI_CHANNEL_USER`) | Compiles cleanly (`btusb` handles firmware) | Compiles cleanly | Untested, no `uinput` pad output yet |

Standard Windows Bluetooth Mode works with any Windows 11 Bluetooth adapter and does not touch drivers.

## Virtual gamepads, gyro, and input tester

Controller input features are optional and live under **Settings**:

- Each connected Joy-Con card stays compact by default (icon, wake time, battery). Click **Test inputs** on any controller to expand live sticks, buttons, and raw gyro/accel values.
- Turning on **Virtual controller (ViGEmBus)** uses [ViGEmBus](https://github.com/ViGEm/ViGEmBus) to expose your Joy-Cons as either an **Xbox 360 (XInput)** pad or a **DualShock 4 with 6-axis gyro** (`DS4_REPORT_EX`), including standard 2-motor rumble passthrough to your Joy-Cons. DualShock 4 mode passes calibrated gyroscope and accelerometer data natively to Steam Input, Dolphin, Cemu, and Ryujinx. You can merge Left + Right into one controller (both show Player 1 LED 1, like on a Switch) or split them into separate pads with sequential P1-P4 LEDs, and toggle A/B and X/Y label swapping.
- Turning on **Cemuhook DSU motion server (UDP 26760)** streams calibrated 6-axis gyro and accelerometer data on `127.0.0.1:26760` for Dolphin, Cemu, Ryujinx, Yuzu, and PCSX2. It works with or without ViGEmBus, and exposes either a combined slot (when merged) or individual L/R slots (when split).
- In Standard Windows Bluetooth mode, leave the virtual gamepad off if Steam Input or a game already handles your Joy-Cons directly, otherwise you will get double input. ViGEmBus must be installed separately; JoyPair never installs kernel drivers for you.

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

- Config: `%LOCALAPPDATA%\JoyPair\config.ini`
- Direct HCI link keys: `%LOCALAPPDATA%\JoyPair\direct-hci\keys_<ADAPTER_MAC>.bin` (Windows DPAPI encrypted on Windows, `0600` file permissions on Linux). Link keys are never printed in logs.
- Driver rollback info: `%LOCALAPPDATA%\JoyPair\direct-hci\driver-backups.ini`
- Logs: `%LOCALAPPDATA%\JoyPair\logs\` (set `RUST_LOG=joypair=debug` for extra detail). Check logs before posting them publicly since they include controller names and Bluetooth addresses.

## Building from source

You need Rust 1.99+ and the Windows SDK / Visual Studio C++ Build Tools on Windows. Make sure `fxc.exe` from the Windows SDK is on `PATH` for release builds (GPUI precompiles its HLSL shaders in release mode):

```powershell
cargo test --locked
cargo build --locked --release --bins
```

This produces `target\release\joypair.exe` and `target\release\joypair-cli.exe`. You do not need to run them as administrator; UAC is only requested if you click Bind or Restore WinUSB.

On Linux, you can preview the UI layout without Bluetooth using:

```sh
JOYPAIR_PREVIEW=1 cargo run
```

## Docs

- [Direct HCI architecture and compatibility](docs/direct-hci-architecture.md)
- [Reconnection experiments and `bthport.sys` notes](docs/reconnect-experiments.md)
- [Windows Bluetooth API notes](docs/windows-api-notes.md)
- [Hardware validation checklist](docs/hardware-validation.md)
- [Acceptance checks](ACCEPTANCE.md)
