# AhaKey Studio 与 Runtime 改进清单

2026-12-16 · 对照 macOS 0.2.4 build 624 · 面向 Rust Runtime 与 Tauri Studio

**最先解决两件用户能感知的问题。旧键盘切到 AhaType 后，用户要能确认四个模式都能触发录音。连接 Codex 后，用户要能看到具体请求、核对实体键并完成一次审批。** 这两条路径在 Runtime 已有基础，缺口集中在 Studio 入口、跨进程状态和失败恢复。

沿用 Studio → Tauri → Runtime 的架构。Runtime 统一持有 BLE，管理 HID、语音会话、任务和写入凭据。supervisor 管后台生命周期。保留旧版交互、数据与 Hook 入口的兼容性，无需重新安装旧 Agent。

## 核对范围和本次纠偏

| 对象 | 采用的版本 | 本次确认 |
| --- | --- | --- |
| 目标 | [迁移交接第 1–11 节](https://github.com/AhakeyAI/desktop/blob/6768cf5503316178a2f9d0f5b9d765bda4df55be/docs/ahastudio/connect-talk-rust-tauri-migration-2026-12-03.md) · [原生源码与帮助图](https://github.com/AhakeyAI/desktop/tree/e25e23fbc58d5b0c67b2ff31269cb85b00befdb3/ahakeyconfig-mac) | 用固定版本对照功能和界面。下文按第 10 节分级，P0 内按用户影响排序。 |
| Runtime | `9112de55adc072c780e6713354bd8bcba6dedd86` | 已提交四模式接管实现。检查时工作区另有 [schema](../contracts/runtime-v1/schema.json) 增量，新增 7 个 VoiceHandoff 定义与操作回执字段，固定提交中尚缺这部分。 |
| Studio | `81e141d06b1e31e4f6036b4fd0b933384d536b2e` | 本地比本地跟踪的 `origin/main` 多 5 个提交。当前 [Runtime 来源](../../ahakey-studio/runtime-source.json) 与上述 Runtime 提交一致。 |
| 构建 | [原生组件准备](../../ahakey-studio/scripts/prepare-native.py#L38) · [固定版本 HID 桥](https://github.com/AhakeyAI/ahakey-runtime-rust/blob/9112de55adc072c780e6713354bd8bcba6dedd86/native/macos/HIDFunctionKeyBridge.swift) | 12 月 8 日记录的 HID 源文件缺失已解决。发布元数据脚本通过，版本为 0.1.0。当前检查没有生成或发布安装包。 |

文中“已实现”指在当前代码找到可执行路径。“风险”来自静态检查，附带复现条件。测试结果和实机验收分列在末尾。跨仓库源码链接按两个仓库位于同一父目录编写。

## P0 优先处理的六项

| 顺序 | 用户遇到的问题 | 下一步交付 | 通过条件 |
| --- | --- | --- | --- |
| 01 · Voice | 旧键盘仍交给 macOS 听写，Studio 能读出原因，却没有接管入口 | 接通 `voice.handoff`，按设备显示四模式差异、确认和恢复 | 默认保留原方案。确认后读回四个 F18 和接管状态，另做一次真实回填。 |
| 02 · AI 审批 | 能收到 Codex 事件，但用户无法在当前 Studio 核对批准键、选择待批请求 | 在设备信息和拨杆检查器接入按键学习、请求选择、单次决定和工具状态 | 全新安装仅通过 UI 完成一次批准、一次拒绝。并发请求不会串批。 |
| 03 · 协议与恢复 | 慢设备可能被误报超时，长期使用后新写入一直返回忙 | 区分长读与写入，隔离跨设备操作，提供操作记录维护 | 20 秒读回不中断，断连不重写，记录满后能安全恢复写入。 |
| 04 · 设备身份 | 同名双设备、旧固件和同版本不同板型可能让用户误判能力 | 签名能力目录、BLE 与 HID 对应关系、改名核对、电量回退 | 同名 HW1 与 HW2 轮换连接，读值、草稿、按键和审批始终属于正确设备。 |
| 05 · 升级迁移 | 旧草稿、语音偏好、Hook 路径及系统授权缺少统一迁移流程 | 只读盘点、备份、按设备认领、可重试导入和后台交接 | 旧版升级两次结果一致，中断可续，原数据和第三方 Hook 保留。 |
| 06 · 语音体验 | 本地转写、云端整理和实际输入是否成功缺少整包证据 | 在签名应用验收权限、Fn、焦点、文稿、AhaType 降级 | 只回填一次。无焦点可复制，迟到结果不覆盖新会话。 |

### 01　把旧键盘的 Voice 接管做成明确选择

[原生确认界面](https://github.com/AhakeyAI/desktop/blob/e25e23fbc58d5b0c67b2ff31269cb85b00befdb3/ahakeyconfig-mac/Sources/Views/VoiceHandoffSettingsView.swift)把保留当前方案设为默认。当前有三个用途不同的接口，界面应按读回状态引导用户。

| 接口 | 当前实现 | 应向用户说明的作用 |
| --- | --- | --- |
| [voice.setup](../src/runtime/voice_setup.rs) | 已接 [Studio 首次引导](../../ahakey-studio/src/features/voice/VoiceSetupPanel.tsx#L260) | 根据四模式的实际动作保存本机处理方案，选择 HID 后启用。旧全局听写仍归系统。 |
| [voice.initialize](../src/runtime/voice_initialization.rs) | 已接 [四模式初始化](../../ahakey-studio/src/features/voice/VoiceInitializationPanel.tsx) | 符合固件恢复条件时，按现有动作建立 K1 分模式记录。不要借此覆盖已有绑定。 |
| [voice.handoff](../src/runtime/voice_handoff.rs#L266) | [IPC 已分派](../src/ipc/dispatch.rs#L63)，[Tauri 白名单](../../ahakey-studio/src-tauri/src/runtime_session.rs#L189)、[操作模型](../../ahakey-studio/src-tauri/src/runtime_client.rs#L99) 和 [前端调用](../../ahakey-studio/src/runtime/client.ts#L408) 尚缺接管 | 经用户确认，将四个模式的 Voice 切到 F18，最后再让固件退出全局听写。 |

1. **先读。** 显示当前设备、连接、四模式原动作与描述，保留、仅本地、含云端整理三选一。普通单模式修改保留其他模式。启动、重连和查看都不写键盘。
2. **再确认。** 明示四个 Voice 会被覆盖、原值本地备份、当前路径无法一键恢复旧 Consumer。说明短长按策略和 AhaType 总开关会一起改变。仅云端选项要求登录，说明上传的是识别文字。
3. **分阶段写。** 复核连接、所选 HID、权限和基线，准备宿主，写入变化的键位并保存，核对四个动作和原描述，最后切换 `0x96` 并再次读回。沿用 [接管事务](../src/ahakey/x1/handoff.rs)，不要由 WebView 拼装协议帧。
4. **分阶段报结果。** 持久保存 `operationId`，区分本机已准备、键盘部分变更、当前连接已核对和真人转写已验证。丢响应先查原任务，重连只读核对。补认证 IPC、Tauri 回执保留、云端登录和 UI 取消测试。

### 02　让用户在 Studio 里核对实体键并批准一次

**现有入口在新手引导。** [SetupGuide](../../ahakey-studio/src/features/setup/SetupGuide.tsx#L72) 仅在“连接开发工具”步骤显示工具选择器。[ToolConnection](../../ahakey-studio/src/features/hooks/ToolConnection.tsx#L73) 按工具名和安装时间判断收到事件，启用手动联动时写入 `allowAutomatic: false`。当前前端声明了 [请求选择和决定](../../ahakey-studio/src/runtime/client.ts#L297)，没有界面调用这两项。设置拨杆为自动档后，后台还会检查是否授权自动审批。用户只改拨杆绑定无法完成这一步。

| 工具 | 当前代码能处理 | 复刻还需补齐 |
| --- | --- | --- |
| Codex | 状态事件，`PermissionRequest` 单次决定 | 区分 CLI 和 Desktop 宿主。已授权原会话的策略切换从下一轮生效，当前轮保留原值。 |
| Claude Code | 状态事件，`PermissionRequest` 单次决定 | 验证实际执行配置的宿主和工具版本，核对拨杆上下档互换。 |
| Cursor | 状态事件，Shell / MCP 两类执行前请求 | 分开验收两类请求，缺少有效授权时交回工具询问。 |
| Kimi Code | 会话、工具、权限状态及完成事件 | 分清 Desktop 原会话与 CLI 默认策略。对运行中的 TUI 和普通 Work 仅展示已验证的能力。 |

依据见 [事件和单次审批](../src/hooks.rs#L57)、[拨杆复核](../src/runtime/hooks.rs#L133)、[工具安装](../../ahakey-studio/src-tauri/src/integrations.rs#L61) 和 [原生设置图](https://github.com/AhakeyAI/desktop/blob/e25e23fbc58d5b0c67b2ff31269cb85b00befdb3/ahakeyconfig-mac/Resources/Help/help-tour-hooks-add.jpg)。

- **设备信息 → 状态钩子。** 保留引导，增加常驻工具列表。每行分开显示检测到、已安装、入口自检、等待真实回调、已验证和需修复。验证记录绑定工具、可执行入口、配置指纹、宿主及安装代际。换宿主、修复或升级后要求新回执。
- **拨杆 → 当前档位的工具策略。** 自动与手动选项旁显示分工具能力和授权。快捷键、宏、不执行按实际绑定处理。自动批准必须同时具备有效连接、已读回的实际档位、该会话授权和匹配的请求。保留现有默认关闭策略。
- **排查“批准键仍是 F”。** 先读当前实体 Mode 的 Key2 / Key3 动作，再显示 HID 来源、已学习的批准与拒绝键、对应的待审批会话。键位写入与 [监听键学习](../src/hooks.rs#L221) 分开提供。学习只记录收到的 HID usage，不会修改键盘发出的字符。换键需要单独确认写入并读回。
- **请求与恢复。** 绑定后允许选择请求，显示剩余时间、批准本次、拒绝本次、交回工具。当前等待窗口为 60 秒。多请求未选择时忽略按键。断连、超时和授权缺失时交回原流程。原会话控制需记录接管前值与最后写入值，退出或崩溃恢复时保留用户后续修改。

**最低验收**　在干净配置中连接 Codex，验证真实事件，先后批准与拒绝两个无害请求。再用两个并发会话、过期请求、换模式、换宿主、断连重启验证隔离。当前 [UI 测试](../../ahakey-studio/tests/ui/voice-hooks.spec.ts#L313) 注入了模拟事件，仍需实际宿主回执。

### 03　修复容易被正常流程掩盖的状态问题

已有 [分帧与应答匹配](../src/ahakey/x1/notifications/response.rs)、[取消后连接失效与旧 ACK 测试](../src/ahakey/x1/notifications/tests.rs#L293)、[按设备串行执行](../src/runtime/worker.rs) 和 [单组件事务](../src/runtime/configuration_transaction.rs)。优先补以下边界。

| 代码证据 | 风险与触发条件 | 修复和回归用例 |
| --- | --- | --- |
| [Tauri 固定 15 秒](../../ahakey-studio/src-tauri/src/runtime_session.rs#L18)，[初始化准备 25 秒、复核 110 秒](../src/runtime/voice_initialization.rs#L151)，[接管读取 130 秒](../src/runtime/voice_handoff.rs#L166) | 下层正常等待时上层可能已报超时。当前分类还把 `prepare` 等只读操作标为可能写入。[IPC 同连接等待请求完成](../src/ipc/session.rs#L79) 也会延后事件和心跳。 | 长读复用 [异步读取凭据](../../ahakey-studio/src/runtime/componentRead.ts)，按动作区分设备写入与只读核对。测试 20 秒读取、超过 60 秒复核、断线与迟到响应，期间状态事件可达，提交只执行一次。 |
| [操作表上限 128](../src/runtime/operations.rs#L158) · [维护约束](runtime-v1.md) | 终态也占用名额。收到第 129 个不同的写入 ID 时返回通用 `BUSY`，等待不会自动腾出容量。 | 区分设备忙和记录已满，显示可维护状态。对已核对终态提供归档，保留未决任务、备份与防重放记录。验证第 129 个操作、旧 ID 重试、重启后查询。 |
| [按设备检查忙碌](../src/runtime/operations.rs#L155) · [全局语音状态](../src/runtime/state.rs#L78) · [接管准备](../src/runtime/voice_handoff.rs#L208) | 两台设备各自空闲时，接管可能同时修改同一个语音输入和云端总开关。路由在落盘前已改动内存。 | 接管和初始化共用全局互斥，先做相同 ID 去重。用副本存储成功再发布，记录已发生的宿主变化。并发提交 A/B，模拟每处保存失败，核对原配置和重启结果。 |
| [接管结束](../src/runtime/voice_handoff.rs#L390) → [整机失效](../src/runtime/state.rs#L104) → [停用 Hook](../src/hooks.rs#L270) | 完成、只读复核甚至前置检查失败都走整机失效。可能清掉无关读值，停用当前 Hook 并交还待审批请求。 | 连接不变时仅合并或失效受影响的 Voice 字段，保留其他键、亮度和无关审批。真实断连继续停用。分别测基线变化、部分写入、只读核对和断连。 |
| [接管核对](../src/runtime/voice_handoff.rs#L351) · [状态模型](../src/voice/handoff.rs) | 复核能证明键盘值与目标一致。宿主准备失败、HID 更换或权限丢失后，键盘值仍可能一致。 | 成功提示需同时显示当前连接、`hostPrepared`、实际路由和授权。加入“已是 F18 但本机未就绪”用例，允许单独修复宿主。 |

### 04　设备身份与能力

- **已具备**　[完整固件标识和 RSSI](../src/ahakey/information.rs)、[连接时读回](../src/runtime/worker.rs#L244)、按设备保存编辑基线、连接变化后丢弃旧结果。按键、亮度与拨杆已经能单独提交。
- **需补**　[0x9F 查询](../src/ahakey/x1/catalog.rs) 只提供身份，需用可信签名目录结合本次查询判定可用功能。HW1、HW2 同营销版本分开判断。旧协议给兼容写入确认或升级入口，未知能力保持未确认。[厂商电量](../src/ahakey/x1/state.rs) 无有效值时按同一连接的标准 BAS 回退。增加改名命令和结果核对。
- **验收**　同名双设备交换连接顺序，模拟旧 UUID 不可用、延迟 ACK、无电量、目录离线、签名无效和设备改名。名称与缓存不能触发设备认领。HID 关联不明确时让用户按键辨认，确认前不激活语音和审批。

### 05　旧版数据、后台与权限迁移

[Studio 工作区](../../ahakey-studio/src/features/keymap/useWorkspace.ts) 已迁移部分旧前端草稿，[Runtime 恢复](../src/runtime/recovery.rs) 可按稳定 HID 身份恢复部分功能。原生版的 UserDefaults、设备目录及旧 Hook 仍需迁移。

1. 只读列出旧设备 UUID、草稿、成功基线、素材、回执、Voice 及账户偏好。备份后以来源、设备和版本去重导入。无设备身份的内容进入待认领区，无基线的草稿要求再次核对。迁移不触发硬件写入。
2. 兼容旧 `~/Library/Application Support/AhaKeyConfig/bin/ahakey-hook` 与 [当前按工具安装的位置](../../ahakey-studio/src-tauri/src/lib.rs#L129)。先验证入口再切配置，保留用户自定义项和第三方 Hook。旧进程提示重启所属工具。
3. [supervisor](../../ahakey-studio/src-tauri/src/supervisor.rs) 已支持会话内保活和退避。升级时确保后台只有一个连接所有者。按实际签名归属检查输入监控、麦克风、语音识别、辅助功能及适用的终端自动化。打开系统设置后重新探测。
4. 验收首次升级、重复执行、中途失败、回退、关闭 Studio 窗口、主动停止后台和换签名。核对草稿仍可编辑、旧数据仍可用、已停后台不会自行拉起。

### 06　真人语音与 AhaType

[手势和路由](../src/runtime/voice.rs)、[专属 Fn 映射](../native/macos/HIDFunctionKeyBridge.swift)、[本地识别](../native/macos/AdaptiveNativeSpeechCaptureSession.swift)、[非激活胶囊](../native/macos/VoiceStatusHUDController.swift)、[待复制文稿](../src/voice/transcripts.rs) 和 [云端文字整理](../src/cloud/mod.rs) 已有实现。登录、额度、订阅、二维码和兑换已有入口。下一步补旧账号与偏好导入、记住登录选项和以下实测。

| 场景 | 必须观察到的结果 |
| --- | --- |
| 冷启动、短按两次、按住松开、录音中切模式或断连 | 起录有反馈，结束按会话归属处理。连续说话、长停顿和重复词不丢段。旧会话不会停止新录音。 |
| Consumer、F18、设备 Fn/Globe、自定义直发 F19、本机 Fn | 对应系统听写、App 转写或指定快捷键。旧 F18/F19 偏好按原用途迁移。切模式、换设备、退出后只恢复自己修改的 HID 映射。 |
| Codex 输入框、切到别的 App、无输入焦点 | 有目标时只插入一次。失焦时保留在胶囊和 Key1 待复制列表，不把文字写进新窗口。 |
| 登录失效、额度不足、会员到期、云端慢于 8 秒 | 区分原因，回填本地原文，迟到结果不二次回填。只有认证失效要求重新登录。核对总开关与每台设备各模式短长按策略。 |

## P1 配置、展示与交付

| 模块 | 现有基础 | 下一步与验收 |
| --- | --- | --- |
| 按键、宏、拨杆 | [按键验证](../../ahakey-studio/src/features/keymap/model.ts#L310) 与 [拨杆编辑](../../ahakey-studio/src/features/lever/LeverPanel.tsx) 支持动作、描述、快捷键、宏和两档独立设置 | 保持按键宏 49 步 / 98 字节、3 ms 单位和单步 765 ms 上限。验证空动作、未知编码、读回超限、旧固件只有 ACK、断电保持。写一个组件不得提交其他草稿。 |
| 灯条与任务 | [Runtime 灯效命令](../src/ahakey/x1/commands.rs) 已有映射与亮度，[Studio](../../ahakey-studio/src/features/settings/SettingsPanel.tsx) 主要开放亮度 | 补动态灯效目录、分模式事件编辑、临时预览与取消恢复。灯条和 LCD 共用单/多任务模式。先建立本连接展示模式，再发任务帧和心跳。测四槽、窗口/标签识别和重连。仅收到 ACK 不证明画面已切换。 |
| LCD 素材 | [三状态编辑器](../../ahakey-studio/src/features/oled/OledPanel.tsx) 与 [逐槽回执](../src/runtime/oled_edit.rs) 已支持 19 个位置、静图裁剪、暂停和继续 | [多帧 GIF](../src/oled/codec.rs#L45) 当前限 160×80、100 ms、无限循环。补尺寸和帧率适配、默认槽 8 帧及其他槽 12 帧预算、按协商使用 ACR3/4、删除与恢复。分开确认素材写入和展示模式，取消后只续未完成槽。 |
| 模式、待机、设备主题 | [画布模式键](../../ahakey-studio/src/features/workspace/KeyboardCanvas.tsx#L156) 目前切换浏览模式 | 增加模式与待机检查器，支持关闭、30、60、120 分钟及设备 Light/Dark。分别验收设置读回、断电保持、实际休眠和唤醒。主题与本地预览分开保存。 |
| 恢复与固件 | [固件入口](../../ahakey-studio/src/App.tsx#L653) 仍提示未接入 | 二步确认恢复出厂，保留本地草稿，核对默认值与恢复状态。按 HW1/HW2 引导 ISP，180 秒超时可重试。校验签名目录和 HEX，区分保留与清空配置、写入、代码校验和重连后的运行态核验。 |
| 应用更新与安装 | [发布流程](../../ahakey-studio/.github/workflows/release.yml#L82) 已分 arm64 和 x86_64 构建、签名、公证、校验 | 补应用内检查、下载进度、验签安装和后台交接。录音或写入中延后安装。分别验证 Intel 和 Apple 芯片干净安装、覆盖升级、失败恢复，另核对原生通用包目标。 |
| 扩展工具 | 当前目录有四个工具 | 核心四工具回执稳定后，再按原生矩阵扩 WorkBuddy、Copilot CLI、Antigravity、OpenCode V1、Cline CLI、Pi、OpenClaw 本机 Gateway。每个宿主分别标明检测、状态、审批和控制能力。 |

固件长宏完整读回、固件独立短长按绑定、旧协议 GIF 速度与外部工具的原会话控制，按迁移文档第 11 节列出的硬件或宿主支持范围验收。

## 界面复刻与 P2 帮助诊断

对照原生随包帮助图和本次 Playwright 截图。两组图的主题、尺寸、设备和选中内容不同，本次比对布局、入口和交互，像素验收需统一状态后另做。

| 页面 | 原生参考 | 当前 Studio 与改进 |
| --- | --- | --- |
| 主窗口 | [最小 1180×680、右栏 390 pt](https://github.com/AhakeyAI/desktop/blob/e25e23fbc58d5b0c67b2ff31269cb85b00befdb3/ahakeyconfig-mac/Sources/Views/AhaKeyStudioView.swift#L169) | [当前默认 1280×820、最小 900×640](../../ahakey-studio/src-tauri/tauri.conf.json#L19)，[基础右栏 380 px、固定浅色](../../ahakey-studio/src/App.css#L267)。先对齐原生尺寸与系统浅深色，再检验缩放和长文案。 |
| [键盘画布](https://github.com/AhakeyAI/desktop/blob/e25e23fbc58d5b0c67b2ff31269cb85b00befdb3/ahakeyconfig-mac/Resources/Help/studio-guide-controls.jpg) | 外壳、四角、灯槽、独立键帽、LCD、模式键与拨杆。点击组件进入同一右栏。 | [现有画布](../../ahakey-studio/src/features/workspace/KeyboardCanvas.tsx) 仍偏平面，下方重复列出键位、亮度、屏幕入口。复刻部件比例、阴影和选中态。补电源、平台、模式、主题模拟，测试模拟操作产生零设备写入。 |
| [Key1](https://github.com/AhakeyAI/desktop/blob/e25e23fbc58d5b0c67b2ff31269cb85b00befdb3/ahakeyconfig-mac/Resources/Help/help-tour-voice.jpg) | 查看态集中展示输入方式、实际动作与语音桥状态。编辑态先按键描述，再用卡片选择语音方式。 | 当前使用预设下拉框。改为原生卡片布局，保留按模式与短长按设置，在缺授权时给出具体缺项。将通用读取控件移出主要编辑区域。 |
| [拨杆](https://github.com/AhakeyAI/desktop/blob/e25e23fbc58d5b0c67b2ff31269cb85b00befdb3/ahakeyconfig-mac/Resources/Help/help-tour-lever.jpg)与工具 | 两档各有动作与相邻的工具策略，设备信息内有多工具列表 | 复用现有两档编辑器，在审批动作下补工具选项卡。状态列表显示每个宿主的验证结果，缺少回执时引导重新验证。 |
| 顶栏、底栏、帮助与诊断 | AhaType 开关、后台状态、语言、开源社区、可拖动支持入口、图文帮助 | [现有帮助](../../ahakey-studio/src/features/workspace/HelpPanel.tsx) 为七个中文文字主题。补中英说明、插图放大、FAQ 和技术支持，编辑时隐藏悬浮按钮。高级区按蓝牙、Hook 安装、权限和通信分栏，默认隐藏凭据、路径与转写正文。 |

## 验证记录与交付顺序

2026-12-16 在上述本机工作区执行。以下各层独立计数。

| 层级 | 命令 | 结果 |
| --- | --- | --- |
| Runtime | `cargo test --offline --locked` | 238 通过，0 失败，1 项硬件测试忽略。含 [6 项 Voice 接管模拟测试](../src/ahakey/x1/k1/handoff_runtime_tests.rs)。 |
| Runtime 静态检查 | `cargo clippy --offline --locked --all-targets -- -D warnings` | 通过 |
| Tauri | `cargo test --offline --locked --manifest-path src-tauri/Cargo.toml` | 库 39 通过，supervisor 4 通过 |
| Studio | `npm test`、`npm run check`、`npm run build` | 54 项单元通过，类型检查和生产构建通过 |
| UI | `npx playwright test --workers=2` | 103 通过，使用本机 Chrome 和测试数据 |
| 打包元数据 | `python3 scripts/release-metadata.py` | 版本与固定 Runtime SHA 检查通过 |

**建议按三批交付。**

1. **先打通一个键盘与 Codex。** 补全接管契约、长读与配置隔离，接上确认与恢复 UI。加入实体审批录入和常驻工具状态。用同一台键盘验收“按住说话 → 松开填入 → 查看请求 → 按键决定”。
2. **再验证旧用户升级。** 双设备、旧数据、权限归属、Hook 入口和策略恢复一起验收。补操作记录归档。复测硬件断电、换模式、重连、长期使用。
3. **最后按组件复刻并验证安装包。** 主窗口与右栏对齐后逐项补展示、待机、升级、帮助。以同一组固定提交重建候选包，完成两种芯片、两种板型、真人语音、真实账户和四个工具宿主的分项验收。

本次未写实体键盘、未修改工具授权、未进行真人录音或真实支付，也未执行签名安装包升级。以上项目保留为验收项。
