//! Background updates for the official Windows portable ZIP.

use std::{
    env,
    error::Error,
    fs::{self, File},
    io::{self, Cursor, Read},
    path::Path,
    process::{self, Command},
    time::Duration,
};

use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use windows::Win32::{
    Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
};

const REPO_URL: &str = "https://github.com/theoabw/JoyPair";
const LATEST_URL: &str = "https://api.github.com/repos/theoabw/JoyPair/releases/latest";
const APP: &str = "joypair.exe";
const CLI: &str = "joypair-cli.exe";
const HELPER: &str = "apply-update.exe";
const STAGE_PREFIX: &str = ".joypair-update-";
const STAGE_SUFFIX_LEN: usize = 6;
const APPLY_ARG: &str = "--joypair-apply-update";
const CLEANUP_ARG: &str = "--joypair-update-cleanup";
pub const RELAUNCH_ARG: &str = "--joypair-update-relaunch";
const MAX_METADATA: u64 = 1024 * 1024;
const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;
const MAX_BINARY: u64 = 128 * 1024 * 1024;

type UpdateResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}

impl Release {
    fn update_for(&self, current: &Version) -> UpdateResult<Option<(Version, &Asset)>> {
        if self.draft || self.prerelease {
            return Ok(None);
        }
        let version = Version::parse(
            self.tag_name
                .strip_prefix('v')
                .ok_or("Invalid release tag")?,
        )?;
        if !version.pre.is_empty() || version.cmp_precedence(current).is_le() {
            return Ok(None);
        }
        let name = format!("JoyPair-{}-windows-x64.zip", self.tag_name);
        let asset = self
            .assets
            .iter()
            .find(|asset| asset.name == name)
            .ok_or("The latest release has no Windows x64 ZIP")?;
        Ok(Some((version, asset)))
    }
}

pub(crate) struct StagedUpdate {
    pub version: Version,
    stage: TempDir,
}

impl StagedUpdate {
    pub fn restart(self) -> UpdateResult<()> {
        Command::new(self.stage.path().join(HELPER))
            .arg(APPLY_ARG)
            .arg(process::id().to_string())
            .spawn()?;
        // The helper now owns the staging directory.
        let _ = self.stage.keep();
        Ok(())
    }
}

pub(crate) fn enabled() -> bool {
    option_env!("JOYPAIR_RELEASE_BUILD") == Some("1")
        && cfg!(target_arch = "x86_64")
        && env::current_exe().is_ok_and(|exe| {
            exe.file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(APP))
        })
}

pub(crate) fn check_and_stage() -> UpdateResult<Option<StagedUpdate>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(90)))
        .user_agent(concat!("JoyPair/", env!("CARGO_PKG_VERSION")))
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into();
    let json = agent
        .get(LATEST_URL)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()?
        .body_mut()
        .with_config()
        .limit(MAX_METADATA)
        .read_to_vec()?;
    let release: Release = serde_json::from_slice(&json)?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let Some((version, asset)) = release.update_for(&current)? else {
        return Ok(None);
    };

    let digest = asset
        .digest
        .as_deref()
        .and_then(|value| value.strip_prefix("sha256:"))
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or("GitHub did not provide a SHA-256 digest for this release")?;
    if asset.size == 0 || asset.size > MAX_ARCHIVE {
        return Err("The release ZIP has an invalid size".into());
    }
    let exe = env::current_exe()?;
    let install = exe.parent().ok_or("Couldn't locate the JoyPair folder")?;
    let url = format!(
        "{REPO_URL}/releases/download/{}/{}",
        release.tag_name, asset.name
    );
    let archive = agent
        .get(&url)
        .call()?
        .body_mut()
        .with_config()
        .limit(MAX_ARCHIVE)
        .read_to_vec()?;
    verify_archive(&archive, asset.size, digest)?;

    let stage = tempfile::Builder::new()
        .prefix(STAGE_PREFIX)
        .rand_bytes(STAGE_SUFFIX_LEN)
        .tempdir_in(install)
        .map_err(|error| format!("Couldn't write to the JoyPair folder: {error}"))?;
    stage_binaries(&archive, stage.path())?;
    fs::copy(exe, stage.path().join(HELPER))?;
    Ok(Some(StagedUpdate { version, stage }))
}

fn verify_archive(archive: &[u8], size: u64, digest: &str) -> UpdateResult<()> {
    if archive.len() as u64 != size
        || !format!("{:x}", Sha256::digest(archive)).eq_ignore_ascii_case(digest)
    {
        return Err("The downloaded ZIP does not match the GitHub release digest".into());
    }
    Ok(())
}

