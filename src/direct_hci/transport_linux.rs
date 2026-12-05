//! Pure-Rust Linux `AF_BLUETOOTH` + `HCI_CHANNEL_USER` Bluetooth Classic HCI transport.
//!
//! Uses the Linux kernel's existing `btusb` firmware upload (no firmware blobs
//! needed on Linux). Requires the target `hciX` interface to be powered off
//! (`btmgmt -i hciX power off`) and `CAP_NET_ADMIN` (or `sudo`).

use std::{
    fs, io,
    os::fd::RawFd,
    path::{Path, PathBuf},
    process::Command,
};

use super::{AdapterInfo, HciInbound, HciTransport};

const AF_BLUETOOTH: libc::c_int = 31;
const BTPROTO_HCI: libc::c_int = 1;
const HCI_CHANNEL_USER: u16 = 1;
const HCI_CHANNEL_CONTROL: u16 = 3;
const HCI_DEV_NONE: u16 = 0xFFFF;

const MGMT_OP_READ_INFO: u16 = 0x0004;
const MGMT_OP_SET_CONNECTABLE: u16 = 0x0007;
const MGMT_OP_SET_FAST_CONNECTABLE: u16 = 0x001F;
const MGMT_EV_CMD_COMPLETE: u16 = 0x0001;
const MGMT_EV_CMD_STATUS: u16 = 0x0002;

pub const MGMT_SETTING_CONNECTABLE: u32 = 1 << 1;
pub const MGMT_SETTING_FAST_CONNECTABLE: u32 = 1 << 2;

const H4_CMD: u8 = 0x01;
const H4_ACL: u8 = 0x02;
const H4_EVT: u8 = 0x04;

// From Linux <bluetooth/hci.h>
const HCI_UP_BIT: u32 = 1 << 0;
const HCIDEVUP: libc::c_ulong = 0x4004_48C9;
const HCIDEVDOWN: libc::c_ulong = 0x4004_48CA;
const HCIGETDEVINFO: libc::c_ulong = 0x8004_48D3;

#[repr(C)]
struct SockAddrHci {
    hci_family: u16,
    hci_dev: u16,
    hci_channel: u16,
}

#[repr(C)]
#[derive(Default)]
struct HciDevStats {
    err_rx: u32,
    err_tx: u32,
    cmd_tx: u32,
    evt_rx: u32,
    acl_tx: u32,
    acl_rx: u32,
    sco_tx: u32,
    sco_rx: u32,
    byte_rx: u32,
    byte_tx: u32,
}

#[repr(C)]
#[derive(Default)]
struct HciDevInfo {
    dev_id: u16,
    name: [u8; 8],
    bdaddr: [u8; 6],
    flags: u32,
    dev_type: u8,
    features: [u8; 8],
    pkt_type: u32,
    link_policy: u32,
    link_mode: u32,
    acl_mtu: u16,
    acl_pkts: u16,
    sco_mtu: u16,
    sco_pkts: u16,
    stat: HciDevStats,
}

/// Returns true if the current process has effective `CAP_NET_ADMIN` (bit 12)
/// or is running as root, which Linux requires to bind `HCI_CHANNEL_USER`.
pub fn has_cap_net_admin() -> bool {
    if unsafe { libc::geteuid() } == 0 {
        return true;
    }
    let Ok(status) = fs::read_to_string("/proc/self/status") else {
        return false;
    };
    for line in status.lines() {
        if let Some(hex) = line.strip_prefix("CapEff:")
            && let Ok(mask) = u64::from_str_radix(hex.trim(), 16)
        {
            return (mask & (1u64 << 12)) != 0;
        }
    }
    false
}

/// Query whether `hci<dev_id>` is currently UP (`HCI_UP` flag set in kernel).
/// Returns `None` if the socket or ioctl is unavailable.
pub fn is_hci_up(dev_id: u16) -> Option<bool> {
    let fd = unsafe { libc::socket(AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, BTPROTO_HCI) };
    if fd < 0 {
        return None;
    }
    let mut info = HciDevInfo {
        dev_id,
        ..HciDevInfo::default()
    };
    let rc = unsafe { libc::ioctl(fd, HCIGETDEVINFO as _, &mut info as *mut HciDevInfo) };
    unsafe {
        libc::close(fd);
    }
    if rc < 0 {
        None
    } else {
        Some((info.flags & HCI_UP_BIT) != 0)
    }
}

