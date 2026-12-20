# Studio 与 Runtime 的设备控制扩展

客户端通过 `runtime.hello.methods` 判断当前实例是否支持下列接口。已有的 `device.connect`、`device.disconnect` 和持久化操作接口保持不变。

## device.control

每次请求由 `deviceId`、`connectionId` 和一个 `control` 对象组成。字段约束见 [DeviceControl](../contracts/runtime-v1/schema.json)。设备 worker 串行执行蓝牙命令。连接身份变化后旧请求失效。设置读回冲突返回 `SETTING_CONFLICT`，写完后不一致返回 `SETTING_UNCONFIRMED`。不会根据一次通用应答推断设置已经生效。

| control.action | 附加字段及结果 |
| --- | --- |
| reconnect | 同一设备断开并重新尝试连接，观察设备事件确认就绪 |
| readStandby / standby | 读取 minutes。写入同时传 baseline 和 minutes，允许 0、30、60、120 分钟。0 表示不自动待机 |
| mode | baseline 与 mode 均为 0 至 3，先查当前状态再切换并重新查询 |
| rename | name 为 1 至 15 个 UTF-8 字节。返回 acknowledged 后需重新扫描广播 |
| presentation | 传 multi 切换单任务或四槽显示。需要原生内置目录支持的协议标识、有效亮度和 19 个资源位置。切换多任务时先发送空快照，再同步当前任务。只返回命令应答 |
| readLights | 传 mode，返回固件顺序的九个 effects |
| light | 传 mode、state、baseline 与 effect，只修改一个状态并复核 |
| preview / stopPreview | 预览传 effect 1 至 16 和 brightness 1 至 100。五秒后在同一连接自动停止 |
| readRestore | 返回 restore，包含 handled、state、attempt |
| restore | 传完整 baseline、confirmed 和 usbPowerConfirmed。相同状态重新读取成功后只发一次开始命令。重复恢复使用 v2 的下一次尝试号 |
| verifyRestore | 只读。传完整 baseline，核对模式、按键、Voice 路由、待机、拨杆、亮度、灯效和屏幕资源，返回 defaultsMatch |

这些控制请求不会自动重放。丢失写入结果后重新读取状态。恢复命令的应答只报告固件尝试状态，不能代替独立核对。灯效定义使用 [STATES 和 EFFECTS](../src/configuration/model.rs) 的固定顺序。

## resource.preview

传本地已准备的 resourceId。Runtime 校验资源后返回同一标识和 rgb565 字段。每帧为 160 × 80 大端 RGB565 的十六进制字符串，不含传输槽填充，最多 12 帧。播放使用资源的 intervalMs。接口不读取键盘存储里的原始图片。

## hooks.hostEvent

在 hooks.event 的原始事件外增加 host 与 event 两个字段。host 只接受 orca、t3Code 和 lobeHub。审批由原始工具及事件类型决定，客户端仅在展示来源时使用 host。旧 Runtime 仍使用 hooks.event。监听组件只传宿主类别，进程路径和环境值留在本机。

## hooks.terminalEvent 和 hooks.foreground

本机终端内的 Hook 通过 `hooks.terminalEvent` 附带 `terminal` 数字标识与可选 `host`。标识由 `device`、`processGroup`、`leaderStartedSeconds` 和 `leaderStartedMicroseconds` 组成。未连接终端或方法不可用时沿用已有事件。标识仅保存在 Runtime 内存，快照不包含这些字段。

用户开启前台高亮后，Studio 通过 `hooks.foreground` 发送 `connectionId` 和当前的 `terminal`。标签切换、失去焦点时发送空值，未续期的标识六秒后过期。只允许一个仍有效的会话匹配，且仅更新四槽显示中的高亮位。不会选择或决定审批。

IPC 认证后的长读和只读复核有独立的并发上限。订阅事件与心跳可继续使用同一连接。硬件写入仍走原有串行请求路径。
