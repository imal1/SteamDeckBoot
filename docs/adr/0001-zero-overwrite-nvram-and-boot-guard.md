# 零覆盖 ESP 部署与可选 OS 侧引导守护

我们在 **宿主 ESP（Host ESP）** 中仅创建独立目录并通过独立 **固件启动项（Firmware Boot Entry）** 置顶启动，绝不覆盖 `/esp/efi/boot/bootx64.efi` 或任何原有系统引导文件；同时在 SteamOS 与 Windows 侧提供可选的 **引导守护（Boot Guard）**，在 BIOS 更新清空 NVRAM 或 Windows Update 劫持 `BootOrder` 后自动恢复入口优先级。这是因为实机核查 Valve 的 `steamcl-install` 确认：SteamOS 更新在自身启动项存在时不会改动 `BootOrder`，但每次升级 `steamcl.efi` 都会覆盖默认回退路径 `bootx64.efi`，零覆盖加可选守护是同时保住 SteamOS A/B 完整性与多系统入口存活性的平衡解。

## Considered Options

- **接管 `/esp/efi/boot/bootx64.efi` 作为兜底**：BIOS 清空 NVRAM 后仍可直接进入自研菜单，但每次 SteamOS 更新 `steamcl.efi` 都会将其覆盖，且违背不触碰原生 EFI 文件的原则。
- **纯 NVRAM 注册且不做后台守护**：实现最轻量、零驻留，但在 Steam Deck 社区场景下，BIOS 更新与 Windows 大更新后会反复“丢失引导菜单”，普通用户维护心智负担过高。

## Consequences

- 必须准确写入内置存储的主 GPT ESP（SteamOS 挂载于 `/esp`），严禁写入 `/efi` 或 `/boot/efi`（指向 **A/B 槽位 EFI（A/B Slot EFI）**）。
- BIOS 更新清空 NVRAM 后的首次冷启动仍可能先进入默认系统（SteamOS 或 Windows），随后由对应系统内的 **引导守护（Boot Guard）** 在开机时自动把 **引导管理器（Boot Manager）** 恢复回 `BootOrder` 首位。
- **引导守护（Boot Guard）** 必须是可选且可一键停用的，防止与用户手动修改的启动顺序冲突。
