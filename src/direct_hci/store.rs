//! Persistent per-adapter link-key and paired controller store.
//!
//! Link keys are encrypted at rest with Windows DPAPI (`CryptProtectData`) on
//! Windows and stored with `0600` permissions on Linux. Keys are never printed
//! or logged.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use super::{BdAddr, LinkKey};
use crate::{config::data_dir, input::ControllerKind};

const FILE_MAGIC: &[u8; 8] = b"JPKEYS01";
const RECORD_LEN: usize = 6 + 16 + 1 + 1; // bd_addr(6) + key(16) + key_type(1) + kind(1)

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredController {
    pub addr: BdAddr,
    pub link_key: LinkKey,
    pub key_type: u8,
    pub kind: Option<ControllerKind>,
}

#[derive(Clone, Debug, Default)]
pub struct KeyStore {
    path: Option<PathBuf>,
    entries: BTreeMap<BdAddr, StoredController>,
}

impl KeyStore {
    pub fn in_memory() -> Self {
        Self::default()
    }

    pub fn path_for_adapter(local_addr: BdAddr) -> PathBuf {
        data_dir()
            .join("direct-hci")
            .join(format!("keys_{}.bin", local_addr.filename_token()))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn adapter_store_paths() -> Result<Vec<PathBuf>, String> {
        let directory = data_dir().join("direct-hci");
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("Couldn't read {}: {error}", directory.display())),
        };
        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            if !entry.file_type().map_err(|error| error.to_string())?.is_file() {
                continue;
            }
            if entry.file_name().to_str().is_some_and(|name| {
                name.strip_prefix("keys_")
                    .and_then(|name| name.strip_suffix(".bin"))
                    .and_then(BdAddr::parse)
                    .is_some()
            }) {
                paths.push(entry.path());
            }
        }
        Ok(paths)
    }

    pub fn load_for_adapter(local_addr: BdAddr) -> Result<Self, String> {
        let path = Self::path_for_adapter(local_addr);
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Result<Self, String> {
        let mut store = Self {
            path: Some(path.to_path_buf()),
            entries: BTreeMap::new(),
        };
        if !path.exists() {
            return Ok(store);
        }
        let raw = fs::read(path)
            .map_err(|e| format!("Couldn't read Direct HCI key store {}: {e}", path.display()))?;
        let plain = unprotect_bytes(&raw)?;
        store.entries = decode_records(&plain)?;
        Ok(store)
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Couldn't create key store folder: {e}"))?;
        }
        let plain = encode_records(&self.entries);
        let protected = protect_bytes(&plain)?;
        fs::write(path, &protected)
            .map_err(|e| format!("Couldn't write Direct HCI key store: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn get(&self, addr: BdAddr) -> Option<&StoredController> {
        self.entries.get(&addr)
    }

    pub fn contains(&self, addr: BdAddr) -> bool {
        self.entries.contains_key(&addr)
    }

    pub fn all(&self) -> impl Iterator<Item = &StoredController> {
        self.entries.values()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn upsert(
        &mut self,
        addr: BdAddr,
        link_key: LinkKey,
        key_type: u8,
        kind: Option<ControllerKind>,
    ) -> Result<(), String> {
        let existing_kind = self.entries.get(&addr).and_then(|e| e.kind);
        self.entries.insert(
            addr,
            StoredController {
                addr,
                link_key,
                key_type,
                kind: kind.or(existing_kind),
            },
        );
        self.save()
    }

    pub fn set_kind(&mut self, addr: BdAddr, kind: ControllerKind) -> Result<(), String> {
        if let Some(entry) = self.entries.get_mut(&addr)
            && entry.kind != Some(kind)
        {
            entry.kind = Some(kind);
            self.save()?;
        }
        Ok(())
    }

    pub fn remove(&mut self, addr: BdAddr) -> Result<bool, String> {
        let Some(entry) = self.entries.remove(&addr) else {
            return Ok(false);
        };
        if let Err(error) = self.save() {
            self.entries.insert(addr, entry);
            return Err(error);
        }
        Ok(true)
    }
}

fn encode_kind(kind: Option<ControllerKind>) -> u8 {
    match kind {
        None => 0,
        Some(ControllerKind::JoyConLeft) => 1,
        Some(ControllerKind::JoyConRight) => 2,
        Some(ControllerKind::ProController) => 3,
    }
}

fn decode_kind(code: u8) -> Option<ControllerKind> {
    match code {
        1 => Some(ControllerKind::JoyConLeft),
        2 => Some(ControllerKind::JoyConRight),
        3 => Some(ControllerKind::ProController),
        _ => None,
    }
}

fn encode_records(entries: &BTreeMap<BdAddr, StoredController>) -> Vec<u8> {
    let mut out = Vec::with_capacity(FILE_MAGIC.len() + 2 + entries.len() * RECORD_LEN);
    out.extend_from_slice(FILE_MAGIC);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for entry in entries.values() {
        out.extend_from_slice(&entry.addr.0);
        out.extend_from_slice(&entry.link_key.0);
        out.push(entry.key_type);
        out.push(encode_kind(entry.kind));
    }
    out
}

fn decode_records(plain: &[u8]) -> Result<BTreeMap<BdAddr, StoredController>, String> {
    if plain.len() < FILE_MAGIC.len() + 2 || &plain[..8] != FILE_MAGIC {
        return Err("Corrupt Direct HCI key store header.".into());
    }
    let count = u16::from_le_bytes([plain[8], plain[9]]) as usize;
    let expected = 10 + count * RECORD_LEN;
    if plain.len() < expected {
        return Err("Truncated Direct HCI key store.".into());
    }
    let mut entries = BTreeMap::new();
    for i in 0..count {
        let off = 10 + i * RECORD_LEN;
        let mut addr = [0u8; 6];
        addr.copy_from_slice(&plain[off..off + 6]);
        let mut key = [0u8; 16];
        key.copy_from_slice(&plain[off + 6..off + 22]);
        let key_type = plain[off + 22];
        let kind = decode_kind(plain[off + 23]);
        let bd = BdAddr(addr);
        entries.insert(
            bd,
            StoredController {
                addr: bd,
                link_key: LinkKey(key),
                key_type,
                kind,
            },
        );
    }
    Ok(entries)
}

#[cfg(windows)]
fn protect_bytes(plain: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData},
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            windows::core::PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("DPAPI CryptProtectData failed: {e}"))?;
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let result = slice.to_vec();
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(
            output.pbData as *mut _,
        )));
        Ok(result)
    }
}

