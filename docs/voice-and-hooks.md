# 语音输入与 AI 编程联动

实现日期：2026-10-26。适用：新版 Runtime + 配套 Tauri Studio，macOS 13+。

## 语音

macOS 的 Studio 后台通过 `AHAKEY_STUDIO_PERMISSION_GUIDE=1` 启用拖拽授权。输入监控和用于粘贴的辅助功能都由用户在系统设置中为对应的 `ahakey-runtime-supervisor` 开启。麦克风和语音识别保留系统弹窗。独立运行时仍使用原有授权请求。

未启用输入观察时，后台只通过 `IOHIDCheckAccess` 查询权限，不打开输入设备。`input.permission` 表示系统授权，`input.status` 仍为 `disabled`。开启观察后由输入组件报告状态。辅助功能以语音组件返回的 `voice.accessibility` 为准。`voice.permissionRevision` 仅在收到原生权限回报时递增，发出刷新请求不算确认。客户端在同一 Runtime 实例内比较版本，重连后重新取基线。跟随前台终端需要单独授予 Studio 主应用辅助功能权限。

Runtime 管理 `AhaKey Speech.app`，Swift 使用 AVAudioEngine 与 Apple Speech；录音不经过 WebView。
`ahakey-input-monitor` 的所选输入设备 F18（usage 109）按下/松开触发录音。支持 combined、hold 和 toggle。新安装默认 combined，已保存的 hold/toggle 保持原选择。
输入监听只观察，不拦截系统按键。使用 Studio 录音时，Voice 键应是独立 F18，未同时绑定其他听写应用。
该来源是本次连接的 HID 设备 ID。可另外用 `deviceId` 明确关联 BLE 键盘，不能按设备名称推断二者相同。

