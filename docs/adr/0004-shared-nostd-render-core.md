# 抽离 no_std+alloc 共享渲染核实现双端像素级主题预览

将布局计算、矢量/位图绘制、字体与图标合成抽离为独立的纯 Rust `no_std + alloc` **共享渲染核（Shared Render Core）**（`crates/boot-render`），统一输出标准预乘 RGBA8888 帧缓冲；**引导管理器（Boot Manager）** 在 UEFI 阶段仅负责按面板物理方向（Steam Deck 竖屏 800×1280 旋转或外接显示器横屏直出）写入 GOP 帧缓冲，**宿主管理器（Companion Manager）** 在 `gpui-fast` 中直接将该帧缓冲作为纹理展示。

**Milestone 0 后端锁定结论（工单 #3）**：在完成 `vello_cpu 0.5.0` 与 `tiny-skia 0.12.0` 的双目标（`x86_64-unknown-uefi` 软浮点 + `x86_64-unknown-linux-gnu`）编译、PE 体积、单核耗时与 QEMU/OVMF 1280×800 GOP 逐像素截屏实测对比后（详见 [render-backend-benchmark.md](../milestone-0/render-backend-benchmark.md)），正式锁定 **`tiny-skia 0.12.0`（`default-features = false, features = ["no-std-float"]`）** 为生产默认渲染后端（`boot_render::LOCKED_BACKEND`）。在 `boot-render` 内仍保留可选特性 `backend-vello-cpu` 与复现脚本 `scripts/bench-render.sh` 以便持续审计，但生产构建与默认特性不再依赖 `vello_cpu`。

## Considered Options

- **`tiny-skia 0.12.0`（`no-std-float` + `libm`）—— 已锁定**：
  - 在标准稳定版 `rustc 1.101.0` `x86_64-unknown-uefi`（`-mmx,-sse,+soft-float`）下零额外 `RUSTFLAGS`、零警告、零 future-incompat 风险直接编译通过；依赖仅 ~8 个纯叶节点 crate 且与 `gpui-fast` 复用同一主版本。
  - 实测 PE 体积更小：LTO+strip 后 `render-bench.efi` 为 `667.0 KiB`（相对 `31.0 KiB` 基线增量 `+636.0 KiB`，比 `vello_cpu` 小 `203.5 KiB`）。
  - 实测跨端字节级一致：UEFI 标量软浮点、宿主 `no-std-float`、宿主 `std+simd`（与 `gpui-fast` 特性统一）三者 1280×800 RGBA SHA-256 完全一致，QEMU/OVMF 1280×800 GOP `screendump` 与宿主逐像素比对 `0 / 1,024,000` 差异；视觉抗锯齿质量与 `vello_cpu` 等效（`98.99%` 像素单通道差 ≤ 1）。
  - 权衡点：在 UEFI 软浮点下全屏 `LinearGradient` 触发 `highp` 软件浮点管线，冷启动首帧 `315.9 ms`、无缓存 2 卡片局部重绘 `114.0 ms`（宿主 `std+simd` 下分别为 `12.1 ms` 与 `6.5 ms`）。可通过在 #7/#13 缓存静态背景层与采用 ADR-0006 预烘焙 QOI 背景消除交互态全屏渐变重算。
- **`vello_cpu 0.5.0`（`libm` + `u8_pipeline`）—— 暂不采用**：
  - 凭借 `u8_pipeline` 整数查找表光栅化，在 UEFI 软浮点下性能优异（首帧 `81.0 ms`、局部重绘 `33.8 ms`，且经 QEMU/OVMF 验证同样可实现 `0 / 1,024,000` 像素一致）。
  - **否决原因**：在标准稳定版 `x86_64-unknown-uefi` 上默认触发 **LLVM 代码生成崩溃**（`rustc-LLVM ERROR: Do not know how to split the result of this operator!`）；即使附加 4 个未公开 `disable_dispatch_*` cfg 绕过，其传递依赖 `fearless_simd 1.4.0`、`vello_common 0.5.0` 与 `vello_cpu 0.5.0` 仍全部触发 **`x86_softfloat_sse`（`rust-lang/rust#117938`）future-incompat 警告**，未来稳定版 Rust 升级将直接变为硬编译错误；此外 LTO+strip `.efi` 体积达 `870.5 KiB`（`+839.5 KiB`），且引入 ~32 个额外依赖 crate。
- **纯手写简化像素 blitter**：二进制最小，但抗锯齿圆角、渐变、阴影与 SVG 矢量图标表现力弱且长期维护图形算法成本高；仅作为评估 `vello_cpu`/`tiny-skia` 均超体积或耗时预算时的退路（当前已无需退回）。
- **UEFI 端自绘 GOP + `gpui-fast` 端用原生组件近似模拟预览**：预览交互灵活性高，但需维护两套布局与排版实现，字体度量、800p 间距与色彩几乎必然与真机出现偏差。
- **仅做固定坐标位图贴图主题**：开发量最小，但丧失自定义排版与多分辨率自适应能力。

## Consequences

- `boot-render` 默认仅启用 `backend-tiny-skia`，使 **引导管理器（Boot Manager）** 的 `.efi` 体积增量控制在 `~636 KiB`（LTO+strip）且全程保持标准稳定版 Rust 2024 零特殊编译参数、零未来不兼容风险。
- 宿主端即便与 `gpui-fast` 发生 `tiny-skia` `std + simd` 特性统一，预览帧缓冲仍与 UEFI 软浮点真机输出保持 100% 逐字节一致，支持无需重启真机的自动化截图快照回归测试（覆盖 800×1280 竖屏与 1080p/4K 外接屏布局）。
- 后续工单 #7 与 #13 在设计 **引导管理器（Boot Manager）** 与 **主题包（Theme Bundle）** 渲染循环时，应避免在交互态高频逐像素重算大面积 `LinearGradient`（优先缓存静态背景层或复用预烘焙 QOI 底图），确保单核软浮点下的流畅手柄导航体验。
- `boot-render` 内部通过 `VectorPainter` 抽象隔离了场景绘制与底层光栅器；若上游 `fearless_simd` 未来彻底修复软浮点 x86 目标编译崩溃与 `rust-lang/rust#117938` 硬错误风险，可在不破坏上层契约的前提下重新评估启用 `vello_cpu`。