fn stage_binaries(archive: &[u8], stage: &Path) -> UpdateResult<()> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive))?;
    // Open only the two exact entries and choose the output paths ourselves.
    for name in [APP, CLI] {
        let entry = zip.by_name(name)?;
        let size = entry.size();
        if !entry.is_file() || size == 0 || size > MAX_BINARY {
            return Err(format!("Invalid {name} in the release ZIP").into());
        }
        let mut output = File::create_new(stage.join(name))?;
        if io::copy(&mut entry.take(size + 1), &mut output)? != size {
            return Err(format!("Incomplete {name} in the release ZIP").into());
        }
        output.sync_all()?;
    }
    Ok(())
}

/// This runs before the GUI and its workers start. Only a staged helper can
/// enter apply mode, and its own location determines the two target paths.
pub fn handle_helper<T>(acquire_instance: impl FnOnce() -> Option<T>) -> Option<i32> {
    let mut args = env::args_os().skip(1);
    if args.next()?.to_str()? != APPLY_ARG {
        return None;
    }
    let exe = env::current_exe().ok()?;
    let stage = exe.parent()?;
    if exe.file_name()?.to_str()? != HELPER || !is_stage_name(stage.file_name()?.to_str()?) {
        return Some(1);
    }
    let install = stage.parent()?;
    let app = install.join(APP);

    let mut preserve_backups = false;
    let result = (|| {
        let parent = args
            .next()
            .and_then(|arg| arg.to_str()?.parse().ok())
            .ok_or("Missing JoyPair process ID")?;
        wait_for_exit(parent)?;
        let instance = acquire_instance().ok_or("JoyPair is still running")?;
        // Keep the mutex during replacement. The restarted app waits for it.
        let result = install_binaries(stage, install, &mut preserve_backups, || {
            launch(&app, stage, true)
        });
        drop(instance);
        result
    })();

    if let Err(error) = result {
        unsafe {
            let _ = MessageBoxW(
                None,
                &windows::core::HSTRING::from(format!(
                    "JoyPair couldn't install the update.\n\n{error}"
                )),
                windows::core::w!("JoyPair update"),
                MB_OK | MB_ICONERROR,
            );
        }
        let _ = launch(&app, stage, !preserve_backups);
        return Some(1);
    }
    Some(0)
}

fn wait_for_exit(pid: u32) -> UpdateResult<()> {
    unsafe {
        let handle = match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(handle) => handle,
            Err(error) if error.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let status = WaitForSingleObject(handle, 30_000);
        let _ = CloseHandle(handle);
        if status != WAIT_OBJECT_0 {
            return Err("JoyPair did not shut down in time".into());
        }
    }
    Ok(())
}

fn launch(app: &Path, stage: &Path, cleanup: bool) -> io::Result<()> {
    let mut cmd = Command::new(app);
    cmd.arg(RELAUNCH_ARG);
    if cleanup {
        cmd.arg(CLEANUP_ARG)
            .arg(stage.file_name().expect("staging directory has a name"));
    }
    cmd.spawn()?;
    Ok(())
}

fn install_binaries(
    stage: &Path,
    install: &Path,
    preserve_backups: &mut bool,
    relaunch: impl FnOnce() -> io::Result<()>,
) -> UpdateResult<()> {
    let app = install.join(APP);
    let cli = install.join(CLI);
    let app_backup = stage.join("previous-app.exe");
    let cli_backup = stage.join("previous-cli.exe");
    fs::copy(&app, &app_backup)?;
    let has_cli = cli.try_exists()?;
    if has_cli {
        fs::copy(&cli, &cli_backup)?;
        fs::rename(stage.join(CLI), &cli)?;
    }

    // Leave the original GUI in place until the CLI is ready. Each rename
    // replaces one existing file on the same volume.
    let result = match fs::rename(stage.join(APP), &app) {
        Err(error) => Err((error, Ok(()))),
        Ok(()) => relaunch().map_err(|error| (error, fs::rename(&app_backup, &app))),
    };
    if let Err((error, app_restore)) = result {
        let cli_restore = if has_cli {
            fs::rename(cli_backup, cli)
        } else {
            Ok(())
        };
        if let Err(restore_error) = app_restore.and(cli_restore) {
            // Keep any intact backups available for recovery.
            *preserve_backups = true;
            return Err(format!(
                "{error}\nCouldn't restore a previous executable: {restore_error}\n{}",
                stage.display()
            )
            .into());
        }
        return Err(error.into());
    }
    Ok(())
}

