# Milestone 0 门禁 2：共享渲染核 `tiny-skia` 与 `vello_cpu` 基准对比报告

本报告记录工单 #3（ADR-0004）在 **共享渲染核（Shared Render Core）**（`crates/boot-render`，`#![no_std]` + `extern crate alloc` + `libm`）中对 `tiny-skia 0.12.0` 与 `vello_cpu 0.5.0` 的实测对比结果，并给出最终锁定的 2D 软件光栅化后端结论。

## 1. 测试环境与复现命令

| 项目 | 实测配置 |
| --- | --- |
| 宿主平台 | Steam Deck OLED（AMD Zen 2 APU，TSC ~2.80 GHz，SteamOS 3.10.3 `x86_64`） |
| Rust 工具链 | `rustc 1.101.0`（Rust 2024 Edition），双目标 `x86_64-unknown-linux-gnu` 与 `x86_64-unknown-uefi` |
| UEFI 仿真环境 | `qemu-system-x86_64 11.2.0`（`-machine q35,accel=kvm:tcg -smp 1 -m 256M -device bochs-display,xres=1280,yres=800`）+ OVMF (`edk2-x86_64-code.fd`) |
| 候选版本与特性 | `tiny-skia 0.12.0` (`default-features = false, features = ["no-std-float"]`) vs `vello_cpu 0.5.0` (`default-features = false, features = ["libm", "u8_pipeline"]`) |
| 基准场景 | `BootMenuScene::milestone0_benchmark()`：1280×800 典型 **引导管理器（Boot Manager）** 界面，含对角线性渐变背景与 3 个半透明氛围圆、头部徽标与倒计时胶囊、4 张圆角 **引导目标（Boot Target）** 卡片（选中卡含双层抗锯齿高亮光晕 + 线性渐变填充 + 描边 + 左侧指示条，未选中卡含半透明底与描边）、4 个不同矢量图标（SteamOS / Windows / Linux UKI / Firmware Setup）、标题/副标题/介质标签文本占位块以及底部按键提示栏 |
| 复现脚本 | `./scripts/bench-render.sh --iterations 25`（自动完成 PE 体积采集、宿主单核计时、QEMU/OVMF 单核计时、QMP `screendump` 截屏与双端逐字节/逐像素校验） |

## 2. `x86_64-unknown-uefi` 工具链与软浮点兼容性实测

`x86_64-unknown-uefi` 默认目标规范开启 `-mmx,-sse,+soft-float`（`RustcAbi::Softfloat`），这对两个候选后端产生决定性差异：

| 检查项 | `tiny-skia 0.12.0` (`no-std-float`) | `vello_cpu 0.5.0` (`libm, u8_pipeline`) |
| --- | --- | --- |
| 默认稳定版 `cargo build --target x86_64-unknown-uefi --release` | **开箱直接通过**，零额外 `RUSTFLAGS`，零警告 | **LLVM 代码生成崩溃**：`rustc-LLVM ERROR: Do not know how to split the result of this operator!`（`fearless_simd 1.4.0` `dispatch!` 展开了 SSE2/SSE4.2/AVX2/AVX512 内核） |
| 绕过所需的额外编译参数 | 无 | 必须附加 4 个未公开文档化的 `RUSTFLAGS`：`--cfg disable_dispatch_sse2 --cfg disable_dispatch_sse4_2 --cfg disable_dispatch_avx2 --cfg disable_dispatch_avx512` |
| 未来 Rust 版本兼容性（`cargo report future-incompatibilities`） | **零 future-incompat 警告**（crate 内无任何 `#[target_feature(enable = "sse*")]`） | **3 个 crate 触发 `x86_softfloat_sse`（`rust-lang/rust#117938`）**：`fearless_simd v1.4.0`、`vello_common v0.5.0`、`vello_cpu v0.5.0`——明确标注 *"will become a hard error in a future release"*（即便启用全部 4 个 `disable_dispatch_*` cfg，`fearless_simd/src/generated/{sse2,sse4_2,avx2,avx512}.rs` 仍按 `target_arch = "x86_64"` 无条件编译） |
| UEFI 侧依赖规模 | ~8 个纯叶节点 crate，无 proc-macro | ~26–32 个 crate，含 3 个 proc-macro crate（`fearless_simd_macros`、`bytemuck_derive`、`thiserror-impl`） |
| 与 `gpui-fast` 宿主依赖重合度 | `gpui-fast 0.1.24` / `gpui-fast-wgpu` 已依赖 `tiny-skia 0.12` 与 `tiny-skia-path 0.12`（零重复引擎） | 无重合（额外引入整套 Linebender 依赖树） |

## 3. PE `.efi` 二进制体积实测