const UDEV_RULES_PATH: &str = "/etc/udev/rules.d/70-joypair.rules";
const UDEV_RULES_CONTENT: &str = "\
# Installed by JoyPair so logged-in desktop users can create virtual Switch/DS4/Xbox gamepads
# and access Nintendo Switch hidraw devices (for live preview, DSU, Steam Input, and HD Rumble).
KERNEL==\"uhid\", TAG+=\"uaccess\"
KERNEL==\"uinput\", TAG+=\"uaccess\"
KERNEL==\"hidraw*\", KERNELS==\"*057E:2006*\", TAG+=\"uaccess\"
KERNEL==\"hidraw*\", KERNELS==\"*057E:2007*\", TAG+=\"uaccess\"
KERNEL==\"hidraw*\", KERNELS==\"*057E:2009*\", TAG+=\"uaccess\"
KERNEL==\"hidraw*\", KERNELS==\"*057E:200E*\", TAG+=\"uaccess\"
KERNEL==\"hidraw*\", ATTRS{idVendor}==\"057e\", ATTRS{idProduct}==\"2006\", TAG+=\"uaccess\"
KERNEL==\"hidraw*\", ATTRS{idVendor}==\"057e\", ATTRS{idProduct}==\"2007\", TAG+=\"uaccess\"
KERNEL==\"hidraw*\", ATTRS{idVendor}==\"057e\", ATTRS{idProduct}==\"2009\", TAG+=\"uaccess\"
KERNEL==\"hidraw*\", ATTRS{idVendor}==\"057e\", ATTRS{idProduct}==\"200e\", TAG+=\"uaccess\"
";
const MODULES_LOAD_PATH: &str = "/etc/modules-load.d/joypair.conf";
const MODULES_LOAD_CONTENT: &str = "\
# Installed by JoyPair so virtual controller kernel modules load at boot
uhid
uinput
";

pub struct LinuxSetupResult {
    pub message: String,
    pub needs_relaunch: bool,
}

