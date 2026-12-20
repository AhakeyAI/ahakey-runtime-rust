# Runtime + Tauri Studio 改进清单

> 本页保留 12 月 8 日的核对记录。后续排期请看 [12 月 16 日改进清单](studio-runtime-improvements-2026-12-16.md)。新版已对齐 Runtime 提交，补充了 Voice 接管、实体审批入口和操作记录容量的核对结果。

核对日期：2026-12-08。目标：完整复刻 macOS Studio 的功能和界面，设备、语音、Hook 与后台能力由 Runtime/supervisor 承接。

对照 [迁移交接文档](https://github.com/AhakeyAI/desktop/blob/6768cf5503316178a2f9d0f5b9d765bda4df55be/docs/ahastudio/connect-talk-rust-tauri-migration-2026-12-03.md)，原生基线为 `connect&talk@e25e23fbc58d5b0c67b2ff31269cb85b00befdb3`（macOS 0.2.4 build 624）。当前检查的是 Runtime `33dd974`、Studio `767cb22` **加本地未提交修改**，不代表 GitHub 已发布产物。

## 1. 结论与范围

**继续采用 Runtime 管设备与系统能力、Tauri Studio 管交互的架构。四模式语音初始化已贯通并恢复构建；接下来是旧 Voice 路由迁移、真实 IDE 联动、设备能力与旧版迁移。** 单键、拨杆、亮度、LCD 保存和 AhaType 基础链路已有实现，应继续补剩余行为与实机验收，不重新按“从零开发”排期。

**此前发现的 5 个编译错误已修复，新增初始化的 schema、Tauri 和 Studio 流程已接通。** 当前 Runtime 全量 232 项、Tauri 43 项、前端单元 54 项、Playwright 103 项通过，Clippy 通过。固件和真人验收、当前源码与发布 pin 的同步仍待完成。

“完全复刻”包含功能、状态反馈、数据兼容、界面和安装升级。旧 Agent 的产品职责迁到 Runtime；兼容旧 Hook 入口和数据，界面中的后台状态对应新的 Runtime/supervisor。

优先级沿用迁移文档第 10 节：协议/状态、设备/旧数据、语音/HID、Hooks/后台为 P0；配置/展示及安装/升级为 P1；帮助/诊断为 P2。LCD 保存正确性已提前处理，界面与其余配置仍属于完整交付范围。

## 2. 当前实现与剩余项

| 模块 | 当前代码已有 | 仍要完成 |
| --- | --- | --- |
| 连接与设备状态 | 连续发现、持久设备选择、连接代际、完整固件标识、RSSI、组件局部读回 | 签名能力目录、设备改名、BAS 电量回退、HW1/HW2 与双设备实测 |
| 单键、拨杆、亮度 | 独立草稿、冻结基线、冲突处理、保存核对、查看/修改/结果流程 | 旧固件和断电保持验收，继续对齐其他组件 |
| LCD | CP2 传输、19 个素材位置、三状态编辑、逐槽回执、暂停/恢复、完成态默认图派生 | 展示模式、GIF 自适配、ACR3/4、删除/恢复和完整画布预览 |
| Voice | F18 短长按、Consumer 路由、设备×模式预设、专属 Fn 映射、转写留存与非激活胶囊；固件初始化已有确认、提交、读回和恢复流程 | HW1/HW2 初始化实测、旧 Consumer/Fn/本地偏好迁移、真人语音与焦点验收 |
| AhaType | 登录/注册、资料和额度、总开关、短长按云策略、8 秒回退、订阅/二维码/兑换/切换账号 | 记住登录信息、旧账户导入、真实服务及签名应用验收 |
| AI 工具 | Claude/Codex/Cursor/Kimi 基础事件接入；部分工具逐请求审批 | 入口/配置/宿主绑定回执、Codex/Kimi 原会话策略接管与归还、扩充工具目录 |
| 主界面 | 虚拟键盘、侧栏组件编辑、帮助和权限入口、账户入口 | 原生比例与键盘外观、深色/语言/后台/支持入口、模式/待机检查器与画布模拟 |
| 交付 | 双架构签名、公证、候选构建与安装副本校验流程 | 新 Runtime SHA 入包、旧版升级验收、应用内更新；固件升级 UI 仍未接入 |

代码依据：[设备与能力](../src/ahakey/information.rs)、[组件读取](../src/configuration/selection.rs)、[单键事务](../src/runtime/configuration_transaction.rs)、[拨杆事务](../src/runtime/lever.rs)、[LCD 事务](../src/runtime/oled_edit.rs)、[语音](../src/runtime/voice.rs)、[账户](../src/cloud/mod.rs)、[Studio 组件](../../ahakey-studio/src/features)、[发布流程](../../ahakey-studio/.github/workflows/release.yml)。

## 3. P0 改进包

### P0-0：构建与初始化接口已贯通，发布源码待统一

| 问题 | 代码依据 | 改进与完成标准 |
| --- | --- | --- |
| 初始化编译错误已修复 | [配置分派](../src/runtime/configuration.rs)、[设备命令分派](../src/ahakey/x1/commands.rs)、[初始化连接检查](../src/runtime/voice_initialization.rs) | 已补全 `VoiceInitialization` 三处枚举分支；等待前提取拥有所有权的连接事实。全量测试与 Clippy 通过，后续更改继续保持检查通过。 |
| `voice.initialize` 全链路已贯通 | [IPC 分派](../src/ipc/dispatch.rs)、[初始化实现](../src/runtime/voice_initialization.rs)、[公开 schema](../contracts/runtime-v1/schema.json)、[Tauri 白名单](../../ahakey-studio/src-tauri/src/runtime_session.rs)、[前端类型](../../ahakey-studio/src/runtime/types.ts) | 请求/操作回执 schema、Tauri 白名单与快照、前端类型/调用和确认界面已完成。3 项协议测试、5 项 Runtime/IPC 集成、1 项 Tauri 桥接与 6 项 UI 场景通过；实体设备验收仍待执行。 |
| 当前 Studio 构建脚本与固定 Runtime 提交不匹配 | [版本 pin](../../ahakey-studio/runtime-source.json)、[原生组件构建](../../ahakey-studio/scripts/prepare-native.py)、[发布检出](../../ahakey-studio/.github/workflows/release.yml) | 当前脚本第 38 行编译 `HIDFunctionKeyBridge.swift`，`33dd974` 的 Git 树中没有该文件。先提交并验证完整 Runtime 增量，再更新 Studio 的精确 SHA；以干净检出的两个版本构建双架构候选包，确认 helper、主程序和 Runtime 均来自对应源码。 |

[此前编译日志](/private/tmp/ahakey-improvement-audit-check-2026-12-08.log) 保留了修复前错误，当前验证见第 6 节。发布 pin 不一致是当前工作区提交前必须解决的问题；本次没有运行远端打包，不能把它表述成某次 GitHub Actions 已失败。

### P0-1：收尾 Voice 首次使用与四模式迁移

**最新进度：** `voice.setup` 已能根据真实 K1 路由或旧 `0x96` 全局状态生成四模式宿主方案，保留显式自定义 F18/F19，并在确认时核对连接与方案版本。Studio 已加入四模式表、BLE/HID 关联和权限入口。`prepare/apply/activate` 分别读取方案、保存宿主选择、按原连接启用；最后一步在 Runtime 同一状态锁内复核方案与连接。高级设置仅保留实际编辑字段，避免启用后旧快照再次覆盖。固件初始化现已通过独立 `voice.initialize` 接通；退出旧全局 Consumer 的接管迁移仍待完成。[推导规则](../src/voice/setup.rs)、[宿主保存](../src/runtime/voice_setup.rs)、[旧状态读取](../src/ahakey/x1/readback.rs)、[首次引导](../../ahakey-studio/src/features/voice/VoiceSetupPanel.tsx)。

| 落点 | 具体改进 | 验收标准 |
| --- | --- | --- |
| Studio（本地完成） | 首次引导与高级设置共享操作状态；只保留实际编辑字段，后端启用状态与 HID 更新可见 | 原失败场景已通过：启用后显示新绑定，保存语言草稿不会恢复旧 enabled/HID。迟到和丢失响应分别处理。[状态](../../ahakey-studio/src/features/voice/VoicePanel.tsx) |
| Runtime + Tauri + Studio（本地完成） | `voice.setup` 三阶段契约、受限桥接、事件、权限与重连处理、接口文档 | 5 项 Runtime 首次使用集成、1 项 Tauri 桥接及 10 项 UI 场景通过；旧连接不能启用替换连接，存储失败保留旧配置，保存与启用结果分别反馈，丢响应不自动重放 |
| Runtime + Tauri + Studio（本地完成） | CP2.6 恢复状态守卫、原动作方案、408 字节发布、读回恢复与确认界面已贯通 | 已验证提交前外部修改、切换连接、丢 ACK、重启恢复、IPC 认证、录音互斥和存储失败；四模式读回一致才显示成功。HW1/HW2 初始化与断电保持待实测。[当前实现](../src/ahakey/x1/k1/initialization.rs)、[原生初始化](https://github.com/AhakeyAI/desktop/blob/e25e23fbc58d5b0c67b2ff31269cb85b00befdb3/ahakeyconfig-mac/Sources/Shared/K1RouteInitialization.swift) |
| Runtime + 原生桥接 | 补旧全局 Consumer 转 App 的接管、旧 F18/Fn 兼容和原生偏好导入 | 四模式键位保存并核对后才退出旧全局所有权；显式自定义和云策略保留；本机 Fn 不受实体键盘映射影响。[原生接管](https://github.com/AhakeyAI/desktop/blob/e25e23fbc58d5b0c67b2ff31269cb85b00befdb3/ahakeyconfig-mac/Sources/Shared/ConfirmedVoiceHandoff.swift) |

最终实机验收：首次安装授权后，四模式 Consumer/F18/Fn/自定义动作按选择工作；短按和长按、切模式、断连、重启均无残留录音或按键保持。权限界面能区分输入监控、麦克风、语音识别和辅助功能；系统听写/Siri 设置入口不能被当作已授权证据。

### P0-2：把 Hook 事件升级为真实工具联动

现有安装会保留第三方配置，但“已收到事件”仍按工具名和安装后的事件时间判断；缺入口、配置和真实宿主身份绑定。当前入口在 Studio 应用数据目录，尚未兼容旧 `~/Library/Application Support/AhaKeyConfig/bin/ahakey-hook`。[安装状态](../../ahakey-studio/src-tauri/src/integrations.rs)、[事件判断](../../ahakey-studio/src/features/hooks/ToolConnection.tsx)。

- **Runtime/安装层：** 固定兼容入口；记录安装代际、入口/配置指纹、工具版本和宿主身份。安装、自检、真实事件分别出具回执。升级、换宿主或改配置后重新验证。
- **工具适配层：** 逐请求批准/拒绝继续保留；补 Codex/Kimi 原会话策略的明确授权、原值、最后写入值和持久恢复记录。Codex 下一轮生效、Kimi Desktop 原会话和 CLI 默认策略分别处理；外部接口未支持的能力在 UI 中准确标明。[当前审批范围](../src/hooks.rs)、[逐请求处理](../src/runtime/hooks.rs)。
- **Studio：** 分开显示状态联动、单次审批、原会话控制，以及已安装/等待验证/已验证/需要修复。
- **验收：** 在真实工具宿主产生等待、批准、拒绝、完成事件；退出、断连、卸载及崩溃重启可归还策略，用户外部修改的值不会被旧恢复记录覆盖。先完成四工具，再扩充原生适配目录。

### P0-3：补设备能力、名称与电量

目前完整固件标识来自 `0x9F`，高级能力来自连接内查询；尚无原生的可信签名目录、缓存和目录回退约束。相同营销版本不能代替 HW1/HW2 的完整身份。电量目前来自厂商状态帧，设备改名和标准 BAS 回退缺失。[身份模型](../src/ahakey/information.rs)、[查询](../src/ahakey/x1/catalog.rs)、[电量](../src/ahakey/x1/state.rs)、[公开方法](../src/wire.rs)。

- **Runtime：** 移植签名能力目录及硬件匹配；按完整身份、目录和实际查询共同决定能力。补独立改名操作与结果核对；厂商电量无效/缺失时读取 BAS。
- **Studio：** 显示具体能力缺项、可兼容路径或升级入口。编辑设备、Voice 输入设备和 Hook 绑定保持各自明确身份。
- **验收：** 两台键盘反复切换，名称、模式、RSSI、草稿及回执不串；重连不能继承旧连接的有效性。旧查询不支持时结束该读取，其他可用组件继续工作；迟到 ACK 不推进新请求。

### P0-4：完成原生旧数据、后台和权限迁移

当前 `migrateDescriptions` 只迁移 Tauri 自身旧描述草稿，没有原生 UserDefaults、设备后缀配置、素材、账户、Hook 和后台状态的完整导入器。[现有迁移](../../ahakey-studio/src/features/keymap/model.ts)、[调用](../../ahakey-studio/src/features/keymap/useWorkspace.ts)。

- **存储层：** 保留原文件，记录来源和迁移版本；当前值、草稿、成功基线、素材和回执分别导入。按真实设备身份认领，无法认领的数据进入待认领区。
- **安装/后台层：** 明确旧后台退出、新 Runtime 接管以及稳定签名身份；权限不能用复制配置替代系统授权。
- **Studio：** 展示迁移结果、待认领内容及权限缺项；补 AhaType 记住登录信息和旧账户导入。[当前账户界面](../../ahakey-studio/src/features/ahatype/AhaTypePanel.tsx)。
- **验收：** 旧版升级、重复导入、半途失败重试、同名双设备均不丢失或串用数据；迁移失败仍保留上一版可用的数据。

### P0-5：完成语音与 AhaType 的真实使用验收

本地识别的新旧引擎、按音频区间合并、文稿留存、目标复核和单次回填已有实现。AhaType 已是“本地识别后上传文字整理”，8 秒超时使用原文；账户订阅与兑换也已接通。[识别与合并](../native/macos/AdaptiveNativeSpeechCaptureSession.swift)、[文稿](../src/voice/transcripts.rs)、[输出](../native/macos/SpeechSessionController.swift)、[支付](../src/cloud/payments.rs)。

验收覆盖：长停顿、重复词、连续录音、macOS 26 与旧系统、无输入框复制、跨 App 焦点、真实账户和超时回退。每段只输出一次，迟到结果只进入对应保留文稿；真实额度/会员/认证失败分别显示。代码测试已覆盖基础链路，真人音频与签名安装包尚未验收。

## 4. P1/P2 功能与界面差距

| 改进包 | 当前差距 | 具体完成标准 |
| --- | --- | --- |
| 灯效与四任务展示 | Runtime 有九事件和固定灯效枚举，Studio 只开放亮度 | 动态能力目录、按模式读写、候选预览与离开恢复；LCD/灯条共享 0x98/0x90/0x99/0x9A 会话；四槽任务与终端窗口/标签身份对应。[配置模型](../src/configuration/model.rs)、[面板](../../ahakey-studio/src/features/settings/SettingsPanel.tsx) |
| LCD 素材体验 | 保存链路已有；GIF 目前要求 160×80、100ms、无限循环 | 缩放/抽帧、按能力支持 ACR3/4、删除/恢复、缩略图及素材核对；写素材与应用展示模式分别确认。[编解码](../src/oled/codec.rs)、[编辑器](../../ahakey-studio/src/features/oled/OledPanel.tsx) |
| 待机、设备主题、恢复出厂 | 整机配置模型仅亮度，没有完整 IPC/UI | 关闭/30/60/120 分钟待机、设备 Light/Dark；两步恢复并核对默认值、恢复状态和断电保持，保留本地草稿。[整机字段](../src/configuration/model.rs) |
| 固件升级 | Studio 入口明确“尚未接入” | HW1/HW2 独立 ISP 指引、180 秒等待、签名目录/HEX 校验、保留或清空 DataFlash；分别显示写入、代码校验、重连及运行态核验。[入口](../../ahakey-studio/src/App.tsx) |
| 应用内更新 | 发布流水线已有，应用内检测/下载/安装未接入 | 版本检测、进度、验签、安装、后台交接与失败恢复；录音/写入时先完成或退出当前操作，再切版本。[依赖](../../ahakey-studio/src-tauri/Cargo.toml)、[发布说明](../../ahakey-studio/docs/releasing.md) |
| 工具目录 | 当前主要四工具 | 按原生矩阵补 WorkBuddy、Copilot CLI、Antigravity、OpenCode V1、Cline CLI、Pi、OpenClaw 等，逐工具/宿主标明检测、状态、审批和策略支持。[当前目录](../../ahakey-studio/src-tauri/src/integrations.rs) |
| 帮助、诊断与支持（P2） | 简短中文帮助，未完整复用原生资源 | 中英说明、插图放大、组件 FAQ、分类诊断、GitHub 社区与技术支持；支持按钮可拖动，编辑时隐藏。[帮助](../../ahakey-studio/src/features/workspace/HelpPanel.tsx) |

### 界面要单独验收

此前已对照原生随包帮助截图和 Playwright 主界面截图，本次再次核对了原生布局、Tauri 窗口配置及 CSS。当前键盘仍是平面示意，外壳层次、按键阴影、灯珠形状、拨杆与底部入口尚未达到参考外观。

| 项目 | 原生参考 | 当前 Studio | 改进 |
| --- | --- | --- | --- |
| 最小窗口 | 1180×680 | 900×640 | 统一窗口与同尺寸截图基线 |
| 默认右侧栏 | 390pt | 380px，另有响应式规则 | 对齐默认尺寸及缩放行为 |
| 外观 | 系统浅色/深色 | CSS 固定 light | 补主题变量和系统切换 |
| 键盘画布 | 带外壳、层次、灯珠和按键材质 | 平面组件示意 | 逐部件复刻形状、比例、阴影与选中状态 |
| 顶栏/底栏 | 账户、后台、语言、社区、支持等入口 | 账户已接入，其余部分缺失 | 对齐位置、文案与打开后的页面；后台显示 Runtime 状态 |
| 组件流程 | 查看→修改→写入→继续/完成 | 单键、拨杆、亮度、LCD 已有主要流程 | 补模式/待机等检查器与电源/平台/主题本地模拟；模拟操作不写设备 |

依据：[原生布局](https://github.com/AhakeyAI/desktop/blob/e25e23fbc58d5b0c67b2ff31269cb85b00befdb3/ahakeyconfig-mac/Sources/Views/AhaKeyStudioView.swift#L169)、[原生参考图](https://github.com/AhakeyAI/desktop/blob/e25e23fbc58d5b0c67b2ff31269cb85b00befdb3/ahakeyconfig-mac/Resources/Help/studio-guide-controls.jpg)、[当前窗口](../../ahakey-studio/src-tauri/tauri.conf.json)、[当前样式](../../ahakey-studio/src/App.css)、[当前画布](../../ahakey-studio/src/features/workspace/KeyboardCanvas.tsx)。

## 5. 建议实施顺序与交付门槛

1. **保持已完成的构建与初始化流程：** 编译错误已修复，`voice.initialize` 全链路与专项集成/UI 测试已通过；发布前更新 Runtime pin 并构建匹配的原生组件。
2. **完成 Voice 固件与旧路由迁移：** 宿主首次方案、高级设置同步、专项桥接/UI 和接口文档已有本地验证；CP2.6 初始化已接通，接下来完成旧 Consumer 接管退出与原生偏好导入，再做实体 Voice 验收。
3. **跑通真实 IDE：** 先补固定入口和身份回执，再完成 Codex/Kimi 的授权策略控制与恢复；逐工具验收实体批准/拒绝。
4. **完成设备和旧版迁移：** 签名能力目录、改名/BAS、旧数据导入、后台/权限交接；覆盖双设备和原生版升级。
5. **逐组件复刻：** 灯效/多任务、LCD 维护、待机/主题、恢复出厂、固件升级；同步复刻窗口和画布。每一组件同时验收界面、设备结果与断电保持。
6. **形成可分发候选包：** Runtime 分功能提交并通过检查；Studio 更新精确 Runtime SHA 后提交；生成双架构候选包，核对版本/签名/公证/安装副本，再做真人语音、真实 IDE、旧版升级和逐屏验收。随后完成应用内更新与正式提升。

当前 [runtime-source.json](../../ahakey-studio/runtime-source.json) 仍固定 `33dd97453f916b280e23d3bf1e4f251e3ac855e0`，CI 按此检出 Runtime。**单独重跑 GitHub 打包不会包含这些未提交的 Runtime 增量。** 本次没有提交、推送、安装或发布整包。

每个交付包统一落实到“Runtime 类型/协议 → Tauri 受限命令 → Studio 状态/界面 → 自动验证 → 实机记录”。独立短长按设备绑定、长宏完整读回和部分外部 IDE 控制仍按迁移文档第 11 节的实际固件/宿主能力开放。

## 6. 验证记录与当前状态

### 当前验证：四模式固件初始化

| 检查 | 结果 | 范围 |
| --- | --- | --- |
| Runtime 全量 | **232 通过，0 失败，1 硬件测试忽略** | 新增 3 项协议与 5 项 Runtime/IPC 集成；覆盖原动作保留、确认/去重、提交前变化、丢 COMMIT、重启只读恢复、录音互斥、存储失败、认证和事件 |
| Runtime Clippy 与最终专项 | **all-targets -D warnings 通过；8 项初始化专项通过** | 分块实现按 lint 调整后重新验证专项 |
| Tauri | **39 library + 4 supervisor = 43 通过** | 原方案转发、过期代际拒绝、操作回执进入快照、只读核对的连接回执 |
| 前端单元与构建 | **54 单元通过；TypeScript/Vite 构建通过** | 类型、客户端调用与初始化界面 |
| Playwright | **103 通过** | 新增 6 项初始化场景；修复连接变化意外折叠，核对确认控件与写入按钮截图 |
| 实体设备/真人音频/真实账户/真实 IDE | 未执行 | 实机初始化、断电保持和签名安装包仍待验收 |

当前日志：[Runtime](/private/tmp/ahakey-initialization-runtime-full.log)、[最终专项](/private/tmp/ahakey-initialization-final-targeted.log)、[Clippy](/private/tmp/ahakey-initialization-clippy.log)、[Tauri](/private/tmp/ahakey-initialization-tauri.log)、[单元](/private/tmp/ahakey-initialization-unit.log)、[构建](/private/tmp/ahakey-initialization-build.log)、[UI](/private/tmp/ahakey-initialization-ui-full.log)。

### 最近通过基线：语音固件初始化增量之前

首次使用阶段已复现并修复两处问题：引导启用后高级设置仍持有旧配置；连接通知与 React 刷新之间，旧方案仍可发出启用请求。前者改为字段级草稿，后者由 Runtime `activate` 在同一锁内核对连接/方案再启用。丢失启用响应显示待核对，不误称“未启用”或自动重发。

| 检查 | 结果 | 范围 |
| --- | --- | --- |
| Runtime `cargo test --offline --locked` | **224 通过，0 失败，1 硬件测试忽略** | 首次使用 5 项集成覆盖宿主持久化、已有自定义、旧 Consumer/F19、认证 IPC、事件、启用失败/成功、重连与存储失败 |
| Runtime Clippy | **all-targets -D warnings 通过** | 当时宿主首次使用阶段源码的静态检查 |
| Tauri `cargo test --offline --locked` | **38 library + 4 supervisor = 42 通过** | 新桥接覆盖 prepare/apply/activate、旧代际拒绝、精确 HID 与 voice.changed；格式检查通过 |
| 前端单元与生产构建 | **54 单元通过；TypeScript/Vite 构建通过** | 字段级草稿与新增请求类型可编译 |
| Playwright | **97 通过** | 包含 10 项首次使用场景；已检查引导截图与操作按钮可达性 |
| 原生 Speech | 本次未改动/重跑 | 上一阶段 48 XCTest 与双架构临时 helper 编译/签名结果保留，不代替当前整包验收 |
| 实体设备/真人音频/真实账户/真实 IDE | 本次未执行 | 仍是对应交付包的实机验收项 |

日志：[Runtime](/private/tmp/ahakey-voice-setup-runtime-full.log)、[Clippy](/private/tmp/ahakey-voice-setup-clippy.log)、[Tauri](/private/tmp/ahakey-voice-setup-tauri-full.log)、[单元](/private/tmp/ahakey-voice-setup-unit.log)、[构建](/private/tmp/ahakey-voice-setup-build.log)、[UI](/private/tmp/ahakey-voice-setup-ui-full.log)。历史验证保留在 [复刻进度记录](macos-p0-parity.json)。
