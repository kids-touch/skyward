//! The independent online Recovery ROM catalogue and its download state.

use super::*;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OnlineRomDownload {
    pub done: u64,
    pub total: u64,
    pub stopping: bool,
    pub outcome: Option<Result<(), String>>,
}

impl App {
    pub fn online_roms_checked(&mut self, rows: Result<(Vec<skyward_net::rom_catalog::RecoveryRom>, Vec<String>), String>) {
        self.state.online_rom_checking = false;
        match rows {
            Ok((rows, errors)) => {
                self.state.online_roms = rows;
                self.state.online_rom_errors = errors;
                self.state.online_rom_selected = self.state.online_roms.iter().position(|r| r.url.is_some());
            }
            Err(why) => self.state.online_rom_errors = vec![why],
        }
        self.refresh();
    }

    pub fn online_rom_progress(&mut self, done: u64, total: u64) {
        if let Some(job) = self.state.online_rom_download.as_mut() {
            job.done = done;
            job.total = total;
        }
        if self.screen() == Screen::OnlineRoms { self.refresh(); }
    }

    pub fn online_rom_downloaded(&mut self, result: Result<String, String>) {
        if let Some(job) = self.state.online_rom_download.as_mut() {
            job.stopping = false;
            job.outcome = Some(result.as_ref().map(|_| ()).map_err(Clone::clone));
        }
        match result {
            Ok(path) => self.state.online_rom_file = Some(path),
            Err(why) => self.state.online_rom_errors.push(why),
        }
        self.refresh();
    }

    /// The runtime calls this only after validating the ZIP's package metadata
    /// against this device. It then follows the ordinary installer state path.
    pub fn install_validated_online_rom(&mut self, path: String, size: u64, now: u64) -> Vec<Effect> {
        if !Path::new(&path).is_file() {
            self.state.online_rom_errors.push("下载文件不存在".into());
            self.refresh();
            return Vec::new();
        }
        self.install_opened(path, size, now)
    }

    pub fn online_rom_install_rejected(&mut self, why: String) {
        self.state.online_rom_errors.push(why);
        self.refresh();
    }
}