/// Handle internal elevated helper flags when JoyPair re-invokes itself via
/// `pkexec` on Linux (mirroring Windows' `--direct-driver-op` UAC helper).
/// Returns `Some(exit_code)` if an internal helper command was handled.
pub fn maybe_handle_internal_cli_args() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1)?.as_str();
    match mode {
        "--linux-direct-setup" => {
            let hci = args.get(2).map(String::as_str).unwrap_or("");
            let uid = parse_uid_flag(&args);
            let target_exe = parse_exe_flag(&args);
            match run_privileged_direct_setup(hci, uid, target_exe.as_deref()) {
                Ok(msg) => {
                    println!("{msg}");
                    Some(0)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        "--linux-direct-restore" => {
            let hci = args.get(2).map(String::as_str).unwrap_or("");
            match run_btmgmt_power(hci, true) {
                Ok(msg) => {
                    println!("{msg}");
                    Some(0)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        "--linux-udev-setup" => {
            let uid = parse_uid_flag(&args);
            let target_exe = parse_exe_flag(&args);
            match run_privileged_udev_setup(uid, target_exe.as_deref()) {
                Ok(msg) => {
                    println!("{msg}");
                    Some(0)
                }
                Err(err) => {
                    eprintln!("{err}");
                    Some(1)
                }
            }
        }
        _ => None,
    }
}

fn parse_uid_flag(args: &[String]) -> Option<u32> {
    let pos = args.iter().position(|a| a == "--uid")?;
    args.get(pos + 1)?.parse::<u32>().ok()
}

fn parse_exe_flag(args: &[String]) -> Option<PathBuf> {
    let pos = args.iter().position(|a| a == "--exe")?;
    let raw = args.get(pos + 1)?;
    let path = PathBuf::from(raw);
    path.is_file().then_some(path)
}

/// Power an HCI interface UP or DOWN directly in-process via Linux `HCIDEVUP` /
/// `HCIDEVDOWN` ioctl (requires `CAP_NET_ADMIN`, zero Polkit prompts).
pub fn power_hci_in_process(dev_id: u16, powered: bool) -> Result<(), String> {
    let fd = unsafe { libc::socket(AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, BTPROTO_HCI) };
    if fd < 0 {
        return Err(format!(
            "socket(AF_BLUETOOTH, BTPROTO_HCI) failed: {}",
            io::Error::last_os_error()
        ));
    }
    let req = if powered { HCIDEVUP } else { HCIDEVDOWN };
    let rc = unsafe { libc::ioctl(fd, req as _, dev_id as libc::c_ulong) };
    let err = io::Error::last_os_error();
    unsafe {
        libc::close(fd);
    }
    if rc < 0 {
        // EALREADY means the interface is already in the desired state.
        if err.raw_os_error() == Some(libc::EALREADY) {
            return Ok(());
        }
        return Err(format!(
            "HCI power {} ioctl on hci{dev_id} failed: {err}",
            if powered { "on" } else { "off" }
        ));
    }
    Ok(())
}

/// One-click Linux Direct HCI setup via a single Polkit (`pkexec`) prompt:
/// powers off `hci_name`, grants `cap_net_admin=ep` to JoyPair, and enables
/// `/dev/uhid` & `/dev/uinput` access for the desktop user.
///
/// If JoyPair already has `CAP_NET_ADMIN` and `/dev/uhid` & `/dev/uinput` are
/// already accessible, powers off `hci_name` directly in-process with zero prompt.
pub fn run_linux_setup(hci_name: &str) -> Result<LinuxSetupResult, String> {
    if !is_valid_hci_name(hci_name) {
        return Err(format!("Invalid Linux HCI adapter name '{hci_name}'."));
    }
    let had_cap = has_cap_net_admin();
    let virtual_ready = crate::input::uhid_linux::is_uhid_accessible().is_ok()
        && crate::input::uinput_linux::is_uinput_accessible().is_ok();
    if had_cap && virtual_ready {
        let dev_idx: u16 = hci_name
            .trim_start_matches("hci")
            .parse()
            .map_err(|_| format!("Invalid HCI device name '{hci_name}'"))?;
        power_hci_in_process(dev_idx, false)?;
        return Ok(LinuxSetupResult {
            message: format!("Powered off {hci_name} for Direct HCI."),
            needs_relaunch: false,
        });
    }

    let uid = unsafe { libc::getuid() };
    let exe = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| format!("Couldn't locate JoyPair executable: {e}"))?;

    let message = if unsafe { libc::geteuid() } == 0 {
        run_privileged_direct_setup(hci_name, Some(uid), Some(&exe))?
    } else {
        let output = Command::new("pkexec")
            .arg(&exe)
            .args(["--linux-direct-setup", hci_name, "--uid", &uid.to_string(), "--exe"])
            .arg(&exe)
            .output()
            .map_err(|e| {
                format!(
                    "Couldn't launch Polkit (`pkexec`): {e}. Install `polkit` or run setup manually."
                )
            })?;
        parse_pkexec_output(output, "Direct HCI setup")?
    };

    Ok(LinuxSetupResult {
        message,
        needs_relaunch: !had_cap,
    })
}

/// One-click Linux BlueZ restore: powers `hci_name` back on directly in-process
/// if JoyPair already has `CAP_NET_ADMIN`, otherwise via Polkit (`pkexec`).
pub fn run_linux_restore(hci_name: &str) -> Result<String, String> {
    if !is_valid_hci_name(hci_name) {
        return Err(format!("Invalid Linux HCI adapter name '{hci_name}'."));
    }
    if has_cap_net_admin() {
        let dev_idx: u16 = hci_name
            .trim_start_matches("hci")
            .parse()
            .map_err(|_| format!("Invalid HCI device name '{hci_name}'"))?;
        if power_hci_in_process(dev_idx, true).is_ok() {
            return Ok(format!("Restored {hci_name} to BlueZ (powered on)."));
        }
        return run_btmgmt_power(hci_name, true);
    }
    let exe = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| format!("Couldn't locate JoyPair executable: {e}"))?;
    let output = Command::new("pkexec")
        .arg(&exe)
        .args(["--linux-direct-restore", hci_name])
        .output()
        .map_err(|e| format!("Couldn't launch Polkit (`pkexec`): {e}"))?;
    parse_pkexec_output(output, "Restore BlueZ")
}

/// One-click Linux `/dev/uhid`, `/dev/uinput`, Nintendo `/dev/hidraw`, and BlueZ
/// Fast Page Scan (`fast-connectable`) setup via Polkit (`pkexec`).
pub fn run_linux_udev_setup() -> Result<String, String> {
    let uid = unsafe { libc::getuid() };
    let exe = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| format!("Couldn't locate JoyPair executable: {e}"))?;
    if unsafe { libc::geteuid() } == 0 {
        return run_privileged_udev_setup(Some(uid), Some(&exe));
    }
    let output = Command::new("pkexec")
        .arg(&exe)
        .args(["--linux-udev-setup", "--uid", &uid.to_string(), "--exe"])
        .arg(&exe)
        .output()
        .map_err(|e| format!("Couldn't launch Polkit (`pkexec`): {e}"))?;
    parse_pkexec_output(output, "Linux permissions & Fast Wake setup")
}

fn parse_pkexec_output(output: std::process::Output, op: &str) -> Result<String, String> {
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if output.status.success() {
        Ok(if stdout.is_empty() {
            format!("{op} succeeded.")
        } else {
            stdout
        })
    } else if output.status.code() == Some(126) || output.status.code() == Some(127) {
        Err(format!("{op} was cancelled or Polkit authentication failed."))
    } else {
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        Err(format!(
            "{op} failed: {}",
            if detail.is_empty() {
                format!("exit status {}", output.status)
            } else {
                detail
            }
        ))
    }
}

fn run_privileged_direct_setup(
    hci_name: &str,
    uid: Option<u32>,
    target_exe: Option<&Path>,
) -> Result<String, String> {
    if !is_valid_hci_name(hci_name) {
        return Err(format!("Invalid Linux HCI adapter name '{hci_name}'."));
    }

    let mut notes = Vec::new();

    // 1. Power off target HCI adapter so BlueZ releases it for HCI_CHANNEL_USER.
    let bt_msg = run_btmgmt_power(hci_name, false)?;
    notes.push(bt_msg);

    // 2. Grant CAP_NET_ADMIN to the JoyPair binary (and sibling joypair / joypair-cli).
    let exe = match target_exe {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe()
            .and_then(fs::canonicalize)
            .map_err(|e| format!("Couldn't locate JoyPair executable: {e}"))?,
    };
    apply_cap_net_admin(&exe)?;
    if let Some(dir) = exe.parent() {
        for sibling in ["joypair", "joypair-cli"] {
            let candidate = dir.join(sibling);
            if candidate.is_file() && candidate != exe {
                let _ = apply_cap_net_admin(&candidate);
            }
        }
    }
    notes.push("Granted CAP_NET_ADMIN to JoyPair.".into());

    // 3. Configure /dev/uhid, /dev/uinput & Nintendo hidraw udev rules + immediate ACL access.
    match run_privileged_udev_setup(uid, Some(&exe)) {
        Ok(msg) => notes.push(msg),
        Err(err) => notes.push(format!("Warning: {err}")),
    }

    Ok(notes.join(" "))
}

fn apply_cap_net_admin(path: &Path) -> Result<(), String> {
    let output = Command::new("setcap")
        .arg("cap_net_admin=ep")
        .arg(path)
        .output()
        .map_err(|e| format!("Couldn't run `setcap` (install `libcap`): {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(format!(
            "setcap cap_net_admin=ep {} failed: {stderr}",
            path.display()
        ))
    }
}

fn run_privileged_udev_setup(
    uid: Option<u32>,
    target_exe: Option<&Path>,
) -> Result<String, String> {
    fs::write(UDEV_RULES_PATH, UDEV_RULES_CONTENT)
        .map_err(|e| format!("Couldn't write {UDEV_RULES_PATH}: {e}"))?;
    let _ = fs::write(MODULES_LOAD_PATH, MODULES_LOAD_CONTENT);

    // Load uhid and uinput kernel modules immediately (on Arch Linux, static /dev
    // nodes return ENODEV to unprivileged opens until modprobe loads the modules).
    let mut modprobe_errors = Vec::new();
    for module in ["uhid", "uinput"] {
        match Command::new("modprobe").arg(module).output() {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                modprobe_errors.push(format!("{module}: {err}"));
            }
            Err(err) => modprobe_errors.push(format!("{module}: {err}")),
        }
    }

    let _ = Command::new("udevadm")
        .args(["control", "--reload-rules"])
        .status();
    let _ = Command::new("udevadm")
        .args([
            "trigger",
            "--subsystem-match=misc",
            "--sysname-match=uhid",
            "--sysname-match=uinput",
        ])
        .status();
    let _ = Command::new("udevadm")
        .args(["trigger", "--subsystem-match=hidraw"])
        .status();
    let _ = Command::new("udevadm").arg("settle").status();

    // Also grant immediate ACL to the invoking desktop user in case logind uaccess
    // didn't update immediately on the active seat.
    if let Some(uid) = uid {
        let spec = format!("u:{uid}:rw");
        for dev in ["/dev/uhid", "/dev/uinput"] {
            if Path::new(dev).exists() {
                let _ = Command::new("setfacl").args(["-m", &spec, dev]).status();
            }
        }
    }

    // Grant CAP_NET_ADMIN (best-effort) so future JoyPair launches can keep BlueZ
    // Fast Page Scan (`fast-connectable`) enabled automatically with zero Polkit prompts.
    if let Some(exe) = target_exe {
        let _ = apply_cap_net_admin(exe);
        if let Some(dir) = exe.parent() {
            for sibling in ["joypair", "joypair-cli"] {
                let candidate = dir.join(sibling);
                if candidate.is_file() && candidate != exe {
                    let _ = apply_cap_net_admin(&candidate);
                }
            }
        }
    }

    // Enable Interlaced Fast Page Scan (`connectable` + `fast-connectable`) on all
    // currently powered BlueZ adapters so sleeping Joy-Cons wake on a normal button press.
    let mut fast_wake_count = 0usize;
    if let Ok(entries) = fs::read_dir("/sys/class/bluetooth") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(idx) = parse_hci_index(&name)
                && is_hci_up(idx) == Some(true)
                && enable_bluez_fast_connectable(idx).is_ok()
            {
                fast_wake_count += 1;
            }
        }
    }

    if modprobe_errors.is_empty() {
        let wake_note = if fast_wake_count > 0 {
            " and enabled BlueZ Fast Page Scan for normal-button wakes"
        } else {
            ""
        };
        Ok(format!(
            "Enabled /dev/uhid, /dev/uinput & Nintendo /dev/hidraw access{wake_note}."
        ))
    } else if kernel_modules_dir_missing() {
        Err(
            "Saved /etc/modules-load.d/joypair.conf and /etc/udev/rules.d/70-joypair.rules, but your Linux kernel was updated since boot so uhid/uinput cannot load until you reboot once.".into(),
        )
    } else {
        Err(format!(
            "Saved udev/module rules, but modprobe failed ({}).",
            modprobe_errors.join("; ")
        ))
    }
}

