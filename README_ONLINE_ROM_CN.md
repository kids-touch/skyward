# 在线 ROM 更新模块（源码阶段包）

本包在 Skyward 的 `skyward-net` 中新增了 Recovery ROM 数据源适配层。
设备代号由调用方传入（应使用 `DeviceInfo.codename`），用户无需手动输入。

## 已加入

- MIUIER V3 设备 JSON 解析：仅读取 `branches[].roms[].recovery`，不读取 `fastboot`。
- MIUIVER WordPress 搜索结果解析：仅接受链接文字/附近内容明确标注为 Recovery、卡刷包或完整包的 ZIP。
- 排除 `.tgz`、Fastboot、线刷和增量 OTA。
- 两个来源独立查询；一方失败不影响另一方结果。
- 按设备代号、版本号和区域去重。
- 增加了解析器单元测试。

## 当前尚未完成

这不是可直接使用的完整在线更新 UI。此阶段尚未把新数据源接入 Skyward 页面，也没有加入下载进度/取消、下载完成后的双按钮页面、ROM 包校验和安装器调用。源码文档 `ONLINE_ROM_UPDATE_BACKEND.md` 记录了接口和限制。

特别注意：MIUIER V3 文档公开的 `recovery` 字段是文件名，不保证包含可直接下载的 URL。本模块不会根据文件名猜 CDN 地址；没有明确 HTTPS 下载地址的条目不会被当作可下载项。MIUIVER 页面当前结构也尚未在设备运行环境中做在线验证。

## 修改文件

1. `crates/skyward-net/src/lib.rs`
2. `crates/skyward-net/src/rom_catalog.rs`
3. `README_ONLINE_ROM_CN.md`
4. `ONLINE_ROM_UPDATE_BACKEND.md`

## 构建验证

当前环境没有安装 `cargo` / `rustc`，因此没有声称 Cargo 编译或测试通过。请在有 Rust 工具链的构建环境运行：

```sh
cargo test -p skyward-net rom_catalog
cargo check --workspace
```