使用同一份 `crates/deckboot-efi/src/bin/render_bench.rs`（含 UEFI GOP 1280×800 模式切换、TSC 计时器、`FrameSurface`、`BootMenuScene` 与 `sha256`）测量无渲染后端基线（`--features render-bench`）对比分别接入单一后端的 `.efi` 最终体积：

| 构建模式 | 基线 `render-bench.efi` | `+ tiny-skia`（相对基线增量） | `+ vello_cpu`（相对基线增量） | 体积差（`tiny-skia` vs `vello_cpu`） |
| --- | ---: | ---: | ---: | ---: |
| 标准 `--release` | `37,376 B` (`36.5 KiB`) | **`689,664 B` (`673.5 KiB`, `+637.0 KiB`)** | `774,656 B` (`756.5 KiB`, `+720.0 KiB`) | `tiny-skia` 小 **`83.0 KiB`** |
| `--release` + `LTO=fat` + `codegen-units=1` + `strip=symbols` | `31,744 B` (`31.0 KiB`) | **`683,008 B` (`667.0 KiB`, `+636.0 KiB`)** | `891,392 B` (`870.5 KiB`, `+839.5 KiB`) | `tiny-skia` 小 **`203.5 KiB`** |

> 注：在 `LTO=fat` 下 `vello_cpu` 因跨 crate 内联膨胀了 `+114 KiB`，而 `tiny-skia` 缩小至 `667.0 KiB`（远低于 256 MB 共享 **宿主 ESP（Host ESP）** 预算）。

## 4. 单核渲染耗时实测（1280×800）

### 4.1 UEFI 阶段（QEMU/OVMF KVM `-smp 1`，`x86_64-unknown-uefi` 软浮点，TSC ≈ 2,800,600 ticks/ms）

| 指标（单核 UEFI） | `tiny-skia 0.12.0` (`no-std-float`) | `vello_cpu 0.5.0` (`libm, u8_pipeline` + `disable_dispatch_*`) |
| --- | ---: | ---: |
| 冷启动首帧全屏渲染（1280×800） | `315.92 ms` | **`81.02 ms`** |
| 热态全屏渲染（5 次中位数 / 最小值） | `313.86 ms` / `312.60 ms` | **`82.98 ms` / `79.22 ms`** |
| 交互局部重绘（选中项切换，2 张卡片脏区，中位数 / 最小值） | `114.05 ms` / `112.71 ms` | **`33.75 ms` / `32.79 ms`** |
| GOP 1280×800 `BufferToVideo` 呈现耗时 | `2.02 ms` | `2.09 ms` |

### 4.2 宿主端（SteamOS `x86_64-unknown-linux-gnu`，单线程，25 次迭代）

| 指标（单核宿主） | `tiny-skia` (`no-std-float` 纯标量) | `tiny-skia` (`std + simd`，与 `gpui-fast` 特性统一) | `vello_cpu` (`libm, u8_pipeline`，宿主自动 SSE2) |
| --- | ---: | ---: | ---: |
| 冷启动首帧全屏渲染 | `18.71 ms` | `13.36 ms` | **`4.16 ms`** |
| 热态全屏渲染（中位数 / 最小值） | `17.34 ms` / `17.09 ms` | `12.14 ms` / `12.01 ms` | **`2.74 ms` / `2.68 ms`** |
| 交互局部重绘（2 张卡片，中位数 / 最小值） | `7.09 ms` / `6.78 ms` | `6.51 ms` / `6.28 ms` | **`1.17 ms` / `1.12 ms`** |

### 4.3 `tiny-skia` UEFI 软浮点耗时根因与后续优化路径

分析 `tiny-skia 0.12.0` 的 `src/pipeline/mod.rs` 可明确定位耗时差距原因：
- `tiny-skia` 的纯色填充、抗锯齿圆角/圆形与 `SourceOver` 混合全部走 `lowp` 整数（`u16`）管线，在软浮点 UEFI 下开销极低；
- 但 `LinearGradient` 仅存在 `highp`（逐像素 `f32x4`）管线实现，在 `-sse,+soft-float` 目标上对全屏 1280×800（1,024,000 像素）+ 选中卡（126,208 像素）逐像素触发大量软件浮点模拟（`__addsf3`/`__mulsf3`），成为约 75% 耗时的来源；
- 而 `vello_cpu` 的 `u8_pipeline` 将渐变预采样为 1D 查表 LUT 并以 `u8/u16` 整数完成精细光栅化，因此软浮点下快约 3.4–3.9×。