/// Extract `N` from `"hciN"` or `"/org/bluez/hciN"`.
pub fn parse_hci_index(name_or_path: &str) -> Option<u16> {
    let tail = name_or_path.rsplit('/').next()?;
    let digits = tail.strip_prefix("hci")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u16>().ok()
}

fn open_mgmt_socket() -> Result<RawFd, String> {
    let fd = unsafe { libc::socket(AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, BTPROTO_HCI) };
    if fd < 0 {
        return Err(format!(
            "socket(AF_BLUETOOTH, BTPROTO_HCI) failed: {}",
            io::Error::last_os_error()
        ));
    }
    let addr = SockAddrHci {
        hci_family: AF_BLUETOOTH as u16,
        hci_dev: HCI_DEV_NONE,
        hci_channel: HCI_CHANNEL_CONTROL,
    };
    let rc = unsafe {
        libc::bind(
            fd,
            (&addr as *const SockAddrHci).cast::<libc::sockaddr>(),
            std::mem::size_of::<SockAddrHci>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        let err = io::Error::last_os_error();
        unsafe {
            libc::close(fd);
        }
        return Err(format!("bind(HCI_CHANNEL_CONTROL) failed: {err}"));
    }
    let tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 500_000,
    };
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&tv as *const libc::timeval).cast::<libc::c_void>(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
    Ok(fd)
}

