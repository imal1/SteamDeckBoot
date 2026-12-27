# DeckBoot

面向 Steam Deck 的原生 UEFI 多系统引导管理器与系统内图形化管理工具的领域词表。

## Language

### 核心角色

**引导管理器（Boot Manager）**:
运行于 UEFI 固件阶段的原生多系统引导入口，负责呈现并引导各个 **引导目标（Boot Target）**。
_Avoid_: 引导器、Bootloader、菜单程序

**宿主管理器（Companion Manager）**:
运行于已启动操作系统中的图形化管理工具，负责配置编辑、主题预览、健康检测、修复以及 **引导快照（Boot Snapshot）** 管理。
_Avoid_: 前端、控制面板、客户端

**引导守护（Boot Guard）**:
可选运行于操作系统侧的开机自检机制，在固件或系统更新改写 **固件启动项（Firmware Boot Entry）** 优先级后自动恢复 **引导管理器（Boot Manager）** 的优先入口。
_Avoid_: 守护进程、自启动脚本、看门狗

**特权助手（Privileged Helper）**:
运行于操作系统高权限上下文的受限本地执行组件，仅受理白名单范围内的 **宿主 ESP（Host ESP）** 写入、**固件启动项（Firmware Boot Entry）** 变更与 **引导快照（Boot Snapshot）** 操作，使 **宿主管理器（Companion Manager）** 无需以高权限运行。
_Avoid_: root 后台、提权脚本

**共享渲染核（Shared Render Core）**:
同时驱动 **引导管理器（Boot Manager）** 真机绘制与 **宿主管理器（Companion Manager）** 主题预览的统一渲染逻辑，确保两端界面像素级一致。
_Avoid_: 预览引擎、UEFI 渲染器

**主题包（Theme Bundle）**:
由 **宿主管理器（Companion Manager）** 面向 **引导管理器（Boot Manager）** 预编译生成的紧凑视觉资产集合，包含所需语言字形图集与预处理图像，使固件阶段无需携带完整字体库即可渲染多语言界面。
_Avoid_: 主题文件夹、字体包

### 存储与固件概念

**宿主 ESP（Host ESP）**:
内置主存储上的标准 GPT EFI 系统分区，是 **引导管理器（Boot Manager）** 专属目录、其配置以及内置系统 **第一阶段系统引导器（Stage-1 OS Loader）** 的合法存放位置。
_Avoid_: `/efi`、EFI 分区（泛称）

**A/B 槽位 EFI（A/B Slot EFI）**:
SteamOS 专用于 A/B 原子更新与回滚的内部双槽位 EFI 分区，禁止写入且不作为 **引导目标（Boot Target）** 暴露。
_Avoid_: 系统分区、双系统 EFI

**第一阶段系统引导器（Stage-1 OS Loader）**:
由目标操作系统自行维护的原生 UEFI 可执行引导入口（包括系统专用引导器如 `steamcl.efi`/`bootmgfw.efi`，以及符合 UAPI 规范的统一内核镜像 UKI），负责该系统自身的槽位选择、内核加载或启动恢复。
_Avoid_: 引导管理器、内核镜像

**固件启动项（Firmware Boot Entry）**:
保存在主板 UEFI NVRAM 中的固件级启动条目及其引导顺序记录。
_Avoid_: 启动项（易与菜单项混淆）、引导目标

### 引导与恢复

**引导目标（Boot Target）**:
在 **引导管理器（Boot Manager）** 界面中向用户展示的单个可启动操作系统或恢复环境选项，指向某个 **第一阶段系统引导器（Stage-1 OS Loader）**。
_Avoid_: 启动项、系统列表项

**链式引导路径（Chainload Path）**:
由 **引导管理器（Boot Manager）** 在当前加电周期内直接加载并移交控制权给 **第一阶段系统引导器（Stage-1 OS Loader）** 的首选引导方式。
_Avoid_: 直接启动、硬启动

**BootNext 路径（BootNext Path）**:
当 **链式引导路径（Chainload Path）** 存在兼容性问题时，设置单次固件引导指向并重启交由固件直接启动目标的回退引导方式。
_Avoid_: 重启引导、临时启动项

**临时引导槽位（Ephemeral Boot Slot）**:
由 **引导管理器（Boot Manager）** 在固件 NVRAM 中独占复用的单个临时 **固件启动项（Firmware Boot Entry）**，用于在无现成固件条目时为外置介质执行 **BootNext 路径（BootNext Path）**，并在下次回到菜单时自动清理。
_Avoid_: 临时启动项、动态 NVRAM 项

**引导挂起保护（Boot-Loop Guard）**:
在自动倒计时启动前记录待确认状态、若上次启动异常中断则自动暂停倒计时以防黑屏死循环的保护机制。
_Avoid_: 看门狗、超时恢复

**引导快照（Boot Snapshot）**:
仅覆盖 **固件启动项（Firmware Boot Entry）** 状态及 **引导管理器（Boot Manager）** 自身目录与配置版本的轻量可回滚记录，不含整分区镜像。
_Avoid_: 整盘备份、ESP 备份

**启动交接信息（Boot Handoff Metadata）**:
由 **引导管理器（Boot Manager）** 在移交控制权前通过易失运行时内存通道传递给操作系统的只读引导元数据（含版本、耗时与引导来源），不写入持久 NVRAM 闪存。
_Avoid_: 启动日志、NVRAM 标记
