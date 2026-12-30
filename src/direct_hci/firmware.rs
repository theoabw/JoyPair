//! Hardware-agnostic USB Bluetooth firmware initialization for Windows WinUSB.
//!
//! - Generic / ROM-booting adapters (CSR8510, Barrot, etc.): no firmware upload needed.
//! - Warm-booted adapters: firmware is already resident in chip RAM from the OS boot;
//!   detected via `Read_Local_Version_Information` and skipped cleanly.
//! - Cold-booted Realtek (`0BDA:*`) adapters: locates the user's own already-installed
//!   OEM `RTBTCore` firmware inside Windows `DriverStore\FileRepository` (or
//!   `System32\drivers`) so JoyPair never needs to redistribute proprietary blobs.

use std::{
    fs,
    path::{Path, PathBuf},
};

#[cfg(not(target_os = "linux"))]
use super::{
    HciInbound,
    hci::{EVT_COMMAND_COMPLETE, OPCODE_READ_LOCAL_VERSION_INFO},
};
use super::{AdapterInfo, HciTransport};

#[cfg(not(target_os = "linux"))]
const REALTEK_VID: u16 = 0x0BDA;
#[cfg(not(target_os = "linux"))]
const OPCODE_RTL_DOWNLOAD: u16 = 0xFC20;
#[cfg(not(target_os = "linux"))]
const OPCODE_RTL_READ_ROM_VERSION: u16 = 0xFC6D;
const RTBTCORE_MAGIC: &[u8; 8] = b"Realtech";
const RTBTCORE_V2_MAGIC: &[u8; 8] = b"RTBTCore";
const RTL_SECTION_PATCH_IMAGE: u32 = 0x0000_0001;

/// Minimal Realtek product-ID mapping for locating the user's OEM firmware file
/// in Windows `DriverStore` and matching `lmp_subversion`.
/// Includes OEM-rebranded Realtek dongles (e.g. ASUS USB-BT500, TP-Link UB500).
#[cfg(not(target_os = "linux"))]
struct RealtekChipHint {
    vid: u16,
    pid: u16,
    default_lmp_subver: u16,
    fw_patterns: &'static [&'static str],
    config_patterns: &'static [&'static str],
}