fn mgmt_call(fd: RawFd, opcode: u16, index: u16, params: &[u8]) -> Result<Vec<u8>, String> {
    let mut pkt = Vec::with_capacity(6 + params.len());
    pkt.extend_from_slice(&opcode.to_le_bytes());
    pkt.extend_from_slice(&index.to_le_bytes());
    pkt.extend_from_slice(&(params.len() as u16).to_le_bytes());
    pkt.extend_from_slice(params);

    let written = unsafe { libc::write(fd, pkt.as_ptr().cast::<libc::c_void>(), pkt.len()) };
    if written != pkt.len() as isize {
        return Err(format!(
            "MGMT write opcode 0x{opcode:04X} failed: {}",
            io::Error::last_os_error()
        ));
    }

    let mut buf = [0u8; 512];
    for _ in 0..16 {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) };
        if n < 0 {
            return Err(format!(
                "MGMT read opcode 0x{opcode:04X} failed: {}",
                io::Error::last_os_error()
            ));
        }
        let n = n as usize;
        if n < 9 {
            continue;
        }
        let ev_code = u16::from_le_bytes([buf[0], buf[1]]);
        let ev_idx = u16::from_le_bytes([buf[2], buf[3]]);
        let ev_len = u16::from_le_bytes([buf[4], buf[5]]) as usize;
        if ev_idx != index || 6 + ev_len > n || ev_len < 3 {
            continue;
        }
        let payload = &buf[6..6 + ev_len];
        let resp_op = u16::from_le_bytes([payload[0], payload[1]]);
        let status = payload[2];
        if resp_op != opcode {
            continue;
        }
        if ev_code == MGMT_EV_CMD_COMPLETE {
            if status == 0 {
                return Ok(payload[3..].to_vec());
            }
            return Err(format!(
                "MGMT opcode 0x{opcode:04X} on hci{index} returned status 0x{status:02X}"
            ));
        }
        if ev_code == MGMT_EV_CMD_STATUS {
            if status == 0 {
                return Ok(Vec::new());
            }
            return Err(format!(
                "MGMT opcode 0x{opcode:04X} on hci{index} rejected with status 0x{status:02X}"
            ));
        }
    }
    Err(format!("Timed out waiting for MGMT opcode 0x{opcode:04X} reply on hci{index}"))
}

fn parse_mgmt_read_info_settings(rp: &[u8]) -> Option<(u32, u32)> {
    // mgmt_rp_read_info: bdaddr[6], version(1), manufacturer(2), supported(4), current(4)
    if rp.len() < 17 {
        return None;
    }
    let supported = u32::from_le_bytes([rp[9], rp[10], rp[11], rp[12]]);
    let current = u32::from_le_bytes([rp[13], rp[14], rp[15], rp[16]]);
    Some((supported, current))
}

