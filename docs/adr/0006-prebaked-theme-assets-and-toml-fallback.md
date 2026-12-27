# 预烘焙主题资产与可降级版本化 TOML 配置

**引导管理器（Boot Manager）** 使用带版本号的 TOML 配置文件，图像与多语言字体则由 **宿主管理器（Companion Manager）** 在保存应用时预编译为 **主题包（Theme Bundle）**（预处理为轻量高速解码的 QOI 图像 + 按当前语言与目标名称烘焙的紧凑字形图集）落盘至 `/esp/EFI/deckboot/`；任意配置或资产解析失败时，UEFI 端无条件降级为内置 ASCII 应急界面并呈现自动扫描列表。这是因为 Steam Deck 的 **宿主 ESP（Host ESP）** 仅 256MB 且需与多系统共享，直接存放 8–20MB 中文字体并在 `no_std` UEFI 运行时解码 TTF/PNG 会大幅拖慢冷启动并扩大攻击面与故障面。

## Considered Options

- **UEFI 端直接解码 PNG 与 TTF 字体**：允许脱离宿主工具手改任意中文文本，但显著增加二进制体积、ESP 空间占用与冷启动首帧耗时。
- **v1 仅支持内置英文 ASCII 位图字体**：最易落地，但牺牲中文与多语言界面支持。

## Consequences

- **引导管理器（Boot Manager）** 必须内置零外部依赖的 ASCII 应急字体与兜底扫描界面，确保任何配置文件损坏都不会导致无法开机。
- 用户若在脱离 **宿主管理器（Companion Manager）** 时手工编辑 TOML 并新增未烘焙字符，缺失字形需安全回退为占位符或 ASCII 标识而不崩溃。
