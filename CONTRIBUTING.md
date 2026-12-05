# Contributing to JoyPair

Thanks for taking an interest in JoyPair. Bug reports, hardware compatibility reports, documentation fixes, and pull requests are all welcome.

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
3. Run `cargo test --locked` and make sure there are no compiler warnings.
4. Open a pull request against `main` and wait for the `test-windows` CI check to pass.

## Privacy and hardware testing

- **Never commit personal Bluetooth MAC addresses, link keys, or raw diagnostic logs.** Use synthetic locally administered addresses like `02:AA:BB:CC:DD:01` in tests and docs.
- **Be honest about hardware testing.** Passing `cargo test` proves logic, not radio behavior. If a PR touches `src/direct_hci/` or `src/bluetooth/`, mention in the PR description which physical adapter (VID:PID) and controllers you tested on, or clearly note if it is untested on hardware.
- **No proprietary firmware blobs.** JoyPair must remain 100% MIT-licensed and $0 to build and run. Never commit vendor firmware binaries; cold-boot loaders should read from the user's own installed OS files (such as Windows `DriverStore`).
