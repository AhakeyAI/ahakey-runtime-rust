# Rust Runtime 初版架构

应用接入请先看 [WebSocket 应用开发参考](websocket-api.md)，其中汇总了当前全部接口及后续扩展。本文保留初版架构与行为说明。

对接基准：AhaKey Studio 本地 `dev`，提交 `5eb399c`。以其 `StudioFrontend/Runtime/RuntimeDTOs.swift`、`IPCRuntimeClient.swift`、`docs/rust-backend-integration.md` 与 `contracts/runtime-v1` 为准。更早的宽范围 runtime-studio 设计不是本次实现的 wire 契约。

## 型号与调度边界

```text
Studio Frontend / 原生客户端
  → ipc：WebSocket、认证、JSON-RPC
  → Runtime：权威状态、操作记录、每设备写入权
  → 每设备一个 worker，独占 Box<dyn Hardware>
      → ModelX1：X1 连接、通知、命令确认、配置编码入口
          → ahakey/x1/commands：仅 X1 的固件命令
          → btleplug：BLE
      → MockX1：显式模拟，不参与 BLE 匹配
```

`AhaKey` 保存设备标识、名称和硬件 trait 对象；不是一个塞进所有型号字段的超大结构体。新型号应新增 `model_*.rs`，实现 Hardware 并扩展发现选择。命令计划由具体型号生成；worker 只按顺序执行并根据型号确认结果更新进度。

X1 保存 Adapter 强引用（macOS Peripheral 内部依赖弱引用）、Peripheral、命令特征与通知流。连接后找到服务 `7340` 下的 `7343` / `7344`，先建立通知流/订阅，再查询状态。每次命令等待上限 4 秒；失败后断开旧会话，避免迟到 ACK 被下一条同命令接收。连接上限 15 秒，断开上限 3 秒。

连接期间优先处理 BLE 通知：`0x9B` 模式通知更新工作模式，`0x00` 完整状态通知更新电量/拨杆/亮度；蓝牙断线或服务变化事件使会话失效。部分固件不主动推送拨杆变化，因此真实设备空闲时每 100 毫秒查询一次 `0x00` 状态帧，不重复读取完整配置。查询复用同一 worker，已排队任务优先，写入或完整读取期间不会插入状态查询。首次连接和亮度写入后仍查询状态。等待命令 ACK 时收到的状态变化保留到 worker 继续处理；模式通知的单字节 sequence 可回绕，按 BLE 有序交付处理。断连后每 3 秒重试连接，并重新读回设备配置。

