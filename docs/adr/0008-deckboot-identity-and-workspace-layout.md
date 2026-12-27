# DeckBoot 规范标识、六 Crate Workspace 分层与 Milestone 0 双 PoC 门禁

项目对外统一采用规范标识 **DeckBoot**，技术基线锁定 **Rust 2024 Edition** 与 **`uefi-rs` 0.41+**（安全 `uefi::boot`/`uefi::runtime` API）：**宿主 ESP（Host ESP）** 固定使用 `/esp/EFI/deckboot/deckboot.efi`，NVRAM 固件启动项标签固定为 `DeckBoot`，SteamOS 持久化安装路径固定为 `/opt/deckboot/`；Cargo Workspace 按职责边界拆分为 6 个独立 crate：`boot-config`（版本化 TOML 与状态模型）、`boot-render`（`no_std + alloc` **共享渲染核（Shared Render Core）**）、`deckboot-efi`（`x86_64-unknown-uefi` 引导管理器）、`deckboot-helper`（**特权助手（Privileged Helper）** 与 **引导守护（Boot Guard）**）、`deckboot-ui`（`gpui-fast` **宿主管理器（Companion Manager）**）以及 `uefi-probe`（只读实机硬件协议探测工具）。正式业务开发前必须先通过 Milestone 0 实机 PoC 门禁：`uefi-probe.efi`（输入协议、GOP 旋转及 `vello_cpu` vs `tiny-skia` 单核渲染体积/耗时基准）与 Gamescope 下 `gpui-fast` 最小验证。

## Considered Options

- **沿用仓库目录名 `SteamDeckBoot` 作为 ESP 目录与 NVRAM 标签**：与仓库一致，但固件路径与菜单标签偏长。
- **单体双 Crate（仅 `efi` + `app`）**：初期目录更少，但容易把平台特权代码、配置模型与图形渲染耦合在一起，破坏 `no_std` 共享与安全边界隔离。

## Consequences

- 一旦首个公开版本发布，`/esp/EFI/deckboot/`、NVRAM 标签 `DeckBoot` 与 `/opt/deckboot/` 即成为升级与卸载兼容契约，不得随意更改。
- Milestone 0 的两个 PoC 均为零破坏、不修改 `BootOrder` 的只读验证程序，确保在投入核心业务编码前用实机证据锁定输入协议、面板旋转方向与 Gamescope 渲染可行性。