Voice 键可通过 Key1 编辑器选择系统听写（Consumer usage 207），仅在当前连接成功确认并读取 K1 路由后开放。它直接交给 macOS，Studio 不开启录音。真实路由由 `0x9E` 读取，避免普通查询将 Consumer 显示为禁用；修改只写选定模式，保存前后核对其他模式未变。详见 [Voice 改键契约](keymap-api.md#voice--consumer-能力与保存)。

### 设备与模式的宿主预设

`voice.routes` 接受严格的 `{deviceId}`，返回该设备已保存的模式→预设映射；`voice.get`、快照和 `voice.changed` 的 `routes` 返回按设备分组的同一数据。模式号为 0..3。它们是安装侧处理策略，不是新连接的硬件读回证明。

| preset | 必须匹配的设备动作 | 宿主行为 |
| --- | --- | --- |
| `systemDictation` | Consumer usage 207 | 交给 macOS 系统听写 |
| `appTranscription` | 独立 F18 / usage 109 | Studio 本地识别，并存短长按；采用当前模式的阈值 |
| `fnGlobe` | 独立 F19 / usage 110 | 在关联键盘的 HID 服务上将 F19 映射为 Fn/Globe |
| `custom` | 用户选择的动作 | 原样发送；即使是 F18/F19 也不转录、不转换 |

`settings.policy` 包含 `shortPressAhaType`、`longPressAhaType` 和 `longPressThresholdMs`（200..2000，默认 500）。AhaType 云整理已接入。提交启用云整理的策略前，必须开启总开关并登录；未满足时分别返回 `AHATYPE_DISABLED` 或 `AHATYPE_LOGIN_REQUIRED`，尚未写入硬件。无宿主预设的旧安装保留原 hold/toggle/combined 设置；显式 App 预设采用原生并存手势。

`keymap.edit` 的可选 `voice: {baseline, settings}` 将宿主选择和 Voice 硬件修改归入同一持久操作。仅允许单个 index 0、真实硬件基线和明确描述。`baseline` 是开始编辑时的已保存 `{settings, action}`，未设置时为 null。预检检测到宿主配置变化返回 `VOICE_ROUTE_CONFLICT` 及 `operation.voiceConflict`；Studio 保留草稿，由用户审阅后更新基线，再显式写入。硬件保存和读回核验通过后，宿主选择才与完成回执一起持久化；失败、冲突、存储错误不启用新选择。普通改键改变已配置的 Voice 动作时，将旧宿主选择转为 custom。

使用已保存预设必须明确关联 BLE 键盘和 HID 来源。当前连接、真实模式或读回动作不匹配时，预设不生效；读取不会擅自替换已保存的处理策略。Key1 的预设、阈值和冻结宿主基线随本地草稿保留，切模式和重开不会合并到其他模式。

### 首次使用：读取、确认与启用

支持 `voice.setup` 的 Runtime 提供三个严格请求；所有请求均需认证。

```ts
const baseline = await request("voice.setup", { action: "prepare", deviceId: "x1-id" });
await request("voice.setup", { action: "apply", baseline });
await request("voice.setup", {
  action: "activate", baseline, inputDeviceId: "exact-hid-id", autoInsert: true,
});
```

提交时原样携带 `prepare` 返回的完整四模式方案。方案包含 `deviceId`、`connectionId`、`baseToken` 和四条 `{mode, route, saved, legacyVoiceState}`；`route`/`saved` 为 `{settings, action}` 或 null，未知/未读状态保留 null。

1. Studio 依次调用 `configuration.readComponent` 读取四个模式的 Key1；按请求 ID 等待各自完成，再调用 `prepare`。普通 F18 投影不足以排除旧全局 Consumer：只有 K1 记录或已读取的旧 `0x96` 状态才能生成用途。旧全局状态 2 对应四模式系统听写；F18 默认 App 转写、Cursor 模式 F19 默认 Fn，其余保持自定义。与实际动作相同的已确认选择（包括自定义 F18/F19）保留；新推导不会继承其他设备的云策略。
2. `apply` 核对连接、读回版本和完整方案，然后原子保存四模式宿主预设并发布 `voice.changed`。它不写键盘，也不自动绑定新的 HID。方案变化返回 `VOICE_SETUP_CHANGED`，任一模式未知返回 `VOICE_SETUP_INCOMPLETE`；存储失败不发布新选择。
3. `activate` 使用原方案、用户明确选择的 HID 和自动输入选项。Runtime 在同一状态锁内核对已保存的四模式方案、原连接和读回版本，再保存/启用偏好；切换连接或策略后旧方案不可启用。录音方式采用 combined，其他识别偏好保留。绑定不存在、监听未就绪或按键未松开时返回对应输入错误，已保存的宿主方案仍保留。

App 模式引导检查麦克风/Speech，自动输入另需辅助功能；Fn 映射要求 helper 可用，但无需麦克风/Speech；系统听写交给 macOS。引导提供固定系统设置入口并重新检查权限。Siri/听写入口只打开设置，不声称这些系统功能已经启用。输入设备必须由用户明确关联，名称相同不是身份匹配依据。

界面共享操作状态，读取/保存时不能并行覆盖高级设置；未编辑字段跟随 Runtime，未保存的语言等编辑继续保留。断连或切换连接会丢弃旧方案；保存成功而启用失败分别反馈，重新读取后重试。固件尚未建立分模式记录时，先使用下一节的 `voice.initialize`；`voice.setup` 只处理宿主方案与输入关联。旧全局 Consumer 接管迁移仍需另行完成。

### 四模式固件初始化

`voice.initialize` 与宿主引导分开：只在恢复状态为 `storageUnavailable`、`handled=false`、`attempt=0`，且当前固件支持 K1 时建立四模式记录。已有记录、未完成恢复和未知来源均不能进入发布。Studio 提供“读取初始化方案 → 确认四模式 → 写入键盘”，保留当前按键草稿。

```js
const plan = await request("voice.initialize", { action: "prepare", deviceId });
// 用户审阅四模式动作并明确确认后：
const operation = await request("voice.initialize", {
  action: "initialize",
  request: { ...plan, operationId: crypto.randomUUID(), confirmed: true }
});
// 等待 operation.changed，或用 operation.get 查询。同一 operationId 不重复写入。
// 结果不确定或连接已变化时，只读核对原操作：
await request("voice.initialize", {
  action: "verify", operationId: operation.operationId, connectionId: currentConnectionId
});
```

- `prepare` 在设备 worker 读取恢复状态、能力和全局语音状态。旧状态 `2` 保留四模式 Consumer 207；其他状态保留四模式实际读出的 Voice 动作，不用默认键位填补未知或不完整的读回。
- 方案携带 `deviceId`、`connectionId`、`baseline.restore/voiceState/modes`；每个模式含展示动作和对应的 102 字节记录。确认请求严格拒绝额外字段，提交前重新读取并比较四模式动作和记录。记录由当前硬件方案决定，客户端不能借此改写成未读过的动作。
- 全模式发布使用 selector `0xff`、408 字节、关联 token、CRC 和分块 ACK。提交前再次核对恢复状态与原动作；发布期间停用 Voice 触发，录音或按键保持时拒绝受理。受理与可能产生写入之前分别持久化操作身份和效果状态。
- 仅四模式完整读回一致才完成。COMMIT 回执丢失时尝试只读核对；连接不可用则保留 `failed/unknown`，重连后显式 `verify`，不重发 COMMIT。后台重启保留 journal；Studio 重开可恢复操作并只读核对。
- `operation.voiceInitialization` 包含 `modes`、`verifiedConnectionId`、`recovered`。已完成回执属于核对时的连接；换连接后可重新核对。完成会使旧配置缓存失效；继续读取宿主四模式方案，再选择 HID 与开启语音处理。固件初始化不会自动启用录音或修改宿主预设。
- 主要错误：`VOICE_INITIALIZATION_NOT_NEEDED`、`VOICE_RESTORE_UNFINISHED`、`VOICE_RECORD_STATE_UNSAFE`、`VOICE_SOURCE_UNAVAILABLE`、`VOICE_INITIALIZATION_CHANGED`、`VOICE_INITIALIZATION_UNCONFIRMED`、`VOICE_INITIALIZATION_MISMATCH`。公共请求和回执定义见 schema 中 `VoiceInitialization*`。

本机协议、Runtime/IPC、Tauri 和 UI 测试使用模拟设备。HW1/HW2 初始化与断电保持仍需实机记录。

### Fn/Globe 映射与恢复

`HIDFunctionKeyBridge.swift` 在指定 AhaKey HID 服务上添加 F19→Apple Vendor Fn 映射；按确切 HID 注册表身份及其祖先匹配，多个候选时不选择。已有用户 F19 映射保留并报告 conflict，其他映射始终保留。它不使用全局 `hidutil` 映射，也不会改动内置键盘的 Fn。

所有权记录位于 Runtime 状态文件旁的 `*.fn-mapping.json`，包含本次开机身份和服务 ID，先记录意图再修改系统。切模式、路由失配、输入权限丢失、断连和正常退出撤销本程序添加的那一项；同次开机的异常退出在下一次 helper 启动时恢复，旧开机记录不授权删除新开机的映射。正常退出先请求恢复并等待回执，管道 EOF 同样清理。读写失败保留恢复记录。

`voice.fnMapping` 提供 `requestId`、`inputDeviceId`、`status`；只有匹配当前请求的回执可更新状态。状态包括 pending、active、disabled、conflict、deviceUnavailable、unavailable、timeout 和具体读写/存储/恢复错误。3 秒无回执报告 timeout，不以发送命令视为映射已生效。保存的预设与当前映射状态分别展示。Fn 预设写入前要求关联输入设备及匹配的新 helper；恢复 Fn 不依赖麦克风/Speech 授权。

当前已实现 F19 的设备专属映射。原生的旧 F18/Fn 兼容中继、原生本地偏好导入及真实输入法验收仍需完成；基于当前读回的首次宿主方案已通过上面的接口提供。

首次使用：Studio“系统与权限”启用后台输入观察并重启受管 Runtime；在“语音输入”读取四模式方案，按用途完成权限授权，选择同一台键盘的输入设备并启用。
辅助功能只用于自动输入；转写本身需要麦克风与 Speech 权限。UI 试录只预览，不自动粘贴。
macOS 上，只有开启自动输入的实体按键录音才会为 Electron 应用准备辅助功能。录音开始时若无法识别前台输入框，先请求 `AXManualAccessibility`。180 毫秒后若仍在同一应用和窗口，且依然无法识别输入框，再尝试开启处于关闭状态的 `AXEnhancedUserInterface`。会话结束后恢复由本次录音开启的开关。手动试录不触发开关切换。
正常按键会话在结束录音时捕获当前可编辑目标，回填前再次核对同一进程、窗口和元素。焦点变化、不可编辑或密码输入框的结果进入保留列表。
`pasteSent` 只表示事件已发送，不声称目标应用已接受文字。剪贴板仅在仍由本次输出占有时恢复。
约 360pt 的无标题非激活胶囊显示麦克风启动、录音、识别和输出状态；流式文本最多三行，保留结果可复制或关闭，面板不能成为 key/main window。

状态流：idle → recording → finalizing → completed（可选 inserting → completed）；失败为 failed。
录音 120 秒自动停止；冷启动可取消。结束后旧引擎等待 1 秒、新引擎等待 5 秒；新引擎未确认结束时将已有文字保留供核对。已取消会话的回调被丢弃；仍在收尾的上一段可以迟到完成，但只进入保留列表，不覆盖新录音或自动回填。重复最终结果和重复 insert 命令均不重复输出。
Runtime 与 helper 的管道关闭会结束录音；退出 Studio 不结束 Runtime。
设置保存到私有 `*.voice.json` 和 `*.recovery.json`。新的输入组件上报物理身份的 SHA-256；重启或断开重连后，仅在唯一匹配原设备、权限已授予且所有键松开时恢复语音。无稳定身份的旧组件仍需重新选择来源。恢复不启动录音。
音频、转写、输入焦点不写 journal 或诊断日志。保留转写只存在 Runtime 内存中，关闭 Studio 不丢失，重启 Runtime 后消失；clear 只清除当前会话，不删除保留列表。
仅本机识别不可用时返回 VOICE_OFFLINE_UNAVAILABLE；允许联网时 Apple Speech 可能联网处理音频。
兼容的 macOS 26 在所选语言资源已安装时使用 SpeechAnalyzer；其余情况使用 SFSpeechRecognizer。录音不触发语言资源下载。分段按音频时间区间合并；无法确认的修订保留此前和最新内容，禁止自动粘贴。AhaType 账户与文字整理通过后文的账户接口接入；需要核对的文稿不自动发送云端。

新增 RPC（仍需 runtime.hello 认证；请求 ID 必须是字符串）：

| 方法 | 参数 |
|---|---|
| voice.get | `{}` |
| voice.transcript | `read {id}`、`edit {id,revision,text}`、`copy {id,revision,confirmedReview?}`，使用 action 区分 |
| voice.configure | `{enabled,inputDeviceId,deviceId?,trigger,longPressThresholdMs?,locale,autoInsert,onDeviceOnly}` |
| voice.control | `{action,sessionId}`；action 为 start/stop/cancel/clear/copy/permissions/refresh |

stop、cancel、clear、copy 必须带当前 sessionId。start 是显式试录；真正的按键触发由 Runtime 执行。
快照含 voice；voice.changed 推送完整视图，Studio 重连直接恢复，不重放开始录音。

### 原生短按与长按并存

`trigger: "combined"` 时，按下先等待 `longPressThresholdMs`（200–2000 毫秒，默认 500）。阈值前松开启动短按录音，下一次按下/松开结束；达到阈值时启动长按录音，松开结束。已在短按录音时，第二次按住不会切成另一段长按录音。`hold` 保留立即开始、松开结束；`toggle` 保留按下切换、松开不切换。

按下时固定手势所有者和设置，重复、其他来源或其他键的松开不能接管。修饰键组合中的 F18 不启动语音，但已开始的独立 F18 手势松开仍按原归属处理。每个延迟回调绑定唯一按下票据；取消、权限丢失、输入快照丢失按键、helper 退出和 Runtime 退出会作废旧票据。旧回调不会启动新录音，也不会停止之后的手动试录。

关联 `deviceId` 后，只有该键盘连接就绪并读取模式/连接身份时，实体按键才响应。模式或连接变化作废待判定按键，结束长按录音并保留该段转写；短按启动的录音继续使用开始时的设置，与原生客户端一致。HID 输入来源丢失仍取消当前语音会话。恢复时分别核对原 HID 稳定身份与明确关联的 BLE 身份，不按名称替换、不自动录音。未关联的旧设置保留仅 HID 监听行为。

视图增加 `supportedTriggers`、`pressPending`、`gesture`、`routeReady` 和 `routeContext`。Studio 依据 `supportedTriggers` 展示并存模式、阈值和关联键盘选项；旧 Runtime 不显示这些设置。待判定、录音与转写期间锁定设置；转写收尾期间可以开始下一段录音，两段按会话 ID 隔离。`voice.control.start` 继续仅预览，不改变已绑定设备或自动输出。

App 转写监听独立 F18。Consumer 系统听写、指定设备的 Fn 映射、设备×模式 Voice 预设及 AhaType 手势策略均已有实现；固件首次初始化已有独立确认流程，旧路由迁移继续补齐。宿主手势并存不代表固件已能保存两套独立动作。


构建：`cargo build --bins`；`python3 scripts/build-speech-helper.py --output 'target/debug/AhaKey Speech.app'`。
Studio 的 prepare:native 会编译并打包匹配的语音组件。预置 Runtime 必须带同目录 helper app 和 ahakey-hook。
开发使用 ad-hoc 签名；分发需匹配 Developer ID、麦克风 entitlement 与实际安装位置权限验收。

## AI 编程联动

`ahakey-hook` 是不执行工具命令的 stdin/stdout 适配器，通过私有 discovery 连接认证 Runtime。
Claude Code 和 Codex 的 PermissionRequest 支持逐次 allow/deny；defer 返回空对象，保留宿主权限流程。
Cursor beforeShellExecution/beforeMCPExecution 使用 allow/deny/ask；其他生命周期事件只更新状态。
不修改 approval_policy、不添加全局允许规则，不自动信任 Codex Hook。

Studio 中先关联在线键盘并启用；自动放行另有明确开关。每次自动批准前，由已有设备 worker 重新读取固件身份、物理位置和两档绑定，再用最终状态核对档位。只有当前档位实际绑定 automatic，且连接、模式和审批版本仍一致，才返回 allow。上档也可以是快捷键、宏、不执行或手动批准，下档也可以绑定自动批准；缓存绑定不参与本次放行。精确旧协议身份经独立状态确认后，沿用上自动／下手动。接口及字节格式见 [拨杆读回](ble-integration-guide.md#97-拨杆位置与绑定读取)。
已缓存的自动档、断连、查询失败、配置变化、Runtime 重启都不能授予新的自动批准。
手动批准/拒绝来自 Studio 的具体 requestId，或所选 HID 来源录入的独立批准/拒绝键。
同时有多个待审批请求时，实体按键必须先有明确选中的目标；仅一条时可直接操作。组合键不触发批准。
输入监听不会吞掉原键码，勿将复杂宏作为审批键。录入动作本身不批准请求。
设备运行模式或配置失效后停用联动，需重新核对来源；重启或断开重连后，仅在原设备和保存的模式相符时恢复手动联动。输入审批键还需唯一匹配原 HID 物理身份。自动批准不跨重启或断连恢复。

审批最多等待 60 秒；过期、停用、会话结束交回工具审批。进程重启不恢复待审批请求。
至多保留 32 个会话、64 条审批记录、16 条 pending，请求内容仅在内存中，不进入诊断日志。
工具工作状态来自生命周期事件，显示最近事件，不代表持续探测工具进程存活。

| 方法 | 参数 |
|---|---|
| hooks.get | `{}` |
| hooks.configure | `{enabled,deviceId,allowAutomatic,inputDeviceId,approveUsage,rejectUsage}` |
| hooks.event | `{eventId,tool,sessionId,event,cwd,toolName,summary}`；由适配器调用 |
| hooks.poll | `{requestId}`；返回 pending/allow/deny/defer |
| hooks.decide | `{requestId,decision}` |
| hooks.select | `{requestId,learning}`；learning 为 approve/reject/null |

快照含 hooks；hooks.changed 推送完整视图。关闭 Studio 保留 Runtime 中的联动；显式停用持久保存。重启时不恢复会话、待审批请求、选中目标或录入状态。

在 Studio 生成工具配置，将 hooks 合并到项目文件，保留已有条目：

- Claude Code：`.claude/settings.json`
- Cursor：`.cursor/hooks.json`
- Codex：`.codex/hooks.json`，之后使用 `/hooks` 审查并信任定义。

也可运行 `ahakey-hook --config --tool claude --discovery /absolute/discovery.json`。
配置中的二进制路径与 discovery 路径均经过 shell quoting，不含认证 token。移动应用后重新生成配置。
用户未接入 Hook 时不会凭工具名称推断工作状态。宿主版本是否加载这些事件必须在其 Hook 调试界面确认。

官方协议核对（2026-10-26）：

- [Claude Code Hooks](https://code.claude.com/docs/en/hooks)
- [Cursor Hooks](https://cursor.com/docs/hooks)
- [Codex Hooks](https://learn.chatgpt.com/docs/hooks)
- [Apple Speech audio buffers](https://developer.apple.com/documentation/speech/sfspeechaudiobufferrecognitionrequest)
- [Apple on-device recognition](https://developer.apple.com/documentation/speech/sfspeechrecognizer/supportsondevicerecognition)

## 验证与剩余验收

自动测试覆盖按键来源、按住/点击录音状态、取消后迟到结果、试录不自动输出、断连取消、重启不保留文本；审批测试覆盖新鲜拨杆绑定查询、上下档反向绑定、快捷键／宏／不执行不代批、缓存绑定不得放行、查询失败、单次决定、多请求隔离和三种真实 Hook 二进制与认证 WebSocket 的回包。
UI 测试覆盖显式设置、录音结束的 sessionId、刷新后结果恢复、审批 requestId、连接丢失禁用和配置生成。

仍需真人/真机验证后才能宣告整体完成：

- 在实际安装的应用上授权 Speech；按住和点击 Voice 键说话，检查实时/最终文字。
- 中文、英文识别；联网与仅本机模式；麦克风切换、权限撤销、睡眠唤醒。
- 原焦点输入、焦点改变后保留结果、剪贴板恢复、退出 Studio 后语音继续可用。
- 各目标工具真实会话加载 Hook、收到工作状态与真实审批；实体拨杆手动/自动、实体批准/拒绝与断连。
- Studio 已支持当前用户级 Codex Hook 安装、修复和移除，首次启动有引导；Claude Code／Cursor 仍使用配置生成与手动合并接入。
- AhaType 登录、注册和文字整理已接入；充值/兑换等账户功能与工具状态驱动硬件灯光继续补齐。


## 2026-10-26 应用包验证记录

本地开发包：`../ahakey-studio/src-tauri/target/debug/bundle/macos/AhaKey Studio.app`。
已重新打包语音组件、Hook 适配器和配套 Runtime，仍使用开发签名。

已执行并通过：

- Studio 前端生产构建、28 项模型测试、23 项浏览器界面测试（本机 Chrome）。
- Studio 原生测试（17 项库测试、4 项 supervisor 测试）及 Clippy。
- Runtime 语音状态机 5 项测试、语音集成 2 项测试、Hook 集成 3 项测试及 Clippy。
- 新应用包隔离 Mock 启动、退出 Studio 后 Runtime 存活、显式停止释放 discovery。
- 随包 Speech 签名验证、权限只读查询、stdin 关闭后退出；没有开启录音。
- 随包三种工具的 Hook 配置生成；包内 Runtime 公布语音和 Hook RPC。

本次原生查询：麦克风 granted，Speech notDetermined，辅助功能 true。安装位置或签名改变后需要以应用实际查询为准。
用户选择稍后进行真人／真机验收；本记录不把 Mock 与状态机测试当作实际识别或真实工具审批验收。

### 稍后验收步骤

1. 打开上述开发包。如仍附着旧 Runtime，在“系统与权限”确认无任务后关闭并重新启动受管后台。
2. 启用后台输入观察并重启 Runtime；在“语音输入”请求权限，授权后刷新状态。选择当前键盘输入来源并保存；Voice 键须发送 F18。
3. 先“开始试录”，说一句话并“结束录音”，核对文字。再分别测试按住和点击模式；打开 TextEdit，启用自动输入，验证松开后文字进入原输入框。
4. 验证取消录音、改换焦点后保留结果、复制结果、退出 Studio 后仍能按键录音。Runtime 重启后需重新启用。
5. 在“AI 编程联动”选择在线键盘并启用，生成目标工具的配置，手动合并到项目文件并重启该工具会话；Codex 使用 `/hooks` 审查和信任。
6. 在专用测试项目触发一次本来需要审批的简单命令，确认 Studio 显示对应命令与项目；测试批准、拒绝、交回工具确认，以及实体批准／拒绝键。
7. 明确开启自动审批后，分别测试拨杆手动档与自动档；断开键盘后确认不再自动批准。多请求并行时核对选中的按键目标。

## 保留转写与复制回执

`voice.deferredTranscripts` 按新到旧返回 `{id, revision, preview, requiresReview}`；preview 上限 160 字符。完整正文通过 `voice.transcript` 的 `read` 获取，返回 `{id,revision,text,previousText,requiresReview}`。快照只携带摘要，正文不写入日志、journal 或浏览器持久存储。`capturePhase` 区分 starting/recording/finalizing；`requiresReview` 为 true 时不能通过普通 `voice.control.copy` 绕过核对。

`edit` 仅允许修改待核对项，要求当前 revision，成功递增 revision。`copy` 对待核对项要求 `confirmedReview:true`；Runtime 向自己的 helper 发送携带 requestId 的 copyText，并最多等待 3 秒。只有确切请求、未过期且版本仍匹配的成功回执才能移除列表项；失败、超时、helper 退出或期间被编辑均保留文稿。迟到/重复回执不会删除新版或其他会话文稿。Studio 的语音页和 Key1 查看态提供展开、核对、保存修改及复制；Key1 编辑态隐藏列表。

主要错误：VOICE_TRANSCRIPT_NOT_FOUND、VOICE_TRANSCRIPT_CHANGED、VOICE_REVIEW_REQUIRED、VOICE_REVIEW_NOT_REQUIRED、VOICE_COPY_PENDING、VOICE_COPY_FAILED、VOICE_COPY_UNCONFIRMED。新接口仍经 runtime.hello 认证及 Tauri 的语音方法白名单。

原生构建需要 macOS 26 SDK，部署目标仍是 macOS 13。`scripts/build-speech-helper.py` 与 `scripts/test-speech-native.py` 只为本次子进程选择已安装的兼容 Xcode，不修改系统 xcode-select；后者使用假录音后端验证语音状态，命令为 `python3 scripts/test-speech-native.py`。


## AhaType 账户与文字整理

`ahatype.get` 返回不含凭据的账户状态。`ahatype.control` 接受严格的 action：

- `login` / `register`：`phone`、`password`；登录后刷新资料。
- `setEnabled`：`enabled`，与登录状态独立保存。
- `refresh`：刷新会员有效期和日/周/月额度。
- `logout` / `switchAccount`：清除登录和当前订单、停止轮询，保留总开关及登录手机号；切换账号返回登录界面。
- `redeemCoupon`：`code`，去除首尾空白后提交兑换，成功更新账户额度。
- `createOrder`：`plan: monthly|quarterly|yearly`，创建微信订单；`refreshOrder` 手动查询到账；`closeOrder` 关闭本地订单显示并停止查询，不是向支付服务取消交易。

完整订阅快照含 `ahatype`，后续变化经 `ahatype.changed` 发布。公开状态包含 revision、enabled、loggedIn、busy、profile、membership、error，以及 loginPhone、order、notice、features；token 和密码不进入快照。密码不写入 Runtime 文件或浏览器存储，账户 token 由 Runtime 的 0600 原子文件持久化。无法读取账户文件时保留原文件并停用账户操作，设备控制和本地语音仍可启动。

Endpoint 按 `AHATYPE_API_BASE`、`VIBE_TYPELESS_API_BASE`、`VIBE_API_BASE` 的顺序选择，默认沿用原生实现的 `https://956798.xyz/prod-api`。登录/注册为 `POST api/v1/auth/login|register`，资料为 `GET api/v1/auth/users/me`，整理为 `POST api/v1/typeless/process`，请求只含 `{text}`，需要授权的请求使用 Bearer token。禁止 HTTP 重定向，明文 HTTP 仅用于本机回环测试。

`features` 提供 `payments`、`coupons`、`switchAccount` 的界面能力。旧 Runtime 没有这些能力时仍保留基础账户操作。`profile.rechargePricesFen` 为月/季/年价格（分），兼容服务端 `policy.recharge_prices_fen` 和 `rechargePricesFen`。额度为零时按原生规则显示“暂无”或“已用 N · 无上限”。

订单包含 plan、amountFen（缺失时为 null）、outTradeNo、paymentUrl、qrSvg、status、polling。Runtime 每 2 秒查询一次，整体最多 180 秒；超时保留订单供手动刷新。到账后清除订单并刷新额度，结果通过 `ahatype.changed` 主动发布，关闭 Studio 账户面板不停止查询；Runtime 关闭会停止查询。账号和订单代际隔离迟到结果，避免旧订单更新新账号。前端使用原生剪贴板写入支付链接，二维码使用 SVG 图片渲染。

兑换为 `POST api/v1/coupon/redeem`，请求 `{code}`；创建订单为 `POST api/v1/payment/wechat/native`，请求 `{plan,description}`；查询为 `GET api/v1/payment/wechat/order-status?outTradeNo=...`，订单号做 URL 编码。这些操作均要求登录，自动查询的短暂网络错误继续重试；只有认证失效清除登录。无参数账户命令也拒绝额外字段。Rust 实际序列化输出与请求由 JSON Schema 测试持续验证。

录音开始冻结总开关与该设备/模式的手势策略。手动试录仍仅预览。App 转写结束且无需核对时进入 `processing`；helper 需报告 `supportsProcessedText:true`，否则使用原文并提示更新组件。会员有效期取 `token_valid_until`，不把 JWT 有效期解释为会员有效期。

整理最多等待 8 秒。超时、额度不足、会员到期、网络和无效结果都保留原文；只有明确认证失效清除登录。账户切换使旧请求结果失效。结果通过携带 sessionId 的 `resolve` 指令交给原生层，回填前再次核对输入目标；每段最多自动输入一次。新录音开始后，旧结果只进入待复制列表。`processingError` 提供稳定原因码，界面和胶囊显示中文原因。

Studio 顶栏提供账户入口，Key 1 App 转写预设分别配置短按/长按整理。未登录或关闭总开关时保存策略会打开账户面板并保留草稿。当前已完成账户基础操作、云整理与回填的自动验证；真实账号/真人语音、记住登录信息、切换账号交互、充值订单和兑换券仍需后续交付。
