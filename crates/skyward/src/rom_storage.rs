//! Storage policy and verification helpers for manually selected Recovery ROMs.
//!
//! The path is selected once when a download starts. While `/data` is locked,
//! the Recovery run filesystem is used only if its real free-space report can
//! hold the whole archive plus a safety reserve. It is not assumed to be a
//! multi-gigabyte disk: on RAM-backed builds this check should reject a ROM
//! that does not fit. Once shared storage is open, the stock updater's
//! `downloaded_rom` directory is used.

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub const RUN_DOWNLOADS: &str = "/skyward/run/rom-download";
pub const STORAGE_DOWNLOADS: &str = "/sdcard/downloaded_rom";
const CHUNK: usize = 1024 * 1024;
const RESERVE: u64 = 256 * 1024 * 1024;

/// The destination is chosen once when a download begins. A later data unlock
/// does not silently move an in-flight or resumable partial download.
pub fn destination(storage_open: bool, filename: &str) -> Result<PathBuf> {
    validate_filename(filename)?;
    let dir = if storage_open { STORAGE_DOWNLOADS } else { RUN_DOWNLOADS };
    Ok(Path::new(dir).join(filename))
}

/// Create the destination directory and check live filesystem capacity.
pub fn prepare(path: &Path, expected: u64) -> Result<()> {
    let dir = path.parent().context("ROM destination has no parent folder")?;
    fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
    let room = skyward_block::mount::space(dir).with_context(|| format!("check free space on {}", dir.display()))?;
    let needed = expected.saturating_add(RESERVE);
    ensure!(room.available >= needed,
        "not enough free space in {}: need {} bytes including safety reserve, have {} bytes",
        dir.display(), needed, room.available);
    Ok(())
}

/// Download a catalogue item with resumable partial files. XiaomiROM does not
/// provide a trusted digest, so the transfer layer only enforces HTTP length;
/// the local SHA-256 is recorded separately and MUST NOT be mistaken for a
/// publisher checksum. Installation must use `signed: true` in installer
/// options, independently of the user's general signature preference.
pub fn fetch(
    agent: &ureq::Agent,
    filename: &str,
    url: &str,
    storage_open: bool,
    stop: &AtomicBool,
    progress: &mut dyn FnMut(skyward_net::download::Progress),
) -> Result<(PathBuf, String)> {
    skyward_net::xiaomirom::ensure_xiaomi_download_url(url)?;
    let path = destination(storage_open, filename)?;
    let length = skyward_net::download::length(agent, url)?;
    prepare(&path, length)?;
    skyward_net::download::fetch(
        agent, url, &path, &skyward_net::download::Sum::LocalSha256, stop, progress,
    ).context("download Xiaomi Recovery ROM")?;
    if let Err(e) = validate_zip(&path) {
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    let digest = sha256(&path)?;
    write_digest(&path, &digest)?;
    Ok((path, digest))
}

/// Open the ZIP central directory and require a Recovery-update marker. This
/// catches truncated/non-ZIP downloads before the installer is offered. The
/// installer's signature check remains the authenticity boundary.
pub fn validate_zip(path: &Path) -> Result<()> {
    let file = File::open(path).with_context(|| format!("open {} as a ZIP", path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("the downloaded ROM is not a valid ZIP archive")?;
    ensure!(!archive.is_empty(), "the downloaded ROM ZIP is empty");
    ensure!(archive.len() <= 100_000, "the ROM ZIP contains an unreasonable number of entries");
    let mut has_update_metadata = false;
    for i in 0..archive.len() {
        let entry = archive.by_index(i).context("read ROM ZIP directory")?;
        let name = entry.name().to_ascii_lowercase();
        if name == "meta-inf/com/android/metadata"
            || name == "meta-inf/com/google/android/update-binary"
            || name == "meta-inf/com/android/update-binary"
            || name == "payload.bin"
        {
            has_update_metadata = true;
        }
    }
    ensure!(has_update_metadata, "the ZIP does not look like an Android Recovery update package");
    Ok(())
}

/// Compute a local SHA-256 after the transfer. This is an audit fingerprint,
/// not a trusted checksum supplied by Xiaomi.
pub fn sha256(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("open {} for SHA-256", path.display()))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; CHUNK];
    loop {
        let n = file.read(&mut buf).with_context(|| format!("read {} for SHA-256", path.display()))?;
        if n == 0 { break; }
        hash.update(&buf[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}

/// Persist the locally calculated digest next to the ROM for diagnostics.
pub fn write_digest(path: &Path, digest: &str) -> Result<()> {
    ensure!(digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()), "invalid SHA-256 digest");
    let sidecar = path.with_extension("zip.sha256");
    let mut file = File::create(&sidecar).with_context(|| format!("create {}", sidecar.display()))?;
    writeln!(file, "{digest}  {}", path.file_name().unwrap_or_default().to_string_lossy())
        .with_context(|| format!("write {}", sidecar.display()))?;
    file.sync_all().with_context(|| format!("sync {}", sidecar.display()))
}

fn validate_filename(filename: &str) -> Result<()> {
    let name = Path::new(filename).file_name().and_then(|n| n.to_str()).unwrap_or("");
    ensure!(name == filename && !name.is_empty(), "ROM filename must not contain a path");
    skyward_net::xiaomirom::ensure_shennong_recovery(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_data_uses_recovery_run_and_open_data_uses_shared_rom_folder() {
        let name = "shennong-ota_full-OS3.0.310.0.WNBCNXM-user-16.0-0123456789.zip";
        assert_eq!(destination(false, name).unwrap(), Path::new(RUN_DOWNLOADS).join(name));
        assert_eq!(destination(true, name).unwrap(), Path::new(STORAGE_DOWNLOADS).join(name));
    }

    #[test]
    fn legacy_stable_recovery_names_are_supported_but_satellite_is_not() {
        assert!(destination(true, "miui_SHENNONG_OS1.0.41.0.UNBCNXM_23c053d64b_14.0.zip").is_ok());
        assert!(destination(true, "miui_SHENNONGT_OS1.0.5.0.UNDCNXM.zip").is_err());
    }

    #[test]
    fn filenames_cannot_escape_the_rom_folder_or_select_another_device() {
        assert!(destination(false, "../shennong-ota_full-rom.zip").is_err());
        assert!(destination(false, "ishtar-ota_full-rom.zip").is_err());
        assert!(destination(false, "shennong_images.tgz").is_err());
    }
}
