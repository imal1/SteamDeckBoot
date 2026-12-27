# Milestone 0 门禁 3：SteamOS Game Mode (Gamescope) `gpui-fast` 最小窗口与手柄 PoC 核验清单

对应工单：`#4`（`Milestone 0：SteamOS Game Mode (Gamescope) gpui-fast 最小窗口与手柄 PoC`）  
关联决策：[ADR-0003](../adr/0003-privileged-helper-and-gamemode-poc-gate.md)、[ADR-0008](../adr/0008-deckboot-identity-and-workspace-layout.md)

> **只读安全声明**：本 PoC 仅验证 **宿主管理器（Companion Manager）** 的图形呈现与多模输入链路，严格只读，不修改任何 **固件启动项（Firmware Boot Entry）**，也不向 **宿主 ESP（Host ESP）** 写入任何文件。

---

## 1. 已完成的本机自动实测结果（Steam Deck OLED / SteamOS 3.10.3）

测试环境：
- 设备与系统：`Valve Galileo`（Steam Deck OLED），SteamOS `3.10.3`，Linux `7.3.9-valve1-1-neptune-73`
- GPU / 驱动：`AMD Custom GPU 0932 (RADV VANGOGH)`，`Mesa 26.2.0-devel (git-71934456bd)`，Vulkan `1.4.350`
- Gamescope 版本：`3.17.2`（含 `VK_LAYER_FROG_gamescope_wsi_x86_64`）
- 渲染栈：`gpui-fast 0.1.24` + `gpui-fast-platform 0.1.24`（Linux 启用 `wayland` + `x11`）+ `gpui-fast-wgpu 0.1.24`（`wgpu 31.0.1`）+ `gilrs 0.11.2`
- 二进制动态链接核验：`ldd target/debug/deckboot-ui` 确认仅链接 SteamOS 原生 `/usr/lib/{libxkbcommon,libxkbcommon-x11,libxcb,libudev,libc,libm,libgcc_s}.so*`，无 Homebrew / AppImage 运行时库泄漏。

### 1.1 Desktop Mode 与嵌套 Gamescope 冒烟记录

| 场景 | 执行命令（均加超时保护与 `--smoke-exit-ms 1500`） | 选中后端 | GPU / WSI 状态 | 视口与缩放 | 渲染帧数 | `gilrs` 检测手柄 | 退出码 | 结论 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1. Desktop Mode (Wayland) | `deckboot-ui --smoke-exit-ms 1500` | `Wayland` (`wayland-1`) | RADV 硬件加速（`software=false`） | `1280x800 @ 1.00x` | 4 | `["Steam Virtual Gamepad"]` (1) | `0` | 通过 |
| 2. Desktop Mode (X11/XWayland) | `env -u WAYLAND_DISPLAY deckboot-ui --smoke-exit-ms 1500` | `X11 (XWayland)` (`:0`) | RADV 硬件加速（`software=false`） | `1280x722 @ 1.00x`（受 KDE 窗口装饰/任务栏高度约束） | 3 | `["Steam Virtual Gamepad"]` (1) | `0` | 通过 |
| 3A. 嵌套 Gamescope（模拟 Game Mode 默认 XWayland + WSI） | `ENABLE_GAMESCOPE_WSI=1 gamescope -W 1280 -H 800 -w 1280 -h 800 --xwayland-count 2 --force-windows-fullscreen -- deckboot-ui --smoke-exit-ms 1500` | `X11 (XWayland)` (`:2`，未导出 `WAYLAND_DISPLAY`) | RADV + `VK_LAYER_FROG_gamescope_wsi_x86_64`（3-image flip swapchain，`BGRA8_UNORM`，90.004Hz / 11.11ms） | `1280x800 @ 1.00x` | 3 | `["Steam Virtual Gamepad"]` (1) | `0` | 通过 |
| 3B. 嵌套 Gamescope（XWayland + 禁用 WSI 回退） | `DISABLE_GAMESCOPE_WSI=1 gamescope -W 1280 -H 800 -w 1280 -h 800 --xwayland-count 2 --force-windows-fullscreen -- deckboot-ui --smoke-exit-ms 1500` | `X11 (XWayland)` (`:2`) | RADV 硬件加速（绕过 Gamescope WSI 层） | `1280x800 @ 1.00x` | 3 | `["Steam Virtual Gamepad"]` (1) | `0` | 通过 |
| 3C. 嵌套 Gamescope（`--expose-wayland` 对比） | `gamescope -W 1280 -H 800 -w 1280 -h 800 --expose-wayland --force-windows-fullscreen -- deckboot-ui --smoke-exit-ms 1500` | `Wayland` (`gamescope-0`) | RADV + Gamescope WSI（3-image flip swapchain，90.004Hz） | `1280x800 @ 1.00x` | 5 | `["Steam Virtual Gamepad"]` (1) | `0` | 通过 |

