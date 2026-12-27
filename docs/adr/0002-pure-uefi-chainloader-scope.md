# 纯 UEFI 链式引导边界（屏蔽 A/B 槽位且 v1 不支持 Secure Boot）

**引导管理器（Boot Manager）** 严格定位于纯 UEFI 链式引导器，只发现并启动标准 UEFI **第一阶段系统引导器（Stage-1 OS Loader）**——包含传统系统引导器（`steamcl.efi`、`bootmgfw.efi`、发行版 `.efi`）及 UAPI Boot Loader Specification Type #2 统一内核镜像（UKI，位于 `/EFI/Linux/*.efi`），不实现 BLS Type #1 分离式 Linux 内核/initrd 直接加载；自动扫描必须强制过滤 SteamOS 的 **A/B 槽位 EFI（A/B Slot EFI）**，并且 v1 面向社区版本明确要求关闭 Secure Boot。这在无缝兼容现代 Linux UKI 生态的同时，避免了绕过 `steamcl.efi` 破坏 SteamOS 原子更新与回滚机制，也避免了在 Steam Deck 默认空密钥库（本机 `bootctl` 实测 `Secure Boot: disabled (setup)`）且 BIOS 更新易重置 NVRAM 的环境下因自定义签名与 TPM/BitLocker 测量链变动引发高风险锁机。

## Considered Options

- **高级模式暴露 `efi-A`/`efi-B` 内部 GRUB**：可增加排障入口，但会破坏 SteamOS `boot-attempts` 与槽位切换状态机，且 SteamOS 自身已通过 `steamcl-menu` 覆盖恢复场景。
- **直接支持 BLS Type #1 分离式 Linux 内核与文件系统驱动**：可替代 GRUB 减少一次跳转，但需在 `no_std` UEFI 中维护 Btrfs/ext4、initrd 与内核参数解析，维护范围指数级膨胀；而 Type #2 UKI 本身是标准单文件 PE/EFI 二进制，可直接复用 `LoadImage`+`StartImage` 零成本兼容。
- **v1 纳入 Secure Boot（自定义 PK/KEK/db 或 shim/MOK）**：能兼容 Windows 11 部分反作弊需求，但会引入密钥托管、BIOS 升级防砖与签名分发链路，拖慢核心闭环。

## Consequences

- 面向开源社区的安装检测必须在预检阶段明确检测 Secure Boot 状态：若已开启则阻断安装并给出清晰说明，而不是静默写入无法通过固件验签的 `.efi`。
- SteamOS 在菜单中仅呈现指向 **宿主 ESP（Host ESP）** 的 `steamcl.efi` 入口，保留 Valve 原生 A/B 更新与回滚机制。
- **引导快照（Boot Snapshot）** 仅备份 NVRAM 状态与自研目录内容，不承担整分区 `/esp` 镜像恢复职责。