/// Query `(supported_settings, current_settings)` for `hci<index>` via the
/// Linux Bluetooth Management socket (`MGMT_OP_READ_INFO`). Works unprivileged.
pub fn read_mgmt_settings(hci_index: u16) -> Result<(u32, u32), String> {
    let fd = open_mgmt_socket()?;
    let res = mgmt_call(fd, MGMT_OP_READ_INFO, hci_index, &[]);
    unsafe {
        libc::close(fd);
    }
    let rp = res?;
    parse_mgmt_read_info_settings(&rp)
        .ok_or_else(|| format!("Short MGMT_OP_READ_INFO response ({} bytes)", rp.len()))
}

/// Enable `connectable` and `fast-connectable` (Interlaced Fast Page Scan) on
/// a BlueZ-managed `hci<index>` via the Linux Bluetooth Management socket.
/// Requires `CAP_NET_ADMIN` (or root).
pub fn enable_bluez_fast_connectable(hci_index: u16) -> Result<(), String> {
    if !has_cap_net_admin() {
        return Err("CAP_NET_ADMIN required to enable BlueZ Fast Page Scan.".into());
    }
    let fd = open_mgmt_socket()?;
    let res = (|| {
        // Re-assert connectable (Page Scan) and enable fast-connectable (Interlaced Fast Page Scan)
        // so the kernel re-programs HCI_Write_Page_Scan_Type + Activity + Write_Scan_Enable.
        let _ = mgmt_call(fd, MGMT_OP_SET_CONNECTABLE, hci_index, &[0]);
        mgmt_call(fd, MGMT_OP_SET_CONNECTABLE, hci_index, &[1])?;
        mgmt_call(fd, MGMT_OP_SET_FAST_CONNECTABLE, hci_index, &[1])?;
        Ok(())
    })();
    unsafe {
        libc::close(fd);
    }
    res
}

/// Returns true when `/usr/lib/modules/<running-release>` doesn't exist (common
/// on Arch Linux after a kernel upgrade before rebooting).
pub fn kernel_modules_dir_missing() -> bool {
    let Ok(release) = fs::read_to_string("/proc/sys/kernel/osrelease") else {
        return false;
    };
    let rel = release.trim();
    if rel.is_empty() {
        return false;
    }
    !Path::new("/usr/lib/modules").join(rel).exists()
        && !Path::new("/lib/modules").join(rel).exists()
}

fn run_btmgmt_power(hci_name: &str, powered: bool) -> Result<String, String> {
    if !is_valid_hci_name(hci_name) {
        return Err(format!("Invalid Linux HCI adapter name '{hci_name}'."));
    }
    let state = if powered { "on" } else { "off" };
    let output = Command::new("btmgmt")
        .args(["-i", hci_name, "power", state])
        .output()
        .map_err(|e| {
            format!(
                "Couldn't run `btmgmt` (install `bluez-utils` or run `sudo btmgmt -i {hci_name} power {state}`): {e}"
            )
        })?;
    if output.status.success() {
        if powered {
            Ok(format!("Restored {hci_name} to BlueZ (powered on)."))
        } else {
            Ok(format!("Powered off {hci_name} for Direct HCI."))
        }
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        Err(format!(
            "btmgmt -i {hci_name} power {state} failed: {}",
            if detail.is_empty() {
                format!("exit status {}", output.status)
            } else {
                detail
            }
        ))
    }
}

/// Power off or on a Linux `hciX` adapter via `btmgmt` (using `pkexec` if
/// unprivileged). Strictly validates the `hci<digits>` name before invoking.
pub fn set_adapter_power(hci_name: &str, powered: bool) -> Result<String, String> {
    if powered {
        run_linux_restore(hci_name)
    } else {
        run_linux_setup(hci_name).map(|res| res.message)
    }
}

fn is_valid_hci_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("hci") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

