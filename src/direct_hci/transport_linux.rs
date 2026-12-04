//! Pure-Rust Linux `AF_BLUETOOTH` + `HCI_CHANNEL_USER` Bluetooth Classic HCI transport.
//!
//! Uses the Linux kernel's existing `btusb` firmware upload (no firmware blobs
//! needed on Linux). Requires `bluetoothd` stopped (or adapter down via
//! `hciconfig hciX down`) and `CAP_NET_ADMIN` / root.

use std::{fs, io, os::fd::RawFd};

use super::{AdapterInfo, HciInbound, HciTransport};

const AF_BLUETOOTH: libc::c_int = 31;
const BTPROTO_HCI: libc::c_int = 1;
const HCI_CHANNEL_USER: u16 = 1;

const H4_CMD: u8 = 0x01;
const H4_ACL: u8 = 0x02;
const H4_EVT: u8 = 0x04;

#[repr(C)]
struct SockAddrHci {
    hci_family: u16,
    hci_dev: u16,
    hci_channel: u16,
}

pub fn enumerate_adapters() -> Result<Vec<AdapterInfo>, String> {
    let mut adapters = Vec::new();
    let entries = fs::read_dir("/sys/class/bluetooth")
        .map_err(|e| format!("Couldn't inspect /sys/class/bluetooth: {e}"))?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("hci") || name.contains(':') {
            continue;
        }
        let dev_path = entry.path().join("device");
        let vid = read_hex_u16(&dev_path.join("../idVendor")).unwrap_or(0);
        let pid = read_hex_u16(&dev_path.join("../idProduct")).unwrap_or(0);
        adapters.push(AdapterInfo {
            id: name.clone(),
            instance_id: None,
            label: format!("Linux Bluetooth {name} ({vid:04X}:{pid:04X})"),
            vid,
            pid,
            direct_ready: true,
            driver_hint: "Linux HCI_CHANNEL_USER (requires adapter down + CAP_NET_ADMIN)".into(),
        });
    }
    adapters.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(adapters)
}

fn read_hex_u16(path: &std::path::Path) -> Option<u16> {
    let text = fs::read_to_string(path).ok()?;
    u16::from_str_radix(text.trim(), 16).ok()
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
                .find(|a| a.id.eq_ignore_ascii_case(wanted))
                .ok_or_else(|| format!("No Linux Bluetooth adapter '{wanted}' found."))?
        } else {
            adapters
                .into_iter()
                .next()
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
        let rc = unsafe {
            libc::bind(
                fd,
                &addr as *const SockAddrHci as *const libc::sockaddr,
                std::mem::size_of::<SockAddrHci>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(fd);
            }
            return Err(format!(
                "bind(HCI_CHANNEL_USER on {}) failed: {err}. Make sure bluetoothd is stopped, `hciconfig {} down` was run, and you have CAP_NET_ADMIN / sudo.",
                chosen.id, chosen.id
            ));
        }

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
        let mut buf = [0u8; 2048];
        let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut _, buf.len()) };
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