#[cfg(not(target_os = "linux"))]
const REALTEK_CHIPS: &[RealtekChipHint] = &[
    RealtekChipHint {
        vid: REALTEK_VID,
        pid: 0xB850,
        default_lmp_subver: 0x8851,
        fw_patterns: &["rtl8851b_bt_fw", "rtl8851bu_fw", "rtl8851b_mp_chip"],
        config_patterns: &["rtl8851b_config", "rtl8851bu_config"],
    },
    RealtekChipHint {
        vid: REALTEK_VID,
        pid: 0xB851,
        default_lmp_subver: 0x8851,
        fw_patterns: &["rtl8851b_bt_fw", "rtl8851bu_fw", "rtl8851b_mp_chip"],
        config_patterns: &["rtl8851b_config", "rtl8851bu_config"],
    },
    RealtekChipHint {
        vid: REALTEK_VID,
        pid: 0x8771,
        default_lmp_subver: 0x8761,
        fw_patterns: &[
            "rtl8761b_fw",
            "rtl8761bu_fw",
            "rtl8761b_mp_chip",
            "rtl8761bu_mp_chip",
        ],
        config_patterns: &["rtl8761b_config", "rtl8761bu_config"],
    },
    // ASUS USB-BT500 (Realtek RTL8761B)
    RealtekChipHint {
        vid: 0x0B05,
        pid: 0x190E,
        default_lmp_subver: 0x8761,
        fw_patterns: &[
            "rtl8761b_fw",
            "rtl8761bu_fw",
            "rtl8761b_mp_chip",
            "rtl8761bu_mp_chip",
        ],
        config_patterns: &["rtl8761b_config", "rtl8761bu_config"],
    },
    // TP-Link UB500 (Realtek RTL8761B)
    RealtekChipHint {
        vid: 0x2357,
        pid: 0x0604,
        default_lmp_subver: 0x8761,
        fw_patterns: &[
            "rtl8761b_fw",
            "rtl8761bu_fw",
            "rtl8761b_mp_chip",
            "rtl8761bu_mp_chip",
        ],
        config_patterns: &["rtl8761b_config", "rtl8761bu_config"],
    },
    // Insignia NS-PA3BT5A2B22 (Realtek RTL8761BU, Best Buy vendor ID)
    RealtekChipHint {
        vid: 0x6655,
        pid: 0x8771,
        default_lmp_subver: 0x8761,
        fw_patterns: &[
            "rtl8761b_fw",
            "rtl8761bu_fw",
            "rtl8761b_mp_chip",
            "rtl8761bu_mp_chip",
        ],
        config_patterns: &["rtl8761b_config", "rtl8761bu_config"],
    },
    RealtekChipHint {
        vid: REALTEK_VID,
        pid: 0xB852,
        default_lmp_subver: 0x8852,
        fw_patterns: &["rtl8852b_bt_fw", "rtl8852bu_fw", "rtl8852b_mp_chip"],
        config_patterns: &["rtl8852b_config", "rtl8852bu_config"],
    },
    RealtekChipHint {
        vid: REALTEK_VID,
        pid: 0xC821,
        default_lmp_subver: 0x8821,
        fw_patterns: &["rtl8821c_fw", "rtl8821cu_fw", "rtl8821c_mp_chip"],
        config_patterns: &["rtl8821c_config", "rtl8821cu_config"],
    },
    // Realtek RTL8821CE combo card (Wi-Fi 10EC:C821 / BT 0BDA:C829)
    RealtekChipHint {
        vid: REALTEK_VID,
        pid: 0xC829,
        default_lmp_subver: 0x8821,
        fw_patterns: &["rtl8821c_fw", "rtl8821cu_fw", "rtl8821c_mp_chip"],
        config_patterns: &["rtl8821c_config", "rtl8821cu_config"],
    },
    RealtekChipHint {
        vid: REALTEK_VID,
        pid: 0xB00C,
        default_lmp_subver: 0x8822,
        fw_patterns: &["rtl8822c_fw", "rtl8822cu_fw", "rtl8822c_mp_chip"],
        config_patterns: &["rtl8822c_config", "rtl8822cu_config"],
    },
];

#[cfg(not(target_os = "linux"))]
fn find_realtek_chip(vid: u16, pid: u16) -> Option<&'static RealtekChipHint> {
    REALTEK_CHIPS
        .iter()
        .find(|c| c.vid == vid && c.pid == pid)
}

/// Ensure the Bluetooth controller has usable firmware before HCI host init.
/// Returns a human-readable status note for logging.
pub fn ensure_adapter_firmware(
    transport: &mut dyn HciTransport,
    info: &AdapterInfo,
    extra_search_dirs: &[PathBuf],
) -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        let _ = (transport, extra_search_dirs);
        Ok(format!(
            "Adapter {:04X}:{:04X}: Linux kernel btusb manages controller firmware.",
            info.vid, info.pid
        ))
    }

    #[cfg(not(target_os = "linux"))]
    {
        let chip = find_realtek_chip(info.vid, info.pid);
        if info.vid != REALTEK_VID && chip.is_none() {
            return Ok(format!(
                "Adapter {:04X}:{:04X}: using resident/ROM firmware (no upload required).",
                info.vid, info.pid
            ));
        }

        // Query LMP subversion first. If firmware is already loaded in RAM (warm boot),
        // the chip reports the patched LMP subversion rather than the ROM default.
        let lmp_subver = read_lmp_subversion(transport)?;
        if let Some(chip) = chip
            && lmp_subver != chip.default_lmp_subver
        {
            return Ok(format!(
                "Realtek {:04X}:{:04X}: firmware already loaded in RAM (lmp_subver=0x{lmp_subver:04X}).",
                info.vid, info.pid
            ));
        }

        let rom_ver = read_rtl_rom_version(transport).unwrap_or(0);
        let fw_patterns = chip.map(|c| c.fw_patterns).unwrap_or(&["rtl"]);
        let cfg_patterns = chip.map(|c| c.config_patterns).unwrap_or(&[]);

        let Some(fw_path) = find_local_firmware_patch(fw_patterns, extra_search_dirs) else {
            return Ok(format!(
                "Realtek {:04X}:{:04X}: using resident RAM/ROM firmware (lmp_subver=0x{lmp_subver:04X}).",
                info.vid, info.pid
            ));
        };
        let fw_bytes = fs::read(&fw_path)
            .map_err(|e| format!("Couldn't read Realtek firmware {}: {e}", fw_path.display()))?;
        let is_v1 = fw_bytes.len() >= 16 && &fw_bytes[0..8] == RTBTCORE_MAGIC;
        let is_v2 = fw_bytes.len() >= 20 && &fw_bytes[0..8] == RTBTCORE_V2_MAGIC;
        if !is_v1 && !is_v2 {
            // Never upload an unrecognized container (e.g., Windows PE `.dll`) via
            // 0xFC20 — sending non-patch bytes wedges Realtek silicon.
            return Ok(format!(
                "Realtek {:04X}:{:04X}: skipping unrecognized file {}; using resident RAM/ROM firmware (lmp_subver=0x{lmp_subver:04X}).",
                info.vid,
                info.pid,
                fw_path.display()
            ));
        }
        let cfg_bytes = find_local_firmware(cfg_patterns, extra_search_dirs)
            .and_then(|p| fs::read(p).ok())
            .unwrap_or_default();

        let payload = if is_v2 {
            extract_rtbtcore_v2_patch(&fw_bytes, rom_ver, &cfg_bytes)?
        } else {
            extract_rtbtcore_patch(&fw_bytes, rom_ver, &cfg_bytes)?
        };
        upload_rtl_patch(transport, &payload)?;
        Ok(format!(
            "Realtek {:04X}:{:04X}: uploaded {} bytes from {} (rom_ver={rom_ver}).",
            info.vid,
            info.pid,
            payload.len(),
            fw_path.display()
        ))
    }
}

