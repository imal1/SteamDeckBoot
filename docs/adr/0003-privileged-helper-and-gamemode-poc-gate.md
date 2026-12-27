# 宿主管理器采用 gpui-fast（含 Game Mode 支持）与受限特权助手分离架构

**宿主管理器（Companion Manager）** 保留 `gpui-fast` 技术栈并同时覆盖 SteamOS Game Mode（Gamescope）、Desktop Mode 与 Windows，采用单一自适应 UI 加统一语义焦点层（原生接入 `gilrs`/evdev 手柄与键鼠/触屏三模）；高权限操作分离至独立 **特权助手（Privileged Helper）**——在 SteamOS 上由安装期一次性提权将 `root:root` 二进制部署至持久化目录 `/opt/deckboot/`，通过 `/etc/systemd/system/*.socket` 按需唤醒并采用现代 systemd 标准 **Varlink（Rust `zlink`）** 作为本地点对点 IPC（复用同一服务执行 **引导守护（Boot Guard）**）；在 Windows 上通过微软官方 **`windows-rs`** 直接调用原生 Win32/COM API（`SetFirmwareEnvironmentVariableExW` 与 Task Scheduler COM，绝不拼接 `bcdedit.exe` 命令行）执行按需 UAC CLI 与计划任务。这一设计直接规避了 Game Mode 无 `polkit` 弹窗、默认 `deck` 用户无 sudo 密码以及 `/etc/polkit-1` 在 SteamOS A/B 更新后被清空的实机限制，同时以 Gamescope 下 `gpui-fast` Vulkan + 手柄最小 PoC 作为业务开发前置门禁。

## Considered Options

- **自定义私有 JSON Unix Socket 协议或传统 D-Bus**：私有协议缺乏 IDL 约束与系统原生排障工具，D-Bus 则额外依赖中心 Broker；采用 `zlink`/Varlink 既保持无 Broker 点对点轻量形态，又支持 `varlinkctl` 原生自省与类型安全接口生成。
- **Windows 端通过子进程拼接调用 `bcdedit.exe`**：受本地化输出文本与命令行转义脆弱性影响；改用 `windows-rs` 直调 Win32/COM API 类型安全且零外部命令解析风险。
- **Game Mode 仅做只读/草稿，落盘切回 Desktop Mode 走 `pkexec`**：特权边界更简单，但破坏了掌机在 Game Mode 下直接切换默认系统、修复 EFI 与回滚快照的完整闭环。
- **配置 `/etc/polkit-1/rules.d/` 无密码规则加 `atomic-update.conf.d` 白名单**：需侵入 SteamOS 原子更新白名单机制，且每次操作仍经 `pkexec` 进程链，不如原生保留的 `systemd.socket` 与 `/opt` 整洁安全。
- **不接原生手柄库，纯依赖 Steam Input 键盘映射**：实现更轻，但强绑定用户手调 Steam 模板，且无法覆盖 Windows 掌机手柄场景。

## Consequences

- **特权助手（Privileged Helper）** 的本地 Varlink Socket 接口必须通过 `SO_PEERCRED` 校验调用方身份，且 IDL 仅暴露严格白名单的引导管理方法，严禁提供任意路径写入或命令执行能力。
- 将 root 执行二进制固定在 `/opt/deckboot/`（`root:root`、`0755`）而非 `/home/deck/`，既在 SteamOS A/B 更新中持久化，又防止普通用户态进程篡改提权。
- 正式进入宿主 UI 业务开发前，必须先完成真机 Gamescope + `gpui-fast` 最小验证 PoC；若遇上游不可绕过的渲染阻塞，保留修补或调整 GUI 技术栈的止损权。
