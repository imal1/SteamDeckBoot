# 引导挂起保护落盘 ESP 状态文件、静默自愈边界与原子更新卸载

**引导挂起保护（Boot-Loop Guard）** 的待确认状态写入 `/esp/EFI/deckboot/state.bin` 而非 UEFI NVRAM，以彻底避免每次开机对主板 NVRAM 闪存造成磨损；且仅对已注册 **引导守护（Boot Guard）** 的系统启用 OS 开机回写确认闭环，第三方无守护系统则采用 `StartImage` 同步错误拦截加开机按键中断倒计时兜底。同时，**引导守护（Boot Guard）** 的静默自动修复严格限定在自身入口（`BootOrder` 被顶掉、自研固件项丢失但 `.efi` 完好、清理残留 **临时引导槽位（Ephemeral Boot Slot）**），涉及其他系统引导项缺失、文件损坏、Secure Boot 开启、ESP 空间不足或误装至 `/efi` 一律只诊断提示并要求用户显式确认；在线更新（GitHub Releases）强制校验 SHA-256、Ed25519 发布签名与 GitHub Artifact Attestation（SLSA Provenance），先生成含 `prev.efi` 的 **引导快照（Boot Snapshot）** 再原子替换，卸载则必须先恢复有效原生 `BootOrder` 后才清理自研文件与服务。

## Considered Options

- **将每次开机的待确认状态写入 UEFI NVRAM**：所有系统均可由固件变量追踪，但频繁冷热重启会加剧 Insyde 主板 NVRAM 写入磨损与垃圾回收风险。
- **对所有默认引导目标无差别要求 OS 回写确认**：防黑屏语义统一，但会导致未安装本工具的 Windows 或外置 Linux 每次都误触发停菜单。
- **不做在线一键更新，仅提供手工安装包**：减少自更新链路，但社区用户升级 UEFI 二进制与宿主管理器体验割裂。

## Consequences

- 更新和回滚路径必须实现“写临时文件 → 校验哈希 → 原子重命名”流程，避免写入中途断电造成 `deckboot.efi` 残缺。
- 诊断引擎需要清晰区分“可自动自愈项”与“需用户确认的高风险项”，并在日志与 UI 中完整留痕；同时可读取易失 **启动交接信息（Boot Handoff Metadata）** 辅助确认当前会话是否由 DeckBoot 正常移交。