### 1.2 上游 `gpui-fast` / Gamescope 关键观察

1. **后端选择与默认 SteamOS Game Mode 一致**：SteamOS 原生 `gamescope-session` 默认不启用 `--expose-wayland`，仅导出 `DISPLAY` 与 `GAMESCOPE_WAYLAND_DISPLAY`（不导出 `WAYLAND_DISPLAY`），因此 `gpui-fast` 在 Game Mode 中走 **X11 (XWayland) + Vulkan (`wgpu`) + `VK_LAYER_FROG_gamescope_wsi_x86_64`**；嵌套 3A 实测该完整链路创建交换链、90Hz 呈现与销毁退出均无卡死。
2. **Gamescope WSI 逃生阀可用**：实测 `DISABLE_GAMESCOPE_WSI=1`（3B）亦可正常渲染与退出；若真机完整 Game Mode 中遇到 WSI 异常，可先用该环境变量快速定位是否归因于 WSI 层。
3. **WSI 日志中的无害提示**：3A 中观察到 `[Gamescope WSI] Atom of T was wrong type. Expected XCB_ATOM_CARDINAL.`，不影响交换链创建与帧呈现。
4. **触屏链路需真机重点核验**：`gpui-fast-linux 0.1.24` 源码未绑定 `wl_touch` 或 XInput2 `TOUCH_*`，依赖 XWayland 在 Gamescope `--default-touch-mode 4` 下将单指轻触合成为指针点击；需在下方真机 Game Mode 清单中实测确认。
5. **OLED HDR 默认输出需真机目视确认**：嵌套 Gamescope 在 Desktop Mode 下 `server hdr output enabled: false`，而真机 Steam Deck OLED 独立 Game Mode 默认开启 `STEAM_GAMESCOPE_FORCE_HDR_DEFAULT=1`，需目视确认 SDR 界面色彩未泛白或过曝。
6. **Windows 后端备注**：经查 `gpui-fast 0.1.24` 源码，Windows 端通过 `gpui-fast-windows` + `gpui-fast-d3d11` 使用 **D3D11 + DirectWrite**（而非 DX12）；后续在 Windows 实机/CI 核验时按 D3D11 验收即可。

---

## 2. 真机 SteamOS Game Mode 一键加库与实操核验清单

### 2.1 一键加入 Steam 非 Steam 游戏库（Desktop Mode 下执行）

```bash
# 1. 构建发布版（或使用 cargo build -p deckboot-ui 的 debug 版）
cargo build --release -p deckboot-ui

# 2. 先 dry-run 检查生成的 .desktop 路径与内容
./scripts/add-poc-to-steam.sh --dry-run

# 3. 正式生成 .desktop 并调用 /usr/bin/steamos-add-to-steam 注册到 Steam
./scripts/add-poc-to-steam.sh
```

> 说明：需以普通 `deck` 用户在 Steam 客户端运行时执行；切回 Game Mode 后可在 **库 → 非 Steam** 中找到 `DeckBoot PoC (Milestone 0)`。

### 2.2 真机 Game Mode 逐项核验表（请用户实测勾选）

启动 `DeckBoot PoC (Milestone 0)` 后，按顺序验证并记录：