pub fn enumerate_adapters() -> Result<Vec<AdapterInfo>, String> {
    let mut adapters = Vec::new();
    let entries = match fs::read_dir("/sys/class/bluetooth") {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(adapters),
        Err(err) => return Err(format!("Couldn't inspect /sys/class/bluetooth: {err}")),
    };
    let cap_ok = has_cap_net_admin();

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !is_valid_hci_name(&name) {
            continue;
        }
        let dev_idx: u16 = match name.trim_start_matches("hci").parse() {
            Ok(idx) => idx,
            Err(_) => continue,
        };
        let dev_path = entry.path().join("device");
        let vid = read_hex_u16(&dev_path.join("../idVendor")).unwrap_or(0);
        let pid = read_hex_u16(&dev_path.join("../idProduct")).unwrap_or(0);
        let manufacturer = read_trimmed(&dev_path.join("../manufacturer"));
        let product = read_trimmed(&dev_path.join("../product"));
        let is_external = match read_trimmed(&dev_path.join("../removable")).as_deref() {
            Some("removable") => Some(true),
            Some("fixed") => Some(false),
            _ => None,
        };
        let friendly = match (manufacturer.as_deref(), product.as_deref()) {
            (Some(m), Some(p)) if !p.to_ascii_lowercase().contains(&m.to_ascii_lowercase()) => {
                format!("{m} {p} ({name})")
            }
            (_, Some(p)) => format!("{p} ({name})"),
            (Some(m), None) => format!("{m} Bluetooth ({name})"),
            (None, None) => format!("Linux Bluetooth {name}"),
        };

        let is_up = is_hci_up(dev_idx);
        let (direct_ready, driver_hint) = match (is_up, cap_ok) {
            (Some(false), true) => (
                true,
                "Linux HCI_CHANNEL_USER (ready)".to_string(),
            ),
            (Some(true), true) => (
                false,
                "Managed by BlueZ (powered on) — click Set up to switch to Direct HCI".to_string(),
            ),
            (Some(false), false) => (
                false,
                "Adapter powered off — click Set up to grant Direct HCI permissions (Polkit)".to_string(),
            ),
            (Some(true), false) => (
                false,
                "Managed by BlueZ — click Set up for one-click Direct HCI permissions (Polkit)".to_string(),
            ),
            (None, true) => (
                true,
                "Linux HCI_CHANNEL_USER (state unknown; ensure powered off)".to_string(),
            ),
            (None, false) => (
                false,
                "Managed by BlueZ — click Set up for one-click Direct HCI permissions (Polkit)".to_string(),
            ),
        };

        adapters.push(AdapterInfo {
            id: name.clone(),
            instance_id: Some(name),
            label: friendly,
            vid,
            pid,
            direct_ready,
            is_external,
            driver_hint,
        });
    }
    super::sort_adapters(&mut adapters);
    Ok(adapters)
}

fn read_hex_u16(path: &Path) -> Option<u16> {
    let text = fs::read_to_string(path).ok()?;
    u16::from_str_radix(text.trim(), 16).ok()
}

