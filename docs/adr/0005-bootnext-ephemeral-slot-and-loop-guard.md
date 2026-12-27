# 链式引导优先配合专属临时 BootNext 槽位、引导挂起保护与按需深度扫描

**引导管理器（Boot Manager）** 默认执行快速扫描（仅遍历固件已连接的 `SimpleFileSystem` 句柄），在界面提供手动刷新及可选开机自动触发全控制器连接（`ConnectController`）以兼顾冷启动速度与外置 SD/USB 发现；引导目标时默认走 **链式引导路径（Chainload Path）**（传完整 `DevicePath` 调用 `LoadImage` + `StartImage`），失败时提供一键切换与按目标记忆的 **BootNext 路径（BootNext Path）**，若目标（如外置介质）无现成 NVRAM 条目则复用单个专属 **临时引导槽位（Ephemeral Boot Slot）** 并在下次回到菜单时自动清理；同时通过 **引导挂起保护（Boot-Loop Guard）** 在自动倒计时启动异常中断时暂停自动引导，避免黑屏死循环；并在向目标移交控制权前写入仅驻留内存的 **启动交接信息（Boot Handoff Metadata）**——同时包含 UAPI Boot Loader Interface 标准易失变量（`LoaderInfo`、`LoaderTimeInitUSec`、`LoaderTimeExecUSec`、`LoaderDevicePartUUID`）与 DeckBoot 独立命名空间易失溯源变量（`BOOTSERVICE_ACCESS | RUNTIME_ACCESS`，不带 `NON_VOLATILE`）。

## Considered Options

- **仅写入 UAPI 标准 `LoaderInfo` 不设 DeckBoot 独立溯源变量**：本机 SteamOS 3.10 实测确认，链式启动 `steamcl.efi` 后 SteamOS 内置 `GRUB 2.14` 会覆盖标准 `LoaderInfo` 与 `LoaderDevicePartUUID`；补充独立 Vendor GUID 易失变量既能原生对接直启 UKI 场景下的 `bootctl`/`systemd-analyze`，又能确保 SteamOS 宿主端稳定识别本次是否经由 DeckBoot 引导及耗时。

- **BootNext 仅限已有 NVRAM 项的内置系统**：规避了 UEFI 阶段写临时 NVRAM 项的固件风险，但外置 SD 卡/USB 系统遇到链式引导兼容问题时将缺乏回退路径。
- **每次开机无条件执行 `ConnectAll` 全设备连接**：外置设备零操作即现，但会给绝大多数只启动内置系统的日常开机稳定增加约 0.5–2 秒延迟。

## Consequences

- **引导管理器（Boot Manager）** 每次进入主菜单时须先检查并清理可能遗留的 **临时引导槽位（Ephemeral Boot Slot）**，防止异常断电后向 NVRAM 泄漏垃圾条目。
- 调用 `LoadImage` 必须构造指向目标分区的完整 `DevicePath`（而不仅是裸内存缓冲），确保 `steamcl.efi` 与 `bootmgfw.efi` 能正确定位同分区配置与标志文件。
- 所有 **启动交接信息（Boot Handoff Metadata）** 严禁携带 `NON_VOLATILE` 属性，保证零主板 NVRAM 闪存写入磨损；同时结合本机实测固件支持 `Boot into FW`（`OsIndications`），UEFI 端与宿主端均可提供一键重启进 BIOS/UEFI 设置能力。