- [ ] **启动与 1280×800 呈现**：窗口全屏铺满 1280×800，文字/卡片边缘清晰无模糊，顶部诊断栏显示 `Backend: X11 (XWayland)`、`Viewport: 1280x800 @ 1.00x`、`GPU: AMD Custom GPU 0932 (RADV VANGOGH)`；OLED 机型下色彩对比度正常无泛白。
- [ ] **原生手柄（Gamepad 控制器模板）**：在 Steam 控制器设置确认使用「游戏手柄（Gamepad with Joystick Trackpad）」模板：
  - [ ] 顶部 `Gamepads (gilrs)` 显示已识别手柄（如 `Microsoft X-Box 360 pad 0` / `Steam Virtual Gamepad`）
  - [ ] 十字键（D-Pad）上下左右切换焦点卡片顺滑，顶部 **`Gamepad (gilrs)` 计数实时递增**（未被 Steam Input 吞掉）
  - [ ] 左摇杆轻推不误触发（死区有效），推满持续按住按稳定节奏连发，松手即停
  - [ ] 按 `A` 确认选中某 **引导目标（Boot Target）** 卡片出现绿色 `CONFIRMED` 横幅，按 `B` 取消确认恢复浏览态
- [ ] **默认/键鼠模板兼容**：将控制器布局临时切为「键盘（WASD）与鼠标」模板（模拟未手调模板的新用户）：
  - [ ] 方向/WASD/Enter/Esc 仍可完整操作所有卡片，顶部 `Keyboard` 或 `Pointer/Touch` 计数递增，界面无死锁
- [ ] **触屏单指点击**：直接手指点击 `Windows 11`、`Clear Event Log` 等卡片：
  - [ ] 焦点准确跳转并触发确认，`Pointer/Touch` 计数递增（若未响应，记录并切换 Steam 每应用触屏模式或触发 X11/evdev 触屏补丁评审）
- [ ] **Steam 覆盖层与切后台恢复**：
  - [ ] 按 `Steam` 键打开左侧主菜单、按 `...` 键打开快捷设置面板，再关闭返回 PoC 界面
  - [ ] 画面无黑屏、无冻结、无 Vulkan Swapchain 死锁，返回后手柄与触屏继续正常响应
- [ ] **正常退出无残留**：
  - [ ] 通过手柄 `Start` 键，或将焦点移至 `Exit PoC` 按 `A`（或手指直接点 `Exit PoC`），应用干净退出返回 Steam 库，无卡死在「正在退出」状态
- [ ] **（可选）排障对比**：若上述呈现或切后台出现异常，在 Steam 启动选项添加 `DISABLE_GAMESCOPE_WSI=1 %command%` 复测并记录差异。

---

## 3. 门禁评审结论模板

> 当前自动化冒烟状态：**Desktop Mode（Wayland / X11）与嵌套 Gamescope（3A/3B/3C）均已实测通过，无阻塞项**；待完成第 2 节真机独立 Game Mode 人工勾选后，在此锁定最终门禁结论。

- **实测机型**：`[ ] Steam Deck OLED (Galileo)` / `[ ] Steam Deck LCD (Jupiter)`
- **SteamOS 版本**：`________________`
- **最终门禁结论**：
  - `[ ] PASS（通过）`：Game Mode 渲染、1280×800 清晰度、原生 `gilrs` 手柄与键鼠/触屏三模、覆盖层切换及退出均正常 → **正式解除后续 UI 工单（#12、#13）门禁**。
  - `[ ] PASS WITH WORKAROUND（附缓解方案通过）`：例如仅需特定环境变量或补充触屏/XInput2 处理即可闭环 → 记录具体缓解措施后解除 #12 门禁：
    - 缓解说明：`________________________________________________`
  - `[ ] BLOCKED（受阻，触发 ADR-0003 / ADR-0008 Plan B 评审）`：存在上游 `gpui-fast` 或 Gamescope 不可绕过的渲染/交互阻塞 → 附下述证据并暂停 #12，启动替代 GUI 技术栈评审：
    - 复现步骤与现象：`________________________________________________`
    - `DISABLE_GAMESCOPE_WSI=1` 对比结果：`________________________________________________`
    - 根因定位与 Plan B 建议：`________________________________________________`