fn is_stage_name(name: &str) -> bool {
    name.strip_prefix(STAGE_PREFIX).is_some_and(|suffix| {
        suffix.len() == STAGE_SUFFIX_LEN && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

pub fn cleanup_after_restart() {
    let mut args = env::args_os();
    if !args.any(|arg| arg == CLEANUP_ARG) {
        return;
    }
    let Some(name) = args
        .next()
        .filter(|name| name.to_str().is_some_and(is_stage_name))
    else {
        return;
    };
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let Some(install) = exe.parent() else {
        return;
    };
    let stage = install.join(name);
    // The restarted process may reach here just before the helper exits.
    // Confirm and remove the helper first, then clean only the known files.
    let helper = stage.join(HELPER);
    for _ in 0..20 {
        match fs::remove_file(&helper) {
            Ok(()) => {
                for name in [APP, CLI, "previous-app.exe", "previous-cli.exe"] {
                    let _ = fs::remove_file(stage.join(name));
                }
                let _ = fs::remove_dir(&stage);
                return;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Write, os::windows::fs::OpenOptionsExt};

    use super::*;

    #[test]
    fn selects_only_newer_stable_windows_releases() {
        let current = Version::parse("0.9.0").unwrap();
        let mut release = Release {
            tag_name: "v0.10.0".into(),
            draft: false,
            prerelease: false,
            assets: vec![Asset {
                name: "JoyPair-v0.10.0-windows-x64.zip".into(),
                size: 12,
                digest: None,
            }],
        };
        assert_eq!(
            release.update_for(&current).unwrap().unwrap().0.to_string(),
            "0.10.0"
        );
        assert!(
            release
                .update_for(&Version::new(0, 10, 0))
                .unwrap()
                .is_none()
        );
        assert!(
            release
                .update_for(&Version::new(0, 11, 0))
                .unwrap()
                .is_none()
        );
        release.prerelease = true;
        assert!(release.update_for(&current).unwrap().is_none());
        release.prerelease = false;
        release.tag_name = "v0.11.0-rc.1".into();
        assert!(release.update_for(&current).unwrap().is_none());
        release.tag_name = "v0.11.0".into();
        assert!(release.update_for(&current).is_err());
    }

    #[test]
    fn verifies_the_archive_and_only_extracts_the_expected_files() {
        let stage = tempfile::tempdir().unwrap();
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in [APP, CLI, "../other.exe"] {
            zip.start_file(
                name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
            zip.write_all(name.as_bytes()).unwrap();
        }
        let mut archive = zip.finish().unwrap().into_inner();
        let digest = format!("{:x}", Sha256::digest(&archive));
        verify_archive(&archive, archive.len() as u64, &digest).unwrap();
        stage_binaries(&archive, stage.path()).unwrap();
        assert_eq!(fs::read(stage.path().join(APP)).unwrap(), APP.as_bytes());
        assert_eq!(fs::read(stage.path().join(CLI)).unwrap(), CLI.as_bytes());
        assert_eq!(stage.path().read_dir().unwrap().count(), 2);
        archive[0] ^= 1;
        assert!(verify_archive(&archive, archive.len() as u64, &digest).is_err());
    }

    #[test]
    fn installs_both_executables_and_keeps_other_files() {
        let (install, stage) = test_install();
        let mut preserve = false;
        install_binaries(stage.path(), install.path(), &mut preserve, || Ok(())).unwrap();
        assert_eq!(fs::read(install.path().join(APP)).unwrap(), b"new app");
        assert_eq!(fs::read(install.path().join(CLI)).unwrap(), b"new cli");
        assert_eq!(
            fs::read(install.path().join("config.ini")).unwrap(),
            b"settings"
        );
    }

    #[test]
    fn failure_to_launch_restores_both_executables() {
        let (install, stage) = test_install();
        let mut preserve = false;
        assert!(
            install_binaries(stage.path(), install.path(), &mut preserve, || {
                Err(io::Error::other("could not launch"))
            })
            .is_err()
        );
        assert!(!preserve);
        assert_original_binaries(install.path());
    }

    #[test]
    fn locked_gui_leaves_the_previous_install_intact() {
        let (install, stage) = test_install();
        // Allow backup reads but deny FILE_SHARE_DELETE, as Windows can do
        // while another process has the executable open.
        let _lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(install.path().join(APP))
            .unwrap();
        let mut preserve = false;
        assert!(
            install_binaries(stage.path(), install.path(), &mut preserve, || {
                panic!("must not relaunch after a failed replacement")
            })
            .is_err()
        );
        assert!(!preserve);
        assert_original_binaries(install.path());
    }

    fn test_install() -> (TempDir, TempDir) {
        let install = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir_in(install.path()).unwrap();
        fs::write(install.path().join(APP), b"old app").unwrap();
        fs::write(install.path().join(CLI), b"old cli").unwrap();
        fs::write(install.path().join("config.ini"), b"settings").unwrap();
        fs::write(stage.path().join(APP), b"new app").unwrap();
        fs::write(stage.path().join(CLI), b"new cli").unwrap();
        (install, stage)
    }

    fn assert_original_binaries(install: &Path) {
        assert_eq!(fs::read(install.join(APP)).unwrap(), b"old app");
        assert_eq!(fs::read(install.join(CLI)).unwrap(), b"old cli");
    }
}
