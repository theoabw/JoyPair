# Security Policy

## Scope

JoyPair runs as a normal user-mode desktop application. It only requests Administrator elevation (UAC) when you explicitly click **Set up this dongle...**, **Bind WinUSB...**, or **Restore Windows BT** to switch a USB Bluetooth adapter between Microsoft's inbox `WinUSB.sys` driver and Windows' `BTHUSB` driver.

Direct HCI link keys are stored per adapter under `%LOCALAPPDATA%\JoyPair\direct-hci\` using Windows DPAPI (`CryptProtectData`), tied to your Windows user account. On Linux, they are written with `0600` file permissions. Link keys are redacted in logs and `Debug` output.

## Reporting a vulnerability

If you find a security issue (for example, privilege escalation in the `--direct-driver-op` elevation helper, unintended file writes, or link-key leakage), please report it privately through GitHub Security Advisories on this repository instead of opening a public issue.

Include:
- Steps to reproduce or a minimal proof of concept
- Affected version or commit
- Windows or Linux version
