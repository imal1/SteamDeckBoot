# Milestone 0：实机 UEFI 硬件协议与屏幕方向探测清单（`uefi-probe.efi`）

本文档用于配合只读探测工具 `uefi-probe.efi`（Ticket #2 / ADR-0008 Milestone 0 门禁 1），在 **Steam Deck LCD (Jupiter)**、**Steam Deck OLED (Galileo)** 与 **外接显示器** 上采集实机证据，从而无猜测地锁定后续工单（#5 / #7）的面板默认旋转角度与 UEFI 阶段输入策略。

## 1. 安全边界（严格只读）

`uefi-probe.efi` 在设计上严格满足以下零破坏保证：

- **零 NVRAM 写入**：不调用 `SetVariable`，不改动任何 **固件启动项（Firmware Boot Entry）** 或 `BootOrder`。
- **零磁盘写入**：不挂载也不写入 **宿主 ESP（Host ESP）**、**A/B 槽位 EFI（A/B Slot EFI）** 或外置存储分区。
- **不断开固件驱动**：探测 `GraphicsOutput`、`Input` / `InputEx`、`Pointer`、`AbsolutePointer` 与 `UsbIo` 全部采用只读 `OpenProtocolAttributes::GetProtocol`，绝不调用 `open_protocol_exclusive` 导致固件 USB/控制台驱动掉线。

## 2. 编译与拷贝至外置 FAT32 介质

在构建环境编译 **交互模式** Release 镜像（**不要**开启 `smoke-shutdown` 特性，否则启动后会自动关机）：

```bash
cargo build --target x86_64-unknown-uefi -p uefi-probe --release
```

产物位于：`target/x86_64-unknown-uefi/release/uefi-probe.efi`。

准备一块 FAT32 格式的 U 盘（或带 FAT32 分区的 microSD 卡）：

1. 在该 FAT32 分区创建目录 `/EFI/deckboot-probe/`。
2. 将 `uefi-probe.efi` 复制为 `/EFI/deckboot-probe/uefi-probe.efi`。
3. 安全弹出介质；**无需**改动 Steam Deck 内置 SSD 的任何分区。

## 3. 通过 Steam Deck 固件 Boot From File 启动

1. 将 Steam Deck 完全关机，插入上述 FAT32 U 盘（如需测试键盘/外接屏，可同时连接 USB-C 扩展坞）。
2. 按住 **音量减（Volume -）** 键不放，短按 **电源键（Power）**，听到提示音后松手进入固件 Boot Manager。
3. 若出现引导菜单，按提示进入 **Boot From File**（或先进入 **EFI Utility / Setup Utility** -> **Boot From File**）。
4. 选中外置 U 盘对应的 FAT 分区 -> 进入 `EFI` -> `deckboot-probe` -> 选中 `uefi-probe.efi` 回车启动。
5. 观察屏幕呈现的四角方向样张与中央信息面板，并逐一测试机身按键、触屏与外接外设的实时回显。
6. **退出方式**：按下外接键盘 `ESC` 或 `Q` 键（若机身按键已被固件映射为 `ESC` 同样生效），程序将返回 `Status::SUCCESS` 回到固件菜单；若无可用退出键，长按电源键关机即可（因严格只读，断电不会影响任何内置存储分区或启动顺序）。
7. 重启验证原生 SteamOS 固件启动项（Firmware Boot Entry）与 `BootOrder` 保持完全不变。

## 4. 屏幕旋转角判读指南

程序会在激活的 GOP 帧缓冲上绘制四个高对比度角标与四条带方向文字的边栏：

| 屏幕视觉特征（手持横向正常观看时） | 物理左上角色块 | 屏幕正立显示的边栏文字 | T7 需采用的逻辑→原始旋转 |
| --- | --- | --- | --- |
| 原始 GOP 即为横屏正立 | **红 `TL (0,0)`** | 顶边 `^ 0 DEG UPRIGHT ^` | `Rotation::Deg0`（0°） |
| 原始竖屏需顺时针旋转 90° | **绿 `TR (W,0)`** | 顶边 `^ 90 CW UPRIGHT ^` | `Rotation::Deg90Cw`（90° CW） |
| 原始画面倒置 180° | **黄 `BR (W,H)`** | 顶边 `^ 180 UPRIGHT ^` | `Rotation::Deg180`（180°） |
| 原始竖屏需顺时针旋转 270°（逆时针 90°） | **蓝 `BL (0,H)`** | 顶边 `^ 270 CW UPRIGHT ^` | `Rotation::Deg270Cw`（270° CW） |