新字段 `Device.leverPosition` 保留物理上／下档；`Device.lever` 仅表示已核对的绑定动作。`lever.get` 在唯一设备 worker 内读取两档绑定，结果通过设备事件同步，自动审批还会重新查询。见 [拨杆读回契约](ble-integration-guide.md#97-拨杆位置与绑定读取)。


当前前端只使用第一台设备，因此自动发现固定选定一台 X1。匹配沿用已有 X1 服务和名称前缀 `ahakey` / `vibe code`；未来不同型号需要更精确的型号识别。`--device-id` 选择精确平台 ID，初始化必须指定它。

## API

| 方法 | 行为 |
| --- | --- |
| `runtime.hello` | token 认证、协议 1.0、实例 ID、实际方法列表 |
| `ahatype.get` / `ahatype.control` | 账户状态、登录注册、总开关、切换账号、兑换券与订阅订单；详见 [AhaType 契约](voice-and-hooks.md#ahatype-账户与文字整理) |
| `runtime.subscribe` | `topics:["state"]` / `cursor:null`，原子注册并返回完整快照 |
| `voice.setup` | 四模式宿主方案 prepare/apply/activate；确认与启用分别核对连接及方案，详见 [首次使用](voice-and-hooks.md#首次使用读取确认与启用) |
| `voice.initialize` | 读取固件初始化方案、确认四模式发布、只读核对结果；操作持久化到 journal，详见 [固件初始化](voice-and-hooks.md#四模式固件初始化) |
| `configuration.get` | 当前设备基线或 `configuration:null` |
| `configuration.apply` | 校验、幂等检查、设备预留、持久化，返回 accepted 后异步执行 |
| `operation.get` | 获取已受理操作，供丢失响应或重连恢复 |
| `device.connect` / `device.disconnect` | 入队后立即返回；通过完整 device.changed 表示结果 |
| `device.scan` | 重新搜索，返回当前发现状态；结果通过 discovery.changed 发布，不修改已登记设备的连接意图 |

一个 WebSocket 文本消息一个 JSON-RPC 2.0 对象；字符串 id，camelCase 字段，内部 type 标签动作。拒绝 batch、二进制业务消息以及修改请求未知字段；JSON-RPC 通知不产生响应或设备变更。读取响应保留扩展空间。

服务只监听 `127.0.0.1` 的动态端口。允许无 Origin 原生客户端；拒绝携带 Origin 的浏览器握手。不按客户端自报 kind 提升权限。实例随机 token 不进入 URL 或日志。默认路径与 Studio 一致，可用 CLI 或环境变量覆盖。

订阅与快照共享状态锁，订阅响应先发送，再发边界序号之后的事件。全局 sequence 为 u64，wire 为十进制字符串。每个连接一个发送出口，不持状态锁等待网络或 BLE；慢客户端事件落后时关闭连接，前端重新获取快照。重启生成新的 instanceId。

## 配置及证据

共享配置校验：全局亮度 1–100；模式 0–3，不重复；scope 与 changes 模式集合一致；每模式恰好四个不同角色和九个不同状态映射。description 是最多 20 字节 ASCII；非法内容直接拒绝。快捷键仅允许 control/shift/alt/gui 和 0–255 HID usage，保留纯修饰键组合。宏 1–49 步，delayMs 为 0–765 且可被 3 整除，无参步骤不接受多余字段。

X1 写入：

1. 写亮度并回读相同值，不能只看旧固件可能返回的成功 ACK。
2. 写宏前清空快捷键层；写快捷键或 disabled 前清空宏层，再写动作和描述。
3. 每模式写九种状态灯效。固件灯效编号来自 LegacyDraftEncoding，不能使用菜单顺序编号。
4. 最后 `0x04` 保存，收到成功 ACK 才能完成。

全局亮度与所选模式覆盖，其他模式保留。正常受理要求可信完整基线；读回不能建立完整基线时，可通过 `--initialize FILE --device-id ID` 显式初始化全部四个模式。断连、进程重启、观测到与已确认配置不同的亮度使基线失效。缓存仅保留审计；无法发现固件未暴露的外部键位/灯效修改，因此联调期间需保持 Runtime 为唯一设备 owner。

completed 表示每个命令达到型号定义的确认条件（X1 ACK + 亮度回读），不是额外宣称已做全配置读回或断电持久性验证。界面无需知道 Flash 布局、BLE MTU 或固件命令编号。

## 操作、失败与持久化

受理在同一状态锁中完成幂等查重、基线/就绪检查、设备写入权预留和持久化，之后入队。JSON 对象键顺序不影响幂等；模式、键、灯效、修饰键列表归一化。宏步骤顺序保持不变。相同 ID 与相同内容返回原操作；不同内容返回 OPERATION_ID_CONFLICT。原请求重复查询先于过期基线和繁忙检查。

worker 开始写入前再次检查就绪和 baseToken，防止受理期间收到的状态或断线通知使旧基线/会话失效。配置、连接、断开、状态通知使用同一 worker；繁忙时其他修改返回 BUSY。Studio 断开不取消已受理操作。

原子 JSON 日志记录请求和操作，文件 fsync、同目录 rename、目录 fsync 后才确认落盘。受理和终态均持久化；逐条 ACK 进度在内存广播。Runtime 在非 BLE Tokio 任务中，通过 spawn_blocking 完成磁盘写入；状态锁跨该持久化等待，网络与 BLE 不在锁中执行。磁盘错误使后续写入停止，避免没有恢复记录的执行。

重启时 accepted/running 转为 failed / effect=unknown / RUNTIME_RESTARTED，不自动重发。命令失败可能已经产生影响，即使第一条无 ACK 也不能声称 effect=none；初版保守标 unknown，保留已确认进度，清空基线。终态完成先发布 configuration.changed，再发布 operation.changed(completed)。

默认 discovery 同目录：

- `discovery.lock`：同路径实例锁，直到硬件退出阶段结束才释放。
- `discovery.state.json`：真机操作及已确认配置审计。
- `discovery.mock-state.json`：隔离的模拟器日志。

128 个 operationId 保留至显式维护；满后返回 BUSY，不自动淘汰幂等记录。备份/重置前停服务并核对前端未决操作，不可在运行中删除锁文件。不同 discovery 路径之间不共享实例锁；不要用多个路径同时运行真实硬件 owner。

SIGINT/SIGTERM 停止接受 IPC、移除 discovery、停止发现，给已受理写入 30 秒完成；超时退出留下日志，由下一次启动按未知结果恢复。

## 限制与错误

单消息 1 MiB、最多 16 个客户端、握手及认证 10 秒、发送 5 秒；每设备一个在途操作、容量 1 的 worker 队列、256 条全局事件缓存、128 条持久操作记录。不实现游标重放、通用取消接口、刷机、自动安装或系统启动项。语音、Hook 和 AhaType 由 [语音与联动扩展](voice-and-hooks.md) 提供；OLED 文件接收、设备上传和专用暂停/继续见下文。

稳定错误码包括 INVALID_PARAMS、INCOMPLETE_WRITE_GROUP、PERMISSION_DENIED、PROTOCOL_MISMATCH、DEVICE_NOT_FOUND、DEVICE_NOT_READY、BUSY、BASE_CONFLICT、UNSUPPORTED_CAPABILITY、OPERATION_ID_CONFLICT、OPERATION_NOT_FOUND、DEVICE_TIMEOUT、DEVICE_DISCONNECTED、DEVICE_REJECTED、STORAGE_ERROR、RUNTIME_RESTARTED。受理前返回 JSON-RPC error；受理后通过 Operation 保存硬件失败。运行中 storage 错误不自动重试硬件写入。

## 验证

`cargo test --locked` 覆盖 Studio fixtures、固件编码、无效参数、旧状态帧、私有 discovery / 实例锁、实际 WebSocket、双客户端事件顺序、断开后的操作完成、幂等与并发、部分写入失败、显式初始化、重启和损坏日志。

`scripts/check-studio-client.py` 直接从 Studio dev 读取并编译三个原始 Swift Runtime 文件，使用 Rust 模拟器验证七个方法与全部动作形状。该测试不修改 Studio 工作区，也不会启动真实 BLE。

真机仍需验收：发现/权限与连接、7343/7344 通道、不同固件状态帧、亮度回读与旧固件拒绝、真实快捷键/宏/禁用效果、九种状态灯效、保存 ACK、写入中断连与重新初始化、设备断电重连后的真实持久化。不能以模拟器或 UI 成功代替这些观测。

## macOS 重连问题修复（2026-09-22）

症状：首次连接正常，但断开后持续 `DEVICE_NOT_READY`。分阶段日志确认底层 connect 返回 `Peripheral no longer available`。btleplug 的 CoreBluetooth 后端在断开回调中移除内部外设记录；保留 Rust Peripheral clone 并不能保留该注册。

修复：ModelX1 每次在 macOS 建立新会话前，通过 `retrieve_peripherals(identifiers: [原 ID])` 重新取得并注册外设，再执行 connect、服务发现和通知订阅。设备 ID 不变，断连后的配置基线仍按原规则失效。连接各阶段保留底层错误日志，wire 错误码维持兼容。

真实设备已复现原故障，并验证修复后的状态读回和重复断开/重连。回归命令（需要正在运行的 Runtime、macOS Swift 及 Studio dev）：

```sh
python3 scripts/diagnostics/check-device.py 'x1-DEVICE_ID' --reconnect
```

省略 `--reconnect` 仅检查当前状态。添加该参数会主动断开/重连所选设备并使其配置基线失效；脚本不写配置。探针使用 Studio 原始 IPC 客户端，等待真实 ready 事件，失败退出码为 1。本次证据只覆盖发现、连接、状态与重连，不代表完整硬件配置验收。

## 独立改键扩展

新增 `keymap.apply`，不受完整配置基线和亮度能力限制；共享现有 worker、操作日志和 ACK 确认。见 [改键 API](keymap-api.md)。

## 新固件配置自动读回

固件依据为 [Fireware-harness `076382b`](https://github.com/AhakeyAI/AhaKey-X1-hardware-source/tree/076382b2214289ac7bc1735d669d7de78730c4da)，其生产源码与已验收的 `70ca334` 相同。X1 通过 `0x9F` 匹配 catalog `x1-c582-hw1-p1-1.0.0-r001`，再用 `0x87` 读取四模式按键动作和描述、`0x88` 读取亮度和灯效。Runtime 仅实现这套配置读取协议。

每次完整读回只采集一轮：53 个字段查询加一次 catalog 查询，共 54 个只读请求；显式读取再刷新一次硬件状态，共 55 次交换。完整采集成功后发布，保留原始动作、描述和数值读取状态。总上限 45 秒，每次交换仍有 4 秒上限；预算不含 worker 前后的状态查询。设备 worker 串行执行读写；固件没有配置 revision，单轮读回不是原子快照，应保持 Runtime 为唯一配置客户端。

每次连接、重连、进程重启均重新读取。读取期间保持 connecting，完成后刷新状态和 baseToken、发布 configuration.changed 并进入 ready。可表示的完整读回经原有配置校验后成为当前会话基线。单键 status 2/3 保留该键未知，其他键继续读取；不能表示的动作、非 ASCII 描述保留原始字节。`taskLightMode` 为 null，因为 `0x98` 只设置、不支持查询。

catalog 是身份信息，实际结构化回复才能证明支持查询。通用 ACK 识别为不支持，未知身份不发送配置读取请求。错误长度、地址错配和超时使读取失败，超时后关闭旧会话。断连、外部亮度变化及成功写入会清除旧 readback；缓存不自动写回设备。

`tests/fixtures/x1-readback.json` 来自固定远端生产 C 查询分支的主机执行，输入为合成 RAM，并记录源码 SHA-256；它不是实物抓包。测试覆盖协议边界、稳定性、超时、实际认证 WebSocket 与 worker 的完整/部分读回、重连和重启。BLE MTU、大帧实际收发、真实配置效果和断电持久性仍需真机验收。

## CP2 OLED 上传扩展

当前增加 resource.begin/finish/abort、OLED 元数据与图片上传，以及 OLED 专用暂停/继续。文件经 WebSocket 二进制块传至本地资源库；图片解码在后台线程，设备操作复用现有唯一 worker 与持久 journal。协议、能力识别、资源范围、暂停恢复及验证边界见 [OLED API](oled-api.md)。OLED 受理中/执行中的操作在进程重启后变为 paused/unknown，保留资源供用户主动继续，不会自动写入。

按功能重构后的文件定位见 [代码目录说明](code-layout.md)；原有 Rust 导入路径和 WebSocket 消息保持兼容。


### LCD component edits

`oled.edit` accepts an operation ID, device ID, current configuration base token and one to four `items`. Each item contains a target, immutable prepared `resourceId`, and the exact `{profile, entry}` metadata frozen when editing began. Targets must be distinct and belong to one single-task mode (default plus three states) or the shared multi-task group. The legacy `oled.upload` contract remains available for existing clients.

The worker reads all proposed targets before writing, rejects changed baselines with `OLED_CONFLICT` and `oledConflict.current`, and checks each target again immediately before BEGIN. A reviewed overwrite is a new proposal with the explicitly reviewed metadata; it is compared again. A no-op target is still checked against its editing baseline.

`operation.changed` and `operation.get` include durable `oledReceipts`, one per verified slot, containing `{resourceId, baseline}`. Partial failure preserves earlier receipts. Clients clear only matching device/slot/resource/draft revisions; completed status alone is insufficient. Thumbnail provenance must match the current device, target, profile and verified resource metadata.

Pause retains the original proposal. Explicit resume reads all targets first, skips resources already verified on the device (including a lost COMMIT ACK), and rejects external changes to previously confirmed slots. Unknown writes are journaled before BEGIN; restart never blindly replays them. A persistent firmware writing state returns `RESOURCE_RECOVERY_PENDING` for recovery rather than starting another transfer. Receipts establish resource storage, not display-mode activation or power-loss persistence.

`resource.limitFrames` accepts `{resourceId, maxFrames}` with a limit of 1–12 and returns a prepared resource. It evenly samples whole frames, preserving the first and last when more than one is kept, and leaves the original resource unchanged. It performs no hardware operation. The Studio single-task completed artwork supplies its default slot through an eight-frame derived resource.

## 持续发现与多设备选择

BLE 发现任务在 Runtime 生命周期内持续运行，每台新设备登记独立 worker。快照的可选 `discovery` 与 `discovery.changed` 事件提供扫描状态；`device.scan` 合并手动重试请求。失败不清空已有设备，重复发现不重新初始化或改绑语音/审批，显式断开保持有效。完整字段、超时和兼容行为见 [发现契约](websocket-api.md#devicescan-与持续发现)。

## 按组件读取与混合能力

`configuration.readComponent` 提供按键、亮度和单模式灯效的受限读取，附带 `requestId` 与目标。组件读取最多一次、14 秒；原完整读取保留最多三次。部分旧查询不支持时保留其他组件观察值。每连接的 `capabilities.fields` 记录逐组件查询状态，配置事务只读取涉及的目标，逐字段记录验证要求并保留 ACK 与读回的区别。完整参数与兼容约定见 [组件读取](websocket-api.md#configurationreadcomponent)。