#[cfg(not(target_os = "linux"))]
fn wait_cmd_complete(
    transport: &mut dyn HciTransport,
    expected_opcode: u16,
) -> Result<Vec<u8>, String> {
    for _ in 0..40 {
        if let Some(HciInbound::Event(evt)) = transport.poll_packet(100)?
            && evt.len() >= 6
            && evt[0] == EVT_COMMAND_COMPLETE
        {
            let opcode = u16::from_le_bytes([evt[3], evt[4]]);
            if opcode == expected_opcode {
                return Ok(evt[5..].to_vec());
            }
        }
    }
    Err(format!(
        "Timed out waiting for HCI CmdComplete 0x{expected_opcode:04X}"
    ))
}

#[cfg(not(target_os = "linux"))]
fn read_lmp_subversion(transport: &mut dyn HciTransport) -> Result<u16, String> {
    transport.send_cmd(OPCODE_READ_LOCAL_VERSION_INFO, &[])?;
    let ret = wait_cmd_complete(transport, OPCODE_READ_LOCAL_VERSION_INFO)?;
    if ret.len() < 9 || ret[0] != 0 {
        return Err("Read_Local_Version_Information failed.".into());
    }
    Ok(u16::from_le_bytes([ret[7], ret[8]]))
}

#[cfg(not(target_os = "linux"))]
fn read_rtl_rom_version(transport: &mut dyn HciTransport) -> Result<u8, String> {
    transport.send_cmd(OPCODE_RTL_READ_ROM_VERSION, &[])?;
    let ret = wait_cmd_complete(transport, OPCODE_RTL_READ_ROM_VERSION)?;
    if ret.len() < 2 || ret[0] != 0 {
        return Err("Realtek Read ROM Version failed.".into());
    }
    Ok(ret[1])
}

