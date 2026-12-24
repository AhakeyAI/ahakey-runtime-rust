<div align="center">

<h1>⌨️ AhaKey Runtime</h1>
<h4>AhaKey 硬件的 Rust 后台：BLE 通信、设备状态与 Studio IPC。</h4>

<p>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-2024-000000?logo=rust" alt="Rust 2024 edition"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/async-Tokio-463B69" alt="Async runtime: Tokio"></a>
  <a href="#概述"><img src="https://img.shields.io/badge/hardware-AhaKey_X1-2563EB" alt="Hardware: AhaKey X1"></a>
  <a href="#开发"><img src="https://img.shields.io/badge/status-in_development-E9A23B" alt="Status: in development"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache_2.0-22C55E" alt="License: Apache 2.0"></a>
</p>

🇨🇳 简体中文 | 🌐 [English](docs/en/README.md)

[概述](#概述) · [快速启动](#快速启动) · [开发](#开发) · [贡献与许可](#贡献与许可)

</div>

## 概述

独立运行的 Rust 后台，对接 **AhaKey Studio dev 分支的 Studio Frontend target**。初版实现前端所需的七个 WebSocket / JSON-RPC 接口，采用“每个型号一个结构体”：`ModelX1` 实现真实 X1，`MockX1` 用于明确的模拟联调。

| 模块 | 已实现范围 |
| --- | --- |
| 发现 | 合并系统已连接外设和主动扫描结果，按平台外设 ID 去重 |
| 硬件 | GATT 连接、模式/状态及断线事件推送、串行命令/ACK、超时后重建会话及重连 |
| 配置 | 四种模式、快捷键/宏/禁用、ASCII 描述、九种状态灯效映射、全局亮度 |
| IPC | loopback WebSocket、私有 discovery/token、认证、一致快照订阅、有界连接和事件 |
| 操作 | 持久化受理、每设备独占、幂等、进度、终态与重启恢复 |
| 模拟器 | `--mock`，独立日志，实际经过 Rust IPC 与调度器，不使用蓝牙 |

OLED 图片与 GIF 上传见 [接口文档](docs/oled-api.md) 和 [Node.js 示例](examples/oled-upload.mjs)。

## 快速启动

下载程序与自动发布流程见[打包和发布说明](docs/releasing.md)。

应用开发请先看 [WebSocket 应用开发参考](docs/websocket-api.md)，包含发现、认证、全部 RPC 方法、事件、数据模型、错误恢复和可运行的只读客户端。

与新固件联调请先看 [蓝牙地址、内部架构与参数联调手册](docs/ble-integration-guide.md)。

```sh
cargo build --locked
cargo run --locked -- --mock
```

默认 discovery 文件：

```text
~/Library/Application Support/AhaKey/runtime/discovery.json
```

Studio 切换到 `dev`，用 Xcode 打开 `AhaKey Studio.xcodeproj`，选择 **Studio Frontend → My Mac**，按 **⌘R**。这个真实 IPC 客户端会连接 Rust 模拟器。

**Studio Frontend Mock** 使用 Swift 自己的内存模拟器，不连接 Rust；**AhaKey Studio** 是旧版完整客户端，仍拥有原有蓝牙后台。

独立测试目录：

```sh
cargo run --locked -- --mock --discovery "$HOME/.ahakey-runtime-test/discovery.json"
```

## 真机与首次初始化

停止旧版 Studio / Agent 对蓝牙的占用，然后运行：

```sh
cargo run --locked
```

开启蓝牙，允许承载进程的终端访问蓝牙。日志会打印稳定设备 ID：`x1-<平台外设 ID>`。可以通过 `--device-id` 固定选择；未发现设备时后台重试，IPC 仍可连接。

Windows 上可先在系统蓝牙设置中连接键盘，再启动 Studio。即使键盘已停止广播，Runtime 也会从 Windows 的已连接蓝牙设备列表读取名称和地址。主动搜索按 AhaKey 或 Vibe Code 名称识别候选设备，连接后核对配置服务 `7340`、写入特征 `7343` 和通知特征 `7344`。排查时可在 `--debug` 输出中查看 `ble.scanResults` 的系统识别数和去重后的键盘总数。

Runtime 以远端 [Fireware-harness `076382b`](https://github.com/AhakeyAI/AhaKey-X1-hardware-source/tree/076382b2214289ac7bc1735d669d7de78730c4da) 为固件基准。通过 `0x9F` catalog 识别设备，使用 `0x87` 读取按键动作与描述、`0x88` 读取亮度和灯效。首次连接、重连和进程重启后自动读取，单轮采集完成后通过 `configuration.get.readback` 提供。

catalog 作为设备诊断信息记录，不按固件版本白名单限制功能。配置读回与 OLED 资源分别通过结构化查询回复确认支持；已用 hw2 / 1.0.1 真机验证完整配置读回和资源元数据查询。

所有可写字段均可读取且能表示时，Runtime 自动建立完整 `configuration` 基线；超长按键或不可表示的数据保留未知。读回不完整时仍可独立改键；需要显式建立完整基线时，提供**四个模式及全局亮度的完整配置**并指定设备：

```sh
cargo run --locked -- --device-id 'x1-替换为发现的ID' --initialize /绝对路径/configuration.json
```

可先从协议样例提取一份，再自行修改后执行初始化：

```sh
python3 - <<'PY'
import json
from pathlib import Path
source = json.loads(Path('contracts/runtime-v1/fixtures/configuration.json').read_text())
Path('initial-configuration.json').write_text(json.dumps(source['configuration'], indent=2) + '\n')
PY
```

## Windows 本地语音

使用 x64 MSVC 工具链、CMake 和 LLVM（libclang）运行 `cargo build --locked --bins`。Windows 依赖由 Cargo 按目标选择。Studio 随内置 Runtime 启用 `--input-monitor`，独立运行时此参数开启 AhaKey F18 监听。手动试录不依赖键盘。`--mock` 不启动原生采集。

- `voice.control` 的 `refresh` 和启动流程只检查本地文件。若安装包内置了模型，优先校验并读取 Runtime 旁的 `models/ggml-base-q5_1.bin`，无需下载。`permissions` 可按用户请求下载 [Whisper Base Q5_1 多语言模型](https://huggingface.co/ggerganov/whisper.cpp/blob/main/ggml-base-q5_1.bin) 到 `%LOCALAPPDATA%\AhaKey\runtime\models\ggml-base-q5_1.bin`。也可离线复制文件后刷新。加载前校验 59,707,625 字节和 SHA-256。模型随进程缓存。
- `voice.microphone=granted` 表示找到可用的默认输入配置，开始录音时由系统检查麦克风权限。`voice.speech` 返回 `missing`、`loading`、`downloading`、`granted`、`invalid`、`storageError`、`downloadFailed` 或 `loadFailed`。
- 录音在内存中混为 16 kHz 单声道，最多 120 秒。松开或停止后使用 CPU 识别中文、英文或日文。沿用共享会话 ID、手势、取消、保留结果和复制回执。只在启用 AhaType 且当前模式和手势选中整理时发送文字。开启自动输入后，只有实体语音按键的会话才会绑定原输入框。Windows 在输出前核对前台进程、窗口、控件和可编辑状态。密码框、输入目标变化或无法核对时保留结果供复制。
- Windows 模型回归可将模型和一段含“今天”及“中文”的 16 kHz 单声道、f32 小端 PCM 文件 `zh.f32` 放在同一目录，设置 `AHAKEY_TEST_VOICE_DIR` 指向该目录，再运行 `cargo test --locked --lib platform::windows -- --include-ignored`。该测试模拟 F18 按下和松开。麦克风权限、实体键及断开重连需在 Windows 真机验证。

## 开发

在仓库根目录运行 `cargo quick`，用模拟设备快速检查按键语音、审批、配置写入、OLED 和断线恢复等核心流程。它复用全量回归中以 `smoke_` 开头的集成测试。只测某个模块时用 `cargo test --locked --test runtime hooks::`，把 `hooks` 换成对应模块名。

提交前运行全量回归和静态检查。macOS 真机蓝牙扫描需单独运行 `cargo test --locked --test ble_discovery -- --ignored`。

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
python3 scripts/check-studio-client.py --studio '../AhaKey Studio'
```

| 文件 | 职责 |
| --- | --- |
| `src/main.rs` / `app/` | 启动入口、参数解析、信号与退出 |
| `src/platform/macos/` | CoreBluetooth 连接与配对、终端身份、启动 `native/macos/` 的输入和语音助手 |
| `src/platform/windows/` | Windows 蓝牙设备发现、运行目录、Hook 路径、Raw Input 语音键监听、WASAPI 录音和 Whisper 本地转写 |
| `src/platform/portable.rs` | Windows 等平台复用的标准蓝牙连接逻辑及无终端追踪时的行为 |
| `src/ipc/` / `wire.rs` | WebSocket 收发、认证、订阅、RPC 分发与对外数据 |
| `src/configuration/` | 配置、动作、读回和独立改键模型 |
| `src/runtime/` | 设备所有权、工作循环、配置和图片操作调度 |
| `src/oled/` | 图片解码、RGB565 编码、本地资源和二进制文件接收 |
| `src/operation.rs` | 操作请求身份、状态及幂等比较 |
| `src/storage/` / `discovery.rs` | 持久日志、崩溃恢复、私有发现文件和实例锁 |
| `src/ahakey/` | 设备容器、Hardware 接口、模拟器和公共状态 |
| `src/ahakey/x1/` | X1 连接、命令编码、通知、配置读回与图片协议 |
| `src/input/` | HID 状态模型和原生 helper 进程管理 |
| `src/protocol/ble.rs` | 设备发现与型号选择 |
| `tests/runtime/` | 按 IPC、配置、图片、改键、事件、存储分组的测试 |

新型号新增自己的结构体，实现 `Hardware`，提供匹配规则、配置编码、状态解析和确认条件。IPC 和调度器不编码 X1 字节。详细约束与真机验收见 [初版架构](docs/runtime-v1.md)。

## 贡献与许可

欢迎通过 [Issues](https://github.com/ZephyrKeXiner/ahakey-runtime-rust/issues) / [Pull Requests](https://github.com/ZephyrKeXiner/ahakey-runtime-rust/pulls) 贡献设备支持、协议处理、测试和文档。

真机反馈请附 OS、Rust 版本、设备/固件型号、复现步骤和脱敏日志。提交改动时执行上述检查，区分自动测试与真机观察；保持中英文 README 同步。

[Apache License 2.0](LICENSE)。

## Runtime 独立改键

`keymap.apply` 可直接修改指定键位，不要求完整配置基线或亮度支持；复用设备 worker 和持久化操作。见 [改键 API 与 IPC 客户端](docs/keymap-api.md)。

完整职责划分与文件定位见 [代码目录说明](docs/code-layout.md)。

`configuration.patch` 支持独立修改亮度与指定键描述，不要求完整配置基线，不重写键位或灯效。见 [字段级接口与验证范围](docs/configuration-patch-api.md)。 Studio 的 `brightness.edit` 另外要求冻结编辑基线或明确的旧固件覆盖确认，提供写前冲突与写后读回结果。

X1 配置任务支持按完整字段暂停、持久化恢复与核验后续写，见 [配置事务](docs/configuration-transactions.md)。
