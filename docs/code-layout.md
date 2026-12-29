# Runtime 代码目录

代码按功能分组。调用方通过稳定的公开入口使用各个模块，内部文件按模型、执行和外部接口分工。

## 功能定位

| 功能 | 目录 / 文件 | 负责什么 |
| --- | --- | --- |
| 程序启动 | `src/app/` | 解析参数、加载显式初始化配置、启动后台任务、处理退出信号 |
| 设备发现 | `src/protocol/ble.rs` | 查找已连接设备、扫描、匹配和注册 X1 |
| 建立连接 | [runtime/connection.rs](../src/runtime/connection.rs) | 校验连接读回结果和最新状态，按当前连接意图发布就绪状态 |
| 设备所有权 | `src/runtime/worker.rs` | 唯一持有 Hardware 的循环，串行处理连接、读取和写入 |
| 读取与取消 | [runtime/observation.rs](../src/runtime/observation.rs)、[readback.rs](../src/runtime/readback.rs) | 管理读取占用、取消信号及配置采集和重试 |
| 状态与事件 | `src/runtime/state.rs`、`device.rs` | 快照、事件顺序、输入状态、连接意图、设备状态及基线失效 |
| 配置与改键 | `src/configuration/`、`src/runtime/configuration.rs` | 配置模型、校验、作用范围、读回模型与设备写入调度 |
| 图片处理 | `src/oled/` | 图片解码、RGB565 编码、哈希、资源存储和二进制文件接收 |
| 设备图片上传 | `src/runtime/oled.rs` | 查询、上传、进度、核对及有限重试 |
| 操作管理 | `src/operation.rs`、`src/runtime/operations.rs` | 请求身份、幂等、持久受理、设备预留、暂停与继续 |
| WebSocket | `src/ipc/` | 监听、认证、订阅、文件传输和请求分发 |
| 协议方法 | [ipc/method.rs](../src/ipc/method.rs) | 握手能力清单、方法解析、可并发读取的范围和诊断名称 |
| 语音 | [voice/mod.rs](../src/voice/mod.rs)、`src/runtime/voice.rs` | 录音会话、按键策略、转写结果交付，以及与 Runtime 状态的同步 |
| 硬件接口 | `src/ahakey/hardware.rs` | Runtime 与具体型号之间的 Hardware 接口 |
| X1 实现 | `src/ahakey/x1/` | GATT 会话、命令编码、通知、状态解码、配置读回和 OLED 协议 |
| 模拟设备 | `src/ahakey/mock.rs` | 无蓝牙的显式 X1 模拟器 |
| 输入观察 | `src/input/`、`native/macos/InputMonitor.swift` | HID 状态和原生 helper 进程管理 |
| 持久化 | `src/storage/` | 操作 journal、重启恢复和私有文件原子替换 |
| 进程发现 | `src/discovery.rs` | discovery 文件、私有目录与实例锁 |
| 诊断 | `src/debug.rs`、`scripts/diagnostics/` | 有界日志、手动真机观察工具 |
| 对外数据 | `src/wire.rs` | 投影设备和配置文档，重导出协议方法清单及操作类型 |

## 一次调用经过哪里

```text
上位机
  → ipc/session：接收消息、超时与事件发送
  → ipc/client：认证、订阅与连接所属文件接收状态
  → ipc/dispatch：将业务请求交给 Runtime
  → runtime/operations：校验、幂等、持久受理与设备预留
  → runtime/worker：串行执行设备任务
  → runtime/configuration 或 runtime/oled：执行具体业务
  → ahakey/Hardware → ahakey/x1：编码、BLE 交换与设备确认
```

设备通知经 X1 通知处理进入 Runtime 状态，再由订阅事件返回上位机。文件准备经 `oled/transfer`、`codec` 和 `resources`，在显式提交设备上传之前不触碰硬件。

## 子目录的职责

- `configuration/model.rs` 保存可写配置、动作校验和合并；`apply.rs` 管理完整写入组与 scope；`readback.rs` 表达实际读到的字段；`keymap.rs` 表达独立改键。
- `oled/model.rs` 保存目标、资源和设备元数据；`codec.rs` 处理图片；`integrity.rs` 计算哈希/CRC；`resources.rs` 处理磁盘资源；`transfer.rs` 管理连接所属文件块。
- `ipc/server.rs` 管理监听与握手；`session.rs` 只负责 socket 收发；`client.rs` 管理认证和订阅；`resources.rs` 处理资源 RPC；`protocol.rs` 定义严格请求信封与错误；`dispatch.rs` 分发设备业务。
- `ahakey/x1/connection.rs` 管理会话与交换；`adapter.rs` 实现 Hardware；`commands.rs` 编码命令；`transport.rs` 是读回与上传共用的内部命令接口；其余文件分别处理通知、状态、配置读回和图片协议。
- `storage/journal.rs` 管理记录与恢复；`atomic.rs` 是 discovery、journal 和图片资源共用的私有文件原子写入实现。