/// Parse an `RTBTCore` firmware image (`"Realtech"` magic) and extract the patch
/// body matching `rom_version + 1`, with optional Realtek config bytes appended.
pub fn extract_rtbtcore_patch(
    image: &[u8],
    rom_version: u8,
    config: &[u8],
) -> Result<Vec<u8>, String> {
    if image.len() < 16 || &image[0..8] != RTBTCORE_MAGIC {
        return Err("Not a valid Realtek EPatch ('Realtech') firmware image.".into());
    }
    let fw_version = &image[8..12];
    let num_patches = u16::from_le_bytes([image[12], image[13]]) as usize;
    let table_end = 14 + num_patches * 8;
    if image.len() < table_end {
        return Err("Truncated RTBTCore patch table.".into());
    }
    let target_chip_id = (rom_version as u16).saturating_add(1);
    let mut chosen: Option<(usize, usize)> = None;
    for i in 0..num_patches {
        let chip_id = u16::from_le_bytes([image[14 + i * 2], image[14 + i * 2 + 1]]);
        let len_off = 14 + num_patches * 2 + i * 2;
        let patch_len = u16::from_le_bytes([image[len_off], image[len_off + 1]]) as usize;
        let ptr_off = 14 + num_patches * 4 + i * 4;
        let patch_off = u32::from_le_bytes([
            image[ptr_off],
            image[ptr_off + 1],
            image[ptr_off + 2],
            image[ptr_off + 3],
        ]) as usize;
        if chip_id == target_chip_id || chosen.is_none() {
            chosen = Some((patch_off, patch_len));
            if chip_id == target_chip_id {
                break;
            }
        }
    }
    let Some((off, len)) = chosen else {
        return Err("No patch entries found in RTBTCore image.".into());
    };
    if off + len > image.len() || len < 4 {
        return Err("Invalid RTBTCore patch offset/length.".into());
    }
    let mut out = image[off..off + len].to_vec();
    // Realtek convention: replace last 4 bytes of patch with the 4-byte fw_version.
    let tail = out.len() - 4;
    out[tail..].copy_from_slice(fw_version);
    out.extend_from_slice(config);
    Ok(out)
}

/// Parse a Realtek v2 `"RTBTCore"` firmware container (used by RTL8851B / RTL8852B
/// in Windows `DriverStore`, matching Linux `btrtl.c`'s `rtlbt_parse_firmware_v2`)
/// and extract the patch image matching `rom_version + 1`.
pub fn extract_rtbtcore_v2_patch(
    image: &[u8],
    rom_version: u8,
    config: &[u8],
) -> Result<Vec<u8>, String> {
    if image.len() < 20 || &image[0..8] != RTBTCORE_V2_MAGIC {
        return Err("Not a valid Realtek v2 ('RTBTCore') firmware image.".into());
    }
    let num_sections = u32::from_le_bytes([image[16], image[17], image[18], image[19]]) as usize;
    let target_ic_cut = rom_version.saturating_add(1);

    let mut pos = 20usize;
    let mut chosen: Option<&[u8]> = None;

    for _ in 0..num_sections {
        if pos + 8 > image.len() {
            break;
        }
        let opcode = u32::from_le_bytes([
            image[pos],
            image[pos + 1],
            image[pos + 2],
            image[pos + 3],
        ]);
        let sec_len = u32::from_le_bytes([
            image[pos + 4],
            image[pos + 5],
            image[pos + 6],
            image[pos + 7],
        ]) as usize;
        pos += 8;
        if pos + sec_len > image.len() {
            break;
        }
        let sec = &image[pos..pos + sec_len];
        pos += sec_len;

        if opcode == RTL_SECTION_PATCH_IMAGE && sec.len() >= 4 {
            let num_images = u32::from_le_bytes([sec[0], sec[1], sec[2], sec[3]]) as usize;
            let mut ipos = 4usize;
            for _ in 0..num_images {
                if ipos + 8 > sec.len() {
                    break;
                }
                let ic_cut = sec[ipos];
                let img_len = u32::from_le_bytes([
                    sec[ipos + 4],
                    sec[ipos + 5],
                    sec[ipos + 6],
                    sec[ipos + 7],
                ]) as usize;
                ipos += 8;
                if ipos + img_len > sec.len() {
                    break;
                }
                let body = &sec[ipos..ipos + img_len];
                ipos += img_len;
                if ic_cut == target_ic_cut || chosen.is_none() {
                    chosen = Some(body);
                    if ic_cut == target_ic_cut {
                        break;
                    }
                }
            }
        }
    }

    let Some(patch) = chosen else {
        return Err("No patch image found in RTBTCore v2 firmware container.".into());
    };
    let mut out = patch.to_vec();
    out.extend_from_slice(config);
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
fn upload_rtl_patch(transport: &mut dyn HciTransport, payload: &[u8]) -> Result<(), String> {
    const CHUNK_MAX: usize = 252;
    let total_chunks = payload.len().div_ceil(CHUNK_MAX);
    let mut index: u8 = 0;

    for (i, chunk) in payload.chunks(CHUNK_MAX).enumerate() {
        let is_last = i + 1 == total_chunks;
        let wire_index = if is_last { index | 0x80 } else { index };
        let mut params = Vec::with_capacity(1 + chunk.len());
        params.push(wire_index);
        params.extend_from_slice(chunk);
        transport.send_cmd(OPCODE_RTL_DOWNLOAD, &params)?;
        let ret = wait_cmd_complete(transport, OPCODE_RTL_DOWNLOAD)?;
        if ret.is_empty() || ret[0] != 0 {
            return Err(format!(
                "Realtek firmware chunk {i}/{total_chunks} rejected (status=0x{:02X}).",
                ret.first().copied().unwrap_or(0xFF)
            ));
        }
        index = index.wrapping_add(1);
        if index >= 0x80 {
            index = 1;
        }
    }
    Ok(())
}

/// Search extra local dirs, `System32\drivers`, and Windows `DriverStore\FileRepository`
/// for a filename matching any of `patterns` (case-insensitive substring).
pub fn find_local_firmware(patterns: &[&str], extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    search_firmware_dirs(patterns, extra_dirs, false)
}

/// Like `find_local_firmware`, but also accepts Realtek Windows OEM `.dll` patch
/// containers (e.g. `rtl8761b_mp_chip_bt40_fw_asic_rom_patch_new.dll`) and
/// verifies the 8-byte `Realtech` / `RTBTCore` header so PE DLLs are never chosen.
pub fn find_local_firmware_patch(patterns: &[&str], extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    search_firmware_dirs(patterns, extra_dirs, true)
}

fn has_realtek_patch_magic(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 8];
    use std::io::Read;
    file.read_exact(&mut magic).is_ok()
        && (&magic == RTBTCORE_MAGIC || &magic == RTBTCORE_V2_MAGIC)
}