#[cfg(windows)]
fn unprotect_bytes(protected: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: protected.len() as u32,
        pbData: protected.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("DPAPI CryptUnprotectData failed: {e}"))?;
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let result = slice.to_vec();
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(
            output.pbData as *mut _,
        )));
        Ok(result)
    }
}

#[cfg(not(windows))]
fn protect_bytes(plain: &[u8]) -> Result<Vec<u8>, String> {
    Ok(plain.to_vec())
}

#[cfg(not(windows))]
fn unprotect_bytes(protected: &[u8]) -> Result<Vec<u8>, String> {
    Ok(protected.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_store_round_trips_on_disk() {
        let path = std::env::temp_dir().join(format!(
            "joypair-keys-test-{}-{}.bin",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut store = KeyStore::load_from(&path).unwrap();
        assert!(store.is_empty());

        let left = BdAddr::parse("02:AA:BB:CC:DD:01").unwrap();
        let key = LinkKey([0x11; 16]);
        store
            .upsert(left, key, 0x04, Some(ControllerKind::JoyConLeft))
            .unwrap();

        let reloaded = KeyStore::load_from(&path).unwrap();
        let entry = reloaded.get(left).unwrap();
        assert_eq!(entry.link_key, key);
        assert_eq!(entry.key_type, 0x04);
        assert_eq!(entry.kind, Some(ControllerKind::JoyConLeft));

        let right = BdAddr::parse("02:AA:BB:CC:DD:02").unwrap();
        store
            .upsert(right, LinkKey([0x22; 16]), 0x04, Some(ControllerKind::JoyConRight))
            .unwrap();
        assert!(store.remove(left).unwrap());
        assert!(!store.remove(left).unwrap());
        let reloaded = KeyStore::load_from(&path).unwrap();
        assert!(!reloaded.contains(left));
        assert!(reloaded.contains(right));

        let _ = fs::remove_file(&path);
    }
}