新增功能时，将参数和数据放入对应功能模型，将执行流程放入 Runtime 对应功能文件，将固件字节处理留在具体型号目录。WebSocket 收发循环不编排设备步骤，图片处理不自行建立蓝牙连接。

## 断开与重连

[worker.rs](../src/runtime/worker.rs) 串行操作硬件。自动连接和手动连接都经过 [connection.rs](../src/runtime/connection.rs)。配置读回可能持续多帧，完成时要用最新的通知核对亮度，再持有状态锁核对连接意图。期间用户主动断开时，不能发布这次连接的就绪事件或配置。

建立新连接后，旧的失败或取消记录不再代表新连接的读取结果。用户显式发起的读取由 [readback.rs](../src/runtime/readback.rs) 跟踪，内部重试保留原请求 ID。取消应答要等设备释放读取占用。

[observation.rs](../src/runtime/observation.rs) 将带 `readId` 的拨杆、OLED 和设备控制读取绑定到本次应答。客户端离开时，`PendingReply` 只通知本次读取停止，X1 等当前蓝牙交换结束后再释放占用。异步配置读取和已受理写入有各自的任务记录，客户端断开后仍可查询。

## 写入与恢复

1. [operations.rs](../src/runtime/operations.rs) 统一受理新建、显式初始化和续写。新建请求先规范化，再核对操作 ID 和内容。OLED 检查资源时释放状态锁，回来后再次检查重复请求。已受理任务即使丢失本地素材也能返回原回执。
2. 受理先预留设备队列容量，再由同一个后台任务持有状态锁，依次保存日志、标记占用、投递任务、发布事件。等待回执的调用方退出不会中断这段流程。续写保存失败时恢复完整的暂停记录。
3. [journal.rs](../src/storage/journal.rs) 在启动时核对索引、请求、回执中的操作 ID 和设备 ID。身份冲突返回 `STORAGE_CORRUPT` 并保留原文件。恢复的暂停任务由用户确认后再按原 ID 继续，续写前重新核对硬件。

## 新增协议方法

1. 在 [方法清单](../src/ipc/method.rs) 声明枚举项和线上名称。握手、请求解析与日志都从这里读取名称。引导方法 `runtime.hello` 单独处理。
2. 在 [dispatch.rs](../src/ipc/dispatch.rs) 匹配业务方法。认证、订阅和文件传输由 [client.rs](../src/ipc/client.rs) 按连接管理。新增参数使用严格解码，保持错误码兼容。
3. 默认按连接顺序执行。仅将允许并发的独立读取纳入 `observation_limit`，保留取消请求的处理容量。更新 [协议文档](runtime-v1.md) 和相应集成测试。

## 语音会话

[voice/model.rs](../src/voice/model.rs) 定义偏好、手势和视图。[controller.rs](../src/voice/controller.rs) 管理会话生命周期。实体手势在 `controller/input.rs` 判定，原生消息由 `controller/events.rs` 处理，结果交付由 `controller/output.rs` 决定。

录音开始时确定本次是否允许自动输入。试录没有实体手势，不能触发自动粘贴。异步结果按会话 ID 归属，晚到的结果不能覆盖新会话。平台录音和粘贴的实现留在各平台适配层。

组合触发模式下，下一次按下 Voice 键时就开始判定短按或长按。若上一句仍在转写或整理，控制器将它移交后台，按原会话 ID 保留结果。上一句返回时不能清除新按键的计时器，也不能自动粘贴到新的输入位置。

## Rust 路径兼容

原有导入继续可用，内部代码使用新的功能位置：

| 原有路径 | 实际位置 |
| --- | --- |
| `keymap::*` | `configuration::keymap::*` |
| `mutation::Mutation` | `operation::Mutation` |
| `wire::Operation` | `operation::Operation` |
| `ahakey::model_x1::ModelX1` | `ahakey::x1::ModelX1` |
| `protocol::x1::*` | `ahakey::x1::commands::*` |
| `ahakey::oled::State` / `Entry` | `oled::State` / `Entry` |
| `ahakey::state::X1State` | `ahakey::x1::state::X1State` |

兼容通过模块导出完成，没有增加第二套实现。

## 测试与辅助代码

`tests/runtime/main.rs` 把模拟设备、输入、语音、审批、配置、OLED 和 WebSocket 等集成测试合并到一个测试程序，按模块并行运行。`support/` 共享客户端、事件等待、图片样本和测试设备。模拟超时与重连使用 Tokio 虚拟时钟，网络与子进程测试使用真实时钟。

- `cargo quick` 在仓库根目录运行带 `smoke_` 前缀的核心用例。
- `cargo test --locked --test runtime hooks::` 单独运行审批模块。将 `hooks::` 换为 `voice_gestures::` 即可测试语音按键。
- `cargo test --locked` 运行完整自动回归，包含快测。
- `tests/ble_discovery.rs` 保留独立的 macOS 真机蓝牙扫描，需授权后运行 `cargo test --locked --test ble_discovery -- --ignored`。

`examples/` 是开发者调用示例；`scripts/` 是联调和诊断工具；`native/macos/` 保留原生输入 helper。它们与生产 Rust 模块分别维护。

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```