fn search_firmware_dirs(
    patterns: &[&str],
    extra_dirs: &[PathBuf],
    require_patch_magic: bool,
) -> Option<PathBuf> {
    if patterns.is_empty() {
        return None;
    }
    let mut dirs: Vec<PathBuf> = extra_dirs.to_vec();
    if let Some(sysroot) = std::env::var_os("SystemRoot") {
        let root = PathBuf::from(sysroot);
        dirs.push(root.join("System32").join("drivers"));
        dirs.push(root.join("System32").join("DriverStore").join("FileRepository"));
    }
    for dir in dirs {
        if let Some(found) = search_dir_for_pattern(&dir, patterns, 2, require_patch_magic) {
            return Some(found);
        }
    }
    None
}

fn search_dir_for_pattern(
    dir: &Path,
    patterns: &[&str],
    depth: usize,
    require_patch_magic: bool,
) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let valid_ext = name.ends_with(".bin")
                || name.ends_with(".dat")
                || (require_patch_magic && name.ends_with(".dll"));
            if valid_ext
                && patterns.iter().any(|p| name.contains(&p.to_ascii_lowercase()))
                && (!require_patch_magic || has_realtek_patch_magic(&path))
            {
                return Some(path);
            }
        } else if depth > 0 && path.is_dir() {
            // Only recurse into Bluetooth/Realtek DriverStore packages to stay fast.
            let dir_name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if (depth > 1
                || dir_name.contains("rtk")
                || dir_name.contains("bth")
                || dir_name.contains("bt"))
                && let Some(found) =
                    search_dir_for_pattern(&path, patterns, depth - 1, require_patch_magic)
            {
                return Some(found);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rtbtcore_container_and_appends_config() {
        let mut img = Vec::new();
        img.extend_from_slice(RTBTCORE_MAGIC);
        img.extend_from_slice(&[0x11, 0x22, 0x33, 0x44]); // fw_version
        img.extend_from_slice(&1u16.to_le_bytes()); // num_patches = 1
        img.extend_from_slice(&2u16.to_le_bytes()); // chip_id = 2 (rom_ver 1 + 1)
        img.extend_from_slice(&8u16.to_le_bytes()); // patch_len = 8
        img.extend_from_slice(&22u32.to_le_bytes()); // patch_off = 22
        img.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD, 0x00, 0x00, 0x00, 0x00]);

        let out = extract_rtbtcore_patch(&img, 1, &[0x55, 0xAB, 0x23, 0x87]).unwrap();
        assert_eq!(
            out,
            vec![0xAA, 0xBB, 0xCC, 0xDD, 0x11, 0x22, 0x33, 0x44, 0x55, 0xAB, 0x23, 0x87]
        );
    }

    #[test]
    fn parses_rtbtcore_v2_container_and_rejects_pe_dll() {
        let patch_body = [0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02];
        let mut sec = Vec::new();
        sec.extend_from_slice(&1u32.to_le_bytes()); // num_images = 1
        sec.extend_from_slice(&[0x01, 0x0F, 0x00, 0x00]); // ic_cut=1 (rom_ver 0 + 1)
        sec.extend_from_slice(&(patch_body.len() as u32).to_le_bytes());
        sec.extend_from_slice(&patch_body);

        let mut img = Vec::new();
        img.extend_from_slice(RTBTCORE_V2_MAGIC);
        img.extend_from_slice(&[0xB4, 0xD7, 0x34, 0x01, 0x5D, 0x4E, 0x02, 0x00]);
        img.extend_from_slice(&1u32.to_le_bytes()); // num_sections = 1
        img.extend_from_slice(&RTL_SECTION_PATCH_IMAGE.to_le_bytes());
        img.extend_from_slice(&(sec.len() as u32).to_le_bytes());
        img.extend_from_slice(&sec);

        let out = extract_rtbtcore_v2_patch(&img, 0, &[0x55, 0xAB]).unwrap();
        assert_eq!(out, vec![0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x55, 0xAB]);

        // Never treat a Windows PE `.dll` ("MZ...") as a valid firmware image.
        let fake_dll = b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\x00\x00\xff\xff\x00\x00";
        assert!(extract_rtbtcore_patch(fake_dll, 0, &[]).is_err());
        assert!(extract_rtbtcore_v2_patch(fake_dll, 0, &[]).is_err());
    }

    #[test]
    fn find_local_firmware_patch_accepts_realtek_dll_patch_and_skips_pe_dll() {
        let dir = std::env::temp_dir().join(format!(
            "joypair-fw-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let pe_dll = dir.join("rtl8761b_mp_chip_fake.dll");
        fs::write(&pe_dll, b"MZ\x90\x00\x03\x00\x00\x00").unwrap();
        assert_eq!(
            search_dir_for_pattern(&dir, &["rtl8761b_mp_chip"], 0, true),
            None
        );

        let realtek_dll = dir.join("rtl8761b_mp_chip_bt40_fw_asic_rom_patch_new.dll");
        fs::write(&realtek_dll, b"Realtech\x01\x02\x03\x04\x00\x00\x00\x00").unwrap();
        assert_eq!(
            search_dir_for_pattern(&dir, &["rtl8761b_mp_chip"], 0, true),
            Some(realtek_dll)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn resolves_rtl8821ce_c829_and_matches_8821c_firmware_only() {
        let chip = find_realtek_chip(REALTEK_VID, 0xC829)
            .expect("0BDA:C829 (RTL8821CE) should be in REALTEK_CHIPS");
        assert_eq!(chip.default_lmp_subver, 0x8821);

        let dir = std::env::temp_dir().join(format!(
            "joypair-c829-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        // DriverStore packages commonly bundle both RTL8822C and RTL8821C patches.
        let wrong_chip = dir.join("rtl8822c_mp_chip_new.dat");
        fs::write(&wrong_chip, b"Realtech\x01\x02\x03\x04\x00\x00\x00\x00").unwrap();
        assert_eq!(search_dir_for_pattern(&dir, chip.fw_patterns, 0, true), None);

        let right_chip = dir.join("rtl8821c_mp_chip_new.dat");
        fs::write(&right_chip, b"Realtech\x01\x02\x03\x04\x00\x00\x00\x00").unwrap();
        assert_eq!(
            search_dir_for_pattern(&dir, chip.fw_patterns, 0, true),
            Some(right_chip)
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