fn read_trimmed(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub struct LinuxHciTransport {
    fd: RawFd,
}

impl LinuxHciTransport {
    pub fn open(adapter_id: Option<&str>) -> Result<(Self, AdapterInfo), String> {
        let adapters = enumerate_adapters()?;
        let chosen = if let Some(wanted) = adapter_id {
            adapters
                .into_iter()
                .find(|a| {
                    a.id.eq_ignore_ascii_case(wanted)
                        || format!("{:04x}:{:04x}", a.vid, a.pid).eq_ignore_ascii_case(wanted)
                })
                .ok_or_else(|| format!("No Linux Bluetooth adapter matching '{wanted}' found."))?
        } else {
            adapters
                .iter()
                .find(|a| a.direct_ready)
                .cloned()
                .or_else(|| adapters.into_iter().next())
                .ok_or_else(|| "No /sys/class/bluetooth/hci* adapters found.".to_string())?
        };
        let dev_idx: u16 = chosen
            .id
            .trim_start_matches("hci")
            .parse()
            .map_err(|_| format!("Invalid HCI device name '{}'", chosen.id))?;

        let fd = unsafe {
            libc::socket(
                AF_BLUETOOTH,
                libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                BTPROTO_HCI,
            )
        };
        if fd < 0 {
            return Err(format!(
                "socket(AF_BLUETOOTH, BTPROTO_HCI) failed: {}",
                io::Error::last_os_error()
            ));
        }

        let addr = SockAddrHci {
            hci_family: AF_BLUETOOTH as u16,
            hci_dev: dev_idx,
            hci_channel: HCI_CHANNEL_USER,
        };
        let mut rc = unsafe {
            libc::bind(
                fd,
                &addr as *const SockAddrHci as *const libc::sockaddr,
                std::mem::size_of::<SockAddrHci>() as libc::socklen_t,
            )
        };
        // If BlueZ auto-powered the user's chosen adapter back on (e.g. after
        // closing JoyPair or rebooting) and we already have CAP_NET_ADMIN,
        // bring it down cleanly in-process and bind HCI_CHANNEL_USER immediately.
        if rc < 0
            && io::Error::last_os_error().raw_os_error() == Some(libc::EBUSY)
            && has_cap_net_admin()
            && power_hci_in_process(dev_idx, false).is_ok()
        {
            for _ in 0..15 {
                std::thread::sleep(std::time::Duration::from_millis(20));
                rc = unsafe {
                    libc::bind(
                        fd,
                        &addr as *const SockAddrHci as *const libc::sockaddr,
                        std::mem::size_of::<SockAddrHci>() as libc::socklen_t,
                    )
                };
                if rc == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::EBUSY) {
                    break;
                }
            }
        }
        if rc < 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(fd);
            }
            let hint = match err.raw_os_error() {
                Some(libc::EPERM) | Some(libc::EACCES) => format!(
                    "Permission denied opening HCI_CHANNEL_USER on {}. Grant CAP_NET_ADMIN (`sudo setcap cap_net_admin=ep <joypair>`) or run with `sudo`.",
                    chosen.id
                ),
                Some(libc::EBUSY) => format!(
                    "{} is currently powered on / owned by BlueZ. Power it off first with `sudo btmgmt -i {} power off`.",
                    chosen.id, chosen.id
                ),
                _ => format!(
                    "bind(HCI_CHANNEL_USER on {}) failed: {err}. Power off the adapter (`sudo btmgmt -i {} power off`) and ensure CAP_NET_ADMIN.",
                    chosen.id, chosen.id
                ),
            };
            return Err(hint);
        }

        let mut chosen = chosen;
        chosen.direct_ready = true;
        chosen.driver_hint = "Linux HCI_CHANNEL_USER (Direct HCI active)".into();

        Ok((Self { fd }, chosen))
    }

    fn write_all(&self, data: &[u8]) -> Result<(), String> {
        let rc = unsafe { libc::write(self.fd, data.as_ptr() as *const _, data.len()) };
        if rc < 0 {
            return Err(format!(
                "Linux HCI socket write failed: {}",
                io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}

impl HciTransport for LinuxHciTransport {
    fn send_cmd(&mut self, opcode: u16, params: &[u8]) -> Result<(), String> {
        let mut frame = Vec::with_capacity(4 + params.len());
        frame.push(H4_CMD);
        frame.extend_from_slice(&opcode.to_le_bytes());
        frame.push(params.len() as u8);
        frame.extend_from_slice(params);
        self.write_all(&frame)
    }

    fn send_acl(&mut self, handle: u16, pb_flag: u8, payload: &[u8]) -> Result<(), String> {
        let mut frame = Vec::with_capacity(5 + payload.len());
        frame.push(H4_ACL);
        let hdr = (handle & 0x0FFF) | (((pb_flag as u16) & 0x03) << 12);
        frame.extend_from_slice(&hdr.to_le_bytes());
        frame.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        frame.extend_from_slice(payload);
        self.write_all(&frame)
    }

    fn poll_packet(&mut self, timeout_ms: u32) -> Result<Option<HciInbound>, String> {
        let mut pfd = libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms as libc::c_int) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                return Ok(None);
            }
            return Err(format!("Linux HCI poll failed: {err}"));
        }
        if rc == 0 {
            return Ok(None);
        }
        if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            return Err("Linux HCI adapter disconnected or closed.".into());
        }
        let mut buf = [0u8; 2048];
        let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut _, buf.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock || err.kind() == io::ErrorKind::Interrupted {
                return Ok(None);
            }
            return Err(format!("Linux HCI socket read failed: {err}"));
        }
        if n <= 1 {
            return Ok(None);
        }
        let pkt = &buf[..n as usize];
        match pkt[0] {
            H4_EVT => Ok(Some(HciInbound::Event(pkt[1..].to_vec()))),
            H4_ACL => Ok(Some(HciInbound::Acl(pkt[1..].to_vec()))),
            _ => Ok(None),
        }
    }
}

impl Drop for LinuxHciTransport {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.fd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_linux_hci_names() {
        assert!(is_valid_hci_name("hci0"));
        assert!(is_valid_hci_name("hci12"));
        assert!(!is_valid_hci_name("hci"));
        assert!(!is_valid_hci_name("hci0:256"));
        assert!(!is_valid_hci_name("hci0; rm -rf /"));
        assert!(!is_valid_hci_name("usb0"));
    }

    #[test]
    fn parses_hci_index_and_mgmt_info_settings() {
        assert_eq!(parse_hci_index("hci0"), Some(0));
        assert_eq!(parse_hci_index("/org/bluez/hci2"), Some(2));
        assert_eq!(parse_hci_index("/org/bluez/hci"), None);
        assert_eq!(parse_hci_index("usb0"), None);

        let mut rp = [0u8; 20];
        rp[9..13].copy_from_slice(&0x0000_0007u32.to_le_bytes());
        rp[13..17].copy_from_slice(&0x0000_0003u32.to_le_bytes());
        assert_eq!(
            parse_mgmt_read_info_settings(&rp),
            Some((0x0000_0007, 0x0000_0003))
        );
        assert_eq!(parse_mgmt_read_info_settings(&rp[..16]), None);
    }
}
