# 抽离 no_std+alloc 共享渲染核实现双端像素级主题预览

将布局计算、矢量/位图绘制、字体与图标合成抽离为独立的纯 Rust `no_std + alloc` **共享渲染核（Shared Render Core）**，统一输出标准 RGBA 帧缓冲；**引导管理器（Boot Manager）** 在 UEFI 阶段仅负责按面板物理方向（Steam Deck 竖屏 800×1280 旋转或外接显示器横屏直出）写入 GOP 帧缓冲，**宿主管理器（Companion Manager）** 在 `gpui-fast` 中直接将该帧缓冲作为纹理展示。2D 矢量光栅引擎优先在 Milestone 0 对比评估 **`vello_cpu`**（Linebender Sparse Strips `no_std + libm` 引擎）与 **`tiny-skia`**（`no_std-float + libm`）在单核 UEFI 下的帧耗时与二进制体积后择一锁定，使 UEFI 端也能原生渲染抗锯齿圆角卡片、渐变与矢量图标，同时从根源消除桌面预览与真机显示漂移。

## Considered Options

- **纯手写简化像素 blitter**：二进制最小，但抗锯齿圆角、渐变、阴影与 SVG 矢量图标表现力弱且长期维护图形算法成本高；仅作为评估 `vello_cpu`/`tiny-skia` 均超体积或耗时预算时的退路。
- **UEFI 端自绘 GOP + `gpui-fast` 端用原生组件近似模拟预览**：预览交互灵活性高，但需维护两套布局与排版实现，字体度量、800p 间距与色彩几乎必然与真机出现偏差。
- **仅做固定坐标位图贴图主题**：开发量最小，但丧失自定义排版与多分辨率自适应能力。

## Consequences

- 主题能力边界受限于单核 CPU 软件光栅化性能与 `.efi` 体积预算，Milestone 0 需用真机与基准实测 `vello_cpu` 与 `tiny-skia` 在 1280×800 场景下的首帧渲染时间与 PE 体积后再锁定实现。
- 支持同一套光栅化输出直接做截图快照测试，无需频繁重启真机即可回归验证 800×1280 竖屏与 1080p/4K 外接屏布局。
