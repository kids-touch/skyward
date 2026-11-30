//! Online Recovery ROM catalogue and cancellable ZIP downloads.

use anyhow::{Context, Result, bail};
use skyward_net::http::{self, Servers};
use skyward_net::rom_catalog::{self, RecoveryRom, RomSource};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[allow(clippy::large_enum_variant)]
pub enum Task {
    Catalog { codename: String },
    Download { rom: RecoveryRom, folder: PathBuf },
}

pub enum Event {
    Catalog(Result<(Vec<RecoveryRom>, Vec<String>)>),
    Progress { done: u64, total: u64 },
    Downloaded(Result<PathBuf>),
}

pub struct Worker {
    stop: Arc<AtomicBool>,
    agent: Arc<Mutex<Option<ureq::Agent>>>,
    worker: skyward_sys::worker::Worker<Event>,
}

impl Worker {
    pub fn start(task: Task, servers: Servers) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let agent: Arc<Mutex<Option<ureq::Agent>>> = Arc::new(Mutex::new(None));
        let (stopping, using) = (stop.clone(), agent.clone());
        let worker = skyward_sys::worker::Worker::start("online-roms", move |teller| {
            match task {
                Task::Catalog { codename } => {
                    let a = http::agent(servers);
                    *using.lock().expect("agent lock poisoned") = Some(a.clone());
                    // Catalogue loading only fetches and parses the two metadata
                    // sources. Probing every signed download URL here made refresh
                    // latency scale with the number of ROMs; verify a link only
                    // when the user actually starts downloading it.
                    let (rows, errors) = rom_catalog::fetch_catalog(&a, &codename);
                    teller.tell(Event::Catalog(Ok((rows, errors))));
                }
                Task::Download { rom, folder } => {
                    let cleanup_part = Path::new(&rom.filename).file_name().map(|name| folder.join(format!("{}.part", name.to_string_lossy())));
                    let result = (|| -> Result<PathBuf> {
                        let a = http::agent(servers);
                        *using.lock().expect("agent lock poisoned") = Some(a.clone());

                        // MIUIER catalogue entries contain an unsigned filename.
                        // Resolve a fresh Xiaomi-signed URL immediately before download.
                        let resolved_url = match &rom.source {
                            RomSource::Miuier => match rom_catalog::resolve_miuier_download(&a, &rom) {
                                Ok(url) => url,
                                Err(sign_error) => {
                                    // Historical MIUIER builds are often no longer
                                    // signable by Xiaomi's OTA endpoint. Retry the
                                    // catalogue lookup and use only an exact-version
                                    // MIUIVER Recovery URL; never guess a CDN URL.
                                    let alternatives = rom_catalog::fetch_miuiver(&a, &rom.codename)
                                        .context("小米签名链接不可用，且无法查询 MIUIVER 备用链接")?;
                                    alternatives.into_iter()
                                        .find(|candidate| candidate.version.eq_ignore_ascii_case(&rom.version)
                                            && candidate.url.as_deref().is_some_and(|url| url.starts_with("https://")))
                                        .and_then(|candidate| candidate.url)
                                        .ok_or(sign_error)?
                                }
                            },
                            RomSource::Miuiver => rom.url.clone().context("该 MIUIVER ROM 没有可用的 HTTPS 下载地址")?,
                        };
                        let url = resolved_url.as_str();
                        if !url.starts_with("https://") { bail!("只允许 HTTPS 下载地址"); }
                        let filename = Path::new(&rom.filename).file_name().context("ROM 文件名无效")?.to_string_lossy().to_string();
                        if filename.is_empty() || !filename.to_ascii_lowercase().ends_with(".zip") { bail!("不是 ZIP 卡刷包"); }
                        fs::create_dir_all(&folder).with_context(|| format!("创建 {}", folder.display()))?;
                        let path = folder.join(filename);
                        let part = path.with_extension("zip.part");
                        let mut response = a.get(url)
                            .header("User-Agent", "Dalvik/2.1.0 (Linux; U; Android 13; MI 9 Build/TKQ1.220829.002)")
                            .header("Accept", "*/*")
                            .call()
                            .context("连接 ROM 下载服务器")?;
                        if response.status().as_u16() != 200 { bail!("下载服务器返回 HTTP {}", response.status()); }
                        let total = response.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                        let mut input = response.body_mut().with_config().limit(u64::MAX).reader();
                        let mut output = File::create(&part).with_context(|| format!("创建 {}", part.display()))?;
                        let mut buf = vec![0u8; 1024 * 1024];
                        let mut done = 0u64;
                        let mut last = Instant::now() - Duration::from_secs(1);
                        loop {
                            if stopping.load(Ordering::Relaxed) { bail!(skyward_net::Stopped); }
                            let n = input.read(&mut buf).context("读取 ROM 下载数据")?;
                            if n == 0 { break; }
                            output.write_all(&buf[..n]).context("写入 ROM 文件")?;
                            done += n as u64;
                            if last.elapsed() >= Duration::from_millis(200) || (total > 0 && done >= total) {
                                teller.tell(Event::Progress { done, total });
                                last = Instant::now();
                            }
                        }
                        output.sync_all().context("同步 ROM 文件")?;
                        if total > 0 && done != total { bail!("下载长度不匹配：收到 {done} / {total} 字节"); }
                        if done < 1024 * 1024 { bail!("下载文件过小，不像完整 Recovery ROM"); }
                        fs::rename(&part, &path).with_context(|| format!("保存 {}", path.display()))?;
                        Ok(path)
                    })();
                    let result = if stopping.load(Ordering::Relaxed) {
                        if let Ok(path) = &result { let _ = fs::remove_file(path); }
                        if let Some(part) = cleanup_part { let _ = fs::remove_file(part); }
                        Err(anyhow::Error::new(skyward_net::Stopped))
                    } else {
                        if result.is_err() && let Some(part) = cleanup_part {
    let _ = fs::remove_file(part);
}
                        result
                    };
                    teller.tell(Event::Downloaded(result));
                }
            }
        })?;
        Ok(Self { stop, agent, worker })
    }

    pub fn fd(&self) -> RawFd { self.worker.fd() }
    pub fn events(&self) -> Vec<Event> { self.worker.events() }
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(a) = self.agent.lock().expect("agent lock poisoned").take() { a.shutdown(); }
    }
}
