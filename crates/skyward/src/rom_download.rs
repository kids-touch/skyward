//! Background catalogue lookup and Recovery ROM download worker.
//!
//! This worker is intentionally separate from the stock OTA worker so the
//! existing OTA task, checksum policy, and destination are unchanged.

use anyhow::{Context, Result};
use skyward_net::http::{self, Servers};
use skyward_net::xiaomirom::{self, RecoveryDownload, StableRecovery};
use skyward_net::download::Progress;
use std::io::Read;
use std::os::fd::RawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const PAGE_LIMIT: u64 = 2 * 1024 * 1024;

pub enum Task {
    History { page_url: String },
    Resolve { release: StableRecovery },
    Download { release: RecoveryDownload, storage_open: bool },
}

pub enum Event {
    History(Result<Vec<StableRecovery>, String>),
    Resolved(Result<RecoveryDownload, String>),
    Progress(Progress),
    Downloaded { path: PathBuf, sha256: String },
    Stopped,
    Failed(String),
}

pub struct Worker {
    stop: Arc<AtomicBool>,
    agent: Arc<Mutex<Option<ureq::Agent>>>,
    worker: skyward_sys::worker::Worker<Event>,
}

impl Worker {
    pub fn start(task: Task, servers: Servers) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let agent = Arc::new(Mutex::new(None));
        let (stopping, using) = (stop.clone(), agent.clone());
        let worker = skyward_sys::worker::Worker::start("rom-download", move |teller| {
            let tell = |event| teller.tell(event);
            let a = http::agent(servers);
            *using.lock().expect("ROM worker agent mutex poisoned") = Some(a.clone());
            match task {
                Task::History { page_url } => {
                    let answer = (|| -> Result<Vec<StableRecovery>> {
                        xiaomirom::validate_catalogue_url(&page_url)?;
                        let mut response = a.get(&page_url).call().context("fetch XiaomiROM history page")?;
                        let mut html = String::new();
                        response.body_mut().with_config().limit(PAGE_LIMIT).reader()
                            .read_to_string(&mut html).context("read XiaomiROM history page")?;
                        let releases = xiaomirom::stable_recovery_history(&html);
                        anyhow::ensure!(!releases.is_empty(), "XiaomiROM returned no stable shennong Recovery versions");
                        Ok(releases)
                    })().map_err(|e| format!("{e:#}"));
                    tell(Event::History(answer));
                }
                Task::Resolve { release } => {
                    let answer = (|| -> Result<RecoveryDownload> {
                        xiaomirom::validate_catalogue_url(&release.details_url)?;
                        let mut response = a.get(&release.details_url).call().context("fetch XiaomiROM ROM detail page")?;
                        let mut html = String::new();
                        response.body_mut().with_config().limit(PAGE_LIMIT).reader()
                            .read_to_string(&mut html).context("read XiaomiROM ROM detail page")?;
                        let resolved = xiaomirom::recovery_download(&html)?;
                        xiaomirom::ensure_xiaomi_download_url(&resolved.url)?;
                        xiaomirom::ensure_shennong_recovery(&resolved.filename)?;
                        Ok(resolved)
                    })().map_err(|e| format!("{e:#}"));
                    tell(Event::Resolved(answer));
                }
                Task::Download { release, storage_open } => {
                    let result = crate::rom_storage::fetch(
                        &a, &release.filename, &release.url, storage_open, &stopping,
                        &mut |progress| { tell(Event::Progress(progress)); },
                    );
                    match result {
                        Ok((path, sha256)) => { tell(Event::Downloaded { path, sha256 }); }
                        Err(_e) if stopping.load(Ordering::Relaxed) => { tell(Event::Stopped); }
                        Err(e) => { tell(Event::Failed(format!("{e:#}"))); }
                    }
                }
            }
        })?;
        Ok(Self { stop, agent, worker })
    }

    pub fn fd(&self) -> RawFd { self.worker.fd() }
    pub fn events(&self) -> Vec<Event> { self.worker.events() }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(agent) = self.agent.lock().expect("ROM worker agent mutex poisoned").take() {
            agent.shutdown();
        }
    }
}
