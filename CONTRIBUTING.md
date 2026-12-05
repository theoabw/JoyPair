# Contributing to JoyPair

Thanks for taking an interest in JoyPair. Bug reports, hardware compatibility reports, documentation fixes, and pull requests are all welcome.

## Ways to contribute

- **File an issue.** If something is broken or missing, open an issue even if you don't plan to work on it yourself. For a bug, describe what you expected, what happened, and how to reproduce it. Include your JoyPair version, OS, Bluetooth mode, and adapter or controller details when relevant. For a feature request, describe what you'd like to do with JoyPair.
- **Share a hardware report.** Reports about adapters and controllers are welcome whether they worked or ran into problems. Use the hardware compatibility template and include the adapter's VID:PID if you know it.
- **Open a pull request.** Fixes, docs improvements, and new features are welcome. If you're interested in bringing JoyPair to macOS, we'd welcome a PR, including an initial port that covers part of the app. Describe which features work and what you've tested on real hardware.

Use the [GitHub issue tracker](https://github.com/theoabw/JoyPair/issues) for bugs, hardware reports, and feature requests. Report vulnerabilities privately as described in the [security policy](SECURITY.md).

## Development setup

On Windows 11:

1. Install Rust 1.99 or newer (`rustup`).
2. Install Visual Studio Build Tools (Desktop development with C++) and the Windows 10/11 SDK.
3. Run the test suite:

```powershell
cargo test --locked
cargo build --locked --bins
```

For release builds (`cargo build --locked --release --bins`), GPUI needs `fxc.exe` from the Windows SDK on `PATH`.

On Linux, you can run `cargo test --locked` and preview the UI layout with `JOYPAIR_PREVIEW=1 cargo run`.

## Pull request workflow

All changes go into `main` through pull requests:

1. Create a branch from `main` (for example `fix/adapter-detection` or `feat/intel-firmware`).
2. Keep changes focused and add unit tests where practical.
3. For code changes, run `cargo test --locked` and make sure there are no compiler warnings.
4. Open a pull request against `main` and wait for the Windows and Linux CI checks to pass.
5. Use a Conventional Commit-style PR title in the form `type(scope): summary`, with an optional scope. Examples include `fix(linux): restore BlueZ after Direct HCI`, `docs: clarify adapter setup`, and `feat(macos): add Bluetooth pairing support`.

## Privacy and hardware testing

- **Never commit personal Bluetooth MAC addresses, link keys, or raw diagnostic logs.** Use synthetic locally administered addresses like `02:AA:BB:CC:DD:01` in tests and docs.
- **Be honest about hardware testing.** Passing `cargo test` proves logic, not radio behavior. If a PR touches `src/direct_hci/` or `src/bluetooth/`, mention in the PR description which physical adapter (VID:PID) and controllers you tested on, or clearly note if it is untested on hardware.
- **No proprietary firmware blobs.** JoyPair must remain 100% MIT-licensed and $0 to build and run. Never commit vendor firmware binaries; cold-boot loaders should read from the user's own installed OS files (such as Windows `DriverStore`).