这一根因对 DeckBoot 后续工单（#7、#13）给出清晰、低成本的优化路径：
1. **冷启动首帧 `~316 ms` 完全可接受**（UEFI POST 阶段耗时 2–5 秒，首帧 < 0.35 秒几乎无感知）；
2. **静态背景缓存 + ADR-0006 预烘焙 QOI 背景**：**引导管理器（Boot Manager）** 首次绘制后缓存静态背景层（或直接解码预烘焙 QOI 背景图），交互切换 **引导目标（Boot Target）** 时无需对 281,600 像素重复执行 `highp` 软浮点 `LinearGradient`，仅需 `memcpy` 恢复两块卡片脏区底图 + 重绘两张卡片，即可将 UEFI 交互局部重绘压缩至 ~40–50 ms 级（20+ FPS 流畅交互）。

## 5. 双端字节级一致与 QEMU/OVMF 逐像素截屏验证

两个候选引擎均通过全部一致性门禁（验证结果由 `./scripts/bench-render.sh` 实测输出）：

| 后端 | 全屏 1280×800 RGBA SHA-256（4,096,000 B） | 局部重绘 `select1` RGBA SHA-256 | UEFI vs 宿主 SHA-256 | 宿主 `std+simd` vs UEFI 标量 SHA-256 | QEMU/OVMF 1280×800 QMP `screendump` vs 宿主逐像素比对 |
| --- | --- | --- | --- | --- | --- |
| `tiny-skia` | `82b48a6e9ec8b657fea208ef3b154e1cf9deac4c525984aa40f7809e7352e682` | `11bff77639726a223b6a0dcc0ef6d6b7158a4f9cf647b4ad48be3098be6e8442` | **完全一致**（全屏 & 局部） | **完全一致**（`gpui-fast` 特性统一后零漂移） | **0 / 1,024,000 像素差异**（`max_channel_diff = 0`） |
| `vello_cpu` | `6df1247b933a495208564cde6d115aa94486cb1488efebecfd89a7416ce81ab1` | `38d11cc9008255599d086af283957417792cacee15dbcf02694e221f83abc796` | **完全一致**（全屏 & 局部） | N/A | **0 / 1,024,000 像素差异**（`max_channel_diff = 0`） |

### 视觉抗锯齿质量对比

- 跨后端逐像素统计：`89.29%` 像素完全相同，`98.99%` 像素所有 RGB 通道误差 ≤ 1，`99.17%` ≤ 2，平均单通道绝对误差 `0.1091`，最大单通道误差 `51`（`max_channel_diff=51`，出现在少数高对比度抗锯齿圆角/路径亚像素边缘）；
- 对 1280×800 QEMU GOP 实机截屏及 4× 局部放大（选中卡圆角光晕与 SteamOS 矢量图标）进行人工目视核验，两者圆角边缘、描边与矢量图标的抗锯齿平滑度在肉眼下无明显差异。

## 6. 定型结论（锁定 `tiny-skia`）

综合以上实测证据，**正式锁定 `tiny-skia 0.12.0`（`default-features = false, features = ["no-std-float"]`）作为 DeckBoot 共享渲染核（Shared Render Core）的默认生产后端**，并同步更新 [ADR-0004](../adr/0004-shared-nostd-render-core.md)：

1. **决定性工具链与长期可维护性优势**：`vello_cpu 0.5.0` 在稳定版 `x86_64-unknown-uefi` 上默认直接触发 **LLVM 代码生成崩溃**，即便附加 4 个未公开 `disable_dispatch_*` 编译参数仍会触发即将升级为硬错误的 **`x86_softfloat_sse`（`rust-lang/rust#117938`）**；而 `tiny-skia 0.12.0` 零特殊 `RUSTFLAGS`、零警告、零未来断链风险；
2. **更小的 `.efi` 体积与更洁净的依赖图**：LTO+strip 后比 `vello_cpu` 小 `203.5 KiB`（`667.0 KiB` vs `870.5 KiB`），仅 8 个纯叶节点依赖且与 `gpui-fast` 完全复用同一主版本；
3. **跨目标像素零漂移（含 `gpui-fast` 宿主特性统一）**：已实测验证即使 **宿主管理器（Companion Manager）** 引入 `gpui-fast` 开启 `tiny-skia` 的 `std + simd` 特性，其 1280×800 输出仍与 `x86_64-unknown-uefi` 软浮点标量版本及 QEMU/OVMF GOP 截屏 **100% 逐字节一致**（`0 / 1,024,000` 像素差异），且宿主预览耗时仅 `12.1 ms`（>80 FPS）；
4. **UEFI 交互性能可控**：首帧 `315.9 ms` 满足冷启动预期，且 `boot-render` 内部已保留 `VectorPainter` 隔离层，后续 #7/#13 通过静态背景缓存与 QOI 预烘焙可进一步消除交互态 `highp` 渐变开销；若上游 `fearless_simd` 未来原生修复软浮点 x86 目标编译与 `#117938` 警告，也可在不改动上层场景模型的前提下重新评估。
