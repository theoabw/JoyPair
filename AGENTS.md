# JoyPair agent guide

JoyPair is a desktop app and CLI written in Rust for waking, pairing, and using Nintendo Switch controllers on Windows 11 and Linux. Run commands from the repository root. `Cargo.toml` declares the Rust 2024 edition and the minimum compiler version.

## Repository map

| Path | Responsibility |
| --- | --- |
| `src/main.rs`, `src/ui/` | GPUI app, settings, controller views, and system tray |
| `src/bin/joypair-cli.rs` | CLI entry point |
| `src/bluetooth/` | Standard Bluetooth using Windows APIs or Linux BlueZ |
| `src/direct_hci/` | Direct HCI pairing and reconnection, with WinUSB and Linux transports |
| `src/input/` | Controller reports, gyro, rumble, and virtual gamepad output |
| `packaging/linux/`, `.github/workflows/` | Linux packages, CI, and release builds |

## Implementation notes

- Keep platform-specific APIs behind the existing target gates. When changing shared behavior, check both Windows and Linux callers and both Bluetooth modes where relevant. Reuse shared controller and protocol code when adding a backend.
- Standard Bluetooth uses the OS stack. Direct HCI reserves a Bluetooth adapter. Keep permissions scoped to the existing driver or adapter setup flows, and preserve the ability to restore the adapter to the OS stack. See the [Direct HCI architecture](docs/direct-hci-architecture.md).
- Preserve existing settings and pairings across upgrades. Check compatibility when changing configuration, link-key storage, or the updater.
- Use synthetic Bluetooth addresses and sanitized logs in tests, docs, and PRs. Keep real link keys and vendor firmware binaries out of the repository. Follow the [security policy](SECURITY.md) for private vulnerability reports.

## Writing style

- Use em dashes sparingly in documentation, UI copy, and PR descriptions. Prefer a period or comma when it reads naturally.

## Verification

- For Rust changes, run `cargo test --locked` and `cargo build --locked --bins` on the available platform. The [CI workflow](.github/workflows/ci.yml) covers Windows and Linux, including the Linux package workflow. See [Building from source](README.md#building-from-source) for prerequisites.
- For a UI-only check without Bluetooth hardware, use `JOYPAIR_PREVIEW=1 cargo run` on Linux. For pairing, wake, adapter setup or restore, and controller output changes, use the [hardware validation checklist](docs/hardware-validation.md) when equipment is available.
- Automated tests and preview mode cannot verify radio behavior. In the PR, state which checks ran and which hardware behavior remains untested. For hardware results, include the OS, adapter VID:PID, and controllers used.
- For docs changes, check links and run `git diff --check`. Follow the [contribution guide](CONTRIBUTING.md) and use a Conventional Commit-style PR title.