> 只需肉眼确认 **哪一条边栏文字完全正立** 以及 **物理左上角是什么颜色**，即可 100% 无歧义确定旋转方向，避免正负号混淆。

## 5. 实机测试记录表

### 5.1 设备与显示信息（SMBIOS + GOP + 面板方向）

| 场景 | SMBIOS (`manufacturer / product / version`) | GOP 激活模式 (`WxH / stride / fmt`) | 可用 GOP 模式数 & 列表摘要 | EDID (`MFG:PID / pref`) | 物理左上角色块 | 正立边栏 (`0/90CW/180/270CW`) |
| --- | --- | --- | --- | --- | --- | --- |
| Steam Deck LCD (Jupiter) 内屏 | `待测` | `待测` | `待测` | `待测` | `待测` | `待测` |
| Steam Deck OLED (Galileo) 内屏 | `待测` | `待测` | `待测` | `待测` | `待测` | `待测` |
| 外接显示器（Dock HDMI/DP） | `待测` | `待测` | `待测` | `待测` | `待测` | `待测` |

### 5.2 固件原生输入协议实测回显

逐一操作下表控件，记录 `LIVE INPUT ECHO` 区域是否出现回显、所属协议（`Input` / `InputEx` / `Pointer` / `AbsPointer`）与具体键码/坐标：

| 物理操作 | LCD (Jupiter) 回显与协议 | OLED (Galileo) 回显与协议 | 备注（是否触发重复/偏移） |
| --- | --- | --- | --- |
| 十字键 上 / 下 / 左 / 右 | `待测` | `待测` | |
| A / B / X / Y | `待测` | `待测` | |
| 左摇杆 / 右摇杆 | `待测` | `待测` | |
| 左触控板 / 右触控板 / 按压 | `待测` | `待测` | |
| 音量 + / 音量 - | `待测` | `待测` | |
| Steam 键 / `...` (QAM) 键 | `待测` | `待测` | |
| 触屏点击 & 拖动（记录四角坐标与 `%`） | `待测` | `待测` | 确认坐标是否随原始竖屏未旋转 |
| 外接 USB 键盘（方向键 / Enter / ESC / Q） | `待测` | `待测` | 确认 `ESC`/`Q` 干净返回固件菜单 |

### 5.3 USB 接口枚举清单（重点关注 Valve `28DE:1205` 与 HID `03`）

抄录或拍照记录屏幕与串口输出的 `[USB]` 清单：

- 检测到 USB 接口总数：`____`（其中 `Valve 28DE`：`____`，`HID 03`：`____`）
- 内置控制器条目（`VID:PID`、`if=`、`cls=xx/xx/xx`、端点 `epXX:INT(xxB)`）：
  - `待测`
  - `待测`
- 其他值得注意的 USB 输入设备（触屏、扩展坞键鼠等）：
  - `待测`

## 6. 交付给 #7 的定型结论模板

完成实机探测后，在此勾选锁定结论并同步至 Ticket #7：

- [ ] **LCD (Jupiter) 默认旋转角**：`Deg0` / `Deg90Cw` / `Deg180` / `Deg270Cw`
- [ ] **OLED (Galileo) 默认旋转角**：`Deg0` / `Deg90Cw` / `Deg180` / `Deg270Cw`
- [ ] **外接横屏自动判定规则**：GOP `width >= height` 时采用 `Deg0`，内屏 `800x1280` 结合 SMBIOS 机型采用上表锁定角度
- [ ] **UEFI 阶段导航输入策略**：
  - [ ] 固件原生 `SimpleTextInput` / `SimpleTextInputEx` 已稳定覆盖机身方向键 + 确认键（无需自写 USB HID 轮询）
  - [ ] 固件原生缺失机身导航键，T7 需基于实测 `28DE:1205` 接口与中断端点补齐最小化 USB HID 控制器轮询
  - [ ] `AbsolutePointer` 触屏坐标映射是否需要同面板旋转角做坐标变换：`是 / 否 / 无原生触屏协议`
