# DeckBoot

面向 Steam Deck 的原生 UEFI 多系统引导管理器与系统内宿主管理器（Rust 2024 Edition，遵循 [ADR-0008](docs/adr/0008-deckboot-identity-and-workspace-layout.md)）。

## Workspace 结构

| Crate | 目标 | `no_std + alloc` | 职责 |
| --- | --- | --- | --- |
| `crates/boot-config` | Host + `x86_64-unknown-uefi` | 强制 | 规范标识、版本化配置与状态模型 |
| `crates/boot-render` | Host + `x86_64-unknown-uefi` | 强制 | 共享渲染核（RGBA 帧缓冲） |
| `crates/deckboot-efi` | `x86_64-unknown-uefi` | 强制 (`#![no_main]`) | UEFI 引导管理器（产物：`deckboot.efi`） |
| `crates/uefi-probe` | `x86_64-unknown-uefi` | 强制 (`#![no_main]`) | 只读实机 UEFI 硬件协议与旋转探测工具（产物：`uefi-probe.efi`） |
| `crates/deckboot-helper` | Host (Linux / Windows) | — | 特权助手与引导守护 |
| `crates/deckboot-ui` | Host (Linux / Windows) | — | 宿主管理器 UI |

## 本地构建与验证

前置依赖：Rust `1.95+`（`x86_64-unknown-uefi` target、`rustfmt`、`clippy`），以及 QEMU + OVMF（用于冷启动冒烟验证）。

一键执行格式检查、宿主与 UEFI 双目标构建/Clippy（`-D warnings`）、单元测试及 QEMU/OVMF 冒烟验证：

```bash
./scripts/verify.sh
```

仅运行无 QEMU 的构建、Lint 与测试：

```bash
./scripts/verify.sh --skip-qemu
```

单独运行 QEMU/OVMF 冷启动冒烟测试（支持 `DECKBOOT_QEMU`、`DECKBOOT_OVMF_CODE`、`DECKBOOT_OVMF_VARS` 环境变量覆盖，否则自动探测常见路径）：

```bash
./scripts/smoke-qemu.sh
./scripts/smoke-qemu.sh --package uefi-probe
```
