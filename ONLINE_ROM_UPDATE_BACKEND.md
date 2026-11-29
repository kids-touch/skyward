# Online Recovery ROM update integration

This feature is separate from both the phone maker's OTA page and Skyward's own updater.
It is exposed from **Advanced → Online ROM updates**.

## Included

- Uses the configured device codename automatically; no manual model entry.
- Queries MIUIER V3 device JSON and MIUIVER WordPress firmware posts independently.
- Keeps complete Recovery ZIPs only. Fastboot `.tgz` packages and incremental OTA packages are filtered out.
- Combines the two catalogues and de-duplicates by codename, version and region.
- Shows historical entries and allows the user to choose a version.
- Downloads to `/sdcard/online_roms/`, reports byte progress, and supports cancellation.
- After a successful download, the completion view shows exactly two choices: **检测 ROM 并刷入** and **返回**.
- The first choice checks ZIP structure/CRC, Recovery installer entries, device metadata and (when present in the standard filename) the 10-character MD5 prefix before opening Skyward's existing installer. It does not start flashing automatically.
- The second choice returns to the catalogue without deleting the downloaded file.

## Data sources and download links

- MIUIER: `https://api.miuier.com/api/v3/devices/<codename>.json`. The adapter reads `branches[].roms[].recovery` and ignores `fastboot`. If no direct URL is present in the JSON, it resolves the published build + filename through Xiaomi's public CDN path convention `https://bigota.d.miui.com/<build>/<filename>`.
- MIUIVER: `https://miuiver.com/wp-json/wp/v2/posts?search=<codename>&per_page=100`. A post is accepted only when its title/slug/content identifies the device and a direct HTTPS ZIP anchor is explicitly marked Recovery / 卡刷 / 完整包, without Fastboot / 线刷 / 增量 labels.

## Integrity limits

The download checks the server's Content-Length when supplied. The verification step reads every ZIP member (thereby checking decompression and CRC), requires a supported Recovery installer entry, and requires `pre-device` to match the current codename. Standard MIUI Recovery filenames with a 10-hex MD5 prefix are also checked against the downloaded file. If a source does not publish a cryptographic digest, Skyward cannot compare against a full trusted checksum; CRC and filename-prefix checks are not a substitute for a signed package or full publisher checksum.

MIUIVER's public page structure can change. Its parser intentionally fails closed rather than treating an unlabelled ZIP or a Fastboot link as a Recovery ROM. A provider failure is shown separately and does not suppress results from the other provider.

## Modified files

- `crates/skyward-net/src/lib.rs` — exports `rom_catalog`.
- `crates/skyward-net/src/rom_catalog.rs` — MIUIER/MIUIVER adapters, filtering, direct link resolution, merge/deduplication and parser tests.
- `crates/skyward-net/src/download.rs` — MD5-prefix verification helper and test.
- `crates/skyward-ui/src/app/mod.rs` — new screen/actions/effects.
- `crates/skyward-ui/src/app/state.rs` — catalogue/download state.
- `crates/skyward-ui/src/app/nav.rs` — independent page arrival and navigation.
- `crates/skyward-ui/src/app/act.rs` — select, refresh, download, cancel, verify/install and return actions.
- `crates/skyward-ui/src/app/online_rom.rs` — result/progress state transitions and installer handoff.
- `crates/skyward-ui/src/pages.rs` — native-style catalogue, progress and two-choice completion UI.
- `crates/skyward/src/main.rs` — registers the runtime worker module.
- `crates/skyward/src/roms.rs` — catalogue/download worker with cancellation and progress events.
- `crates/skyward/src/ui.rs` — worker lifecycle, ZIP/device/MD5 verification and existing-installer handoff.

## Build verification

A Cargo build/test was not run in the editing environment because `cargo` and `rustc` are not installed. The source was reviewed and the ZIP archive was structurally checked after packaging; compile and on-device network tests remain to be run in the project's GitHub Actions environment.
