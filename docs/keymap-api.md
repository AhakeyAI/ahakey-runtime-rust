# Runtime 独立改键

`keymap.apply` 通过正在运行的 Runtime 写入指定模式的一到四个键。
它复用设备 worker、ACK 确认、幂等 operationId、操作查询和持久化。
不要求完整配置基线或亮度读回；不会发送灯效和亮度命令。未显式提供 `description` 时不写描述。

先调用 `configuration.get` 获取当前 `baseToken`，即使 `configuration` 为 null
也能使用 token。它用于拒绝旧会话和并发修改，不表示完整配置已知。

```json
{
  "jsonrpc": "2.0",
  "id": "remap-1",
  "method": "keymap.apply",
  "params": {
    "operationId": "unique-id-for-this-write",
    "deviceId": "x1-DEVICE-ID",
    "baseToken": "from-configuration.get",
    "mode": 2,
    "keys": [
      {"index": 0, "action": {"type": "shortcut", "modifiers": [], "keyCode": 7}},
      {"index": 1, "action": {"type": "shortcut", "modifiers": [], "keyCode": 9}},
      {"index": 2, "action": {"type": "shortcut", "modifiers": [], "keyCode": 13}},
      {"index": 3, "action": {"type": "shortcut", "modifiers": [], "keyCode": 14}}
    ]
  }
}
```

API 的 mode 为 0..3，index 为 0..3；上例是 Studio 的模式 3、四键 DFJK。
每项支持 shortcut / macro / disabled；Voice（index 0）另支持 `{"type":"consumer","usage":207}`，其中 usage 是 Consumer 页码值，范围 1..1023，207 为系统听写。其他键和拨杆不能使用 Consumer。验证规则与完整配置一致。
只替换列出的键；未列出的键、其他模式、未指定的描述和灯光配置保留。
键位身份是固件索引，不是监听到的 HID usage。

返回 `{operationId,status}`，完成结果通过 `operation.get` 或 `operation.changed`
查询。同 ID 同内容返回原操作；同 ID 不同内容拒绝。键顺序和修饰键顺序会归一化。
修改设备时独占原有 worker，完整配置写入、改键和连接操作之间互斥。

X1 的普通键先清空互斥动作层，再写入新动作，最后发送 `0x04` 保存。
支持 `0x9E` K1 路由的固件使用独立存储，Voice/K1 必须经该事务写入；`0x73` 临时改变的 K1 值会在保存时被独立存储覆盖。Runtime 通过结构化能力查询选择正确通道，其他键不变。

设备具有读回能力时，保存前后均核验目标字段，保存后值不一致返回 `CONFIGURATION_VERIFY_FAILED`，不会报告 completed。旧固件只有 ACK 证据时，`configurationProgress.fieldsVerified` 为 0。失败不自动重发；写入前冲突的 effect 为 none，执行后的失败可能部分生效，结果为 unknown。
使用逐字段事务的未完成操作在重启后进入 paused / unknown / RUNTIME_RESTARTED；旧版无事务日志保留 failed 语义。恢复需要显式 `operation.resume`，详见[配置事务](configuration-transactions.md)。
旧版完整配置操作日志可由新版本读取；写入新类型日志后不要降级运行旧 Runtime。

成功后 baseToken 更新；若原本有完整配置，只更新其中对应键的动作和显式指定的描述。
原本未知的完整配置仍为 null，不伪造灯光或其他按键的值。
新固件的按键动作与描述通过 `0x87` 读回，Voice 还需要 `0x9E` 的真实路由。Consumer 在 `0x87` 中投影为空，不能据此显示“禁用”。Runtime 在 `configuration.get.readback` 中返回类型化动作；可用时另保留 102 字节 `voiceRoute`，用于核对未修改模式。
具有读回能力的设备在成功写入后保留保存后的新 readback；只有 ACK 证据时清除旧 readback，避免把写入前的字节显示成当前设备读回。实际按键输出和断电持久性仍需真机检查。此接口是直接替换指定键位，不是读取/备份旧绑定。

## Voice / Consumer 能力与保存

当前连接必须确认 K1 v1 的 flags=3、四模式，并成功读取路由，才会公布 `information.capabilities.consumerRoutes: "supported"`。Studio 据此提供“系统听写”；仅有旧 `k1Routes` 字段不能开启该选项。能力未知或明确不支持时，Runtime 拒绝 Consumer 写入，不使用普通键命令代替。

Voice 动作均走 K1 BEGIN/CHUNK/COMMIT，再执行保存并读回核对。修改一个模式前读取其余三个模式的真实路由，并在写入前持久保存这份基线；保存前后都验证其他模式未变化。检查点在重启后仍用于显式恢复；缺失该证据的旧 K1 任务不能直接续写。保护检查不增加用户修改的字段数。

系统听写由 macOS 处理，不启动 Studio 的 F18 录音。`keymap.edit` 现可携带 `voice: {baseline, settings}` 同时保存当前设备、模式的宿主预设；硬件核验后才提交宿主选择，冲突由 `voiceConflict` 返回。Fn/Globe 明确映射 F19，自定义 F18/F19 保持直发。详见[宿主预设](voice-and-hooks.md#设备与模式的宿主预设)。AhaType 云整理及旧版默认预设导入仍需补齐。

Consumer 扩展了 Action 联合类型，宿主预设和 Fn 恢复扩展了持久日志与输入组件协议；发布时须固定匹配的 Runtime、Studio 和 helper。新 Studio 可隐藏旧 Runtime 未提供的能力，但旧客户端不能自动理解新动作或日志。

## 使用正在运行的 Runtime

保持 Studio/Runtime 运行。以下客户端只走 IPC，不会另开蓝牙连接。
CLI 使用 Studio 的 1..4 模式编号，默认仅预览：

```sh
cargo run --locked --example runtime-keymap -- \
  --device-id x1-DEVICE-ID --mode 3 --keys dfjk
```

确认写入时添加 `--apply`。客户端自动取得当前 token，打印 operationId，
提交一次并等待终态。连接中断或超时后应查询该 ID，不能盲目换新 ID 重试。
`AHAKEY_RUNTIME_DISCOVERY` 可选择自定义 discovery 路径。

## Studio 单键编辑：`keymap.edit`

Studio 从 `runtime.hello.methods` 检查 `keymap.edit`。该方法使用相同的任务机制，但严格要求一个按键、完整目标动作与描述，以及明确的编辑基线。旧 Runtime 未提供此方法时，Studio 保留草稿并提示更新。

```json
{
  "operationId": "unique-editor-write",
  "deviceId": "x1-DEVICE-ID",
  "baseToken": "current-configuration-token",
  "mode": 0,
  "keys": [{
    "index": 1,
    "action": {"type": "shortcut", "modifiers": [], "keyCode": 9},
    "description": "Approve",
    "baseline": {
      "kind": "observed",
      "action": {"type": "shortcut", "modifiers": [], "keyCode": 4},
      "description": "Accept"
    }
  }]
}
```

`baseToken` 管理当前 Runtime 配置代际，`baseline` 保存用户进入修改时的设备值。刷新缓存不能替换编辑基线。首写前从硬件读取整个目标按键，动作和描述都必须等于基线；随后只写确实改变的字段，最后保存并读回核对。

冲突返回终态 `failed / CONFIGURATION_CONFLICT / effect:none`，Operation 的 `keymapConflict` 含 `{mode,index,current:{action,description}}`。采用读回值只更新本地草稿。确认修改时，用该读回值作为新请求的基线，取得当前 token 并使用新 operationId；Runtime 再次核对，期间又发生变化仍会返回冲突。没有跳过核对的 force 标志。

旧固件无法读回时，用户明确确认后可提交 `baseline:{"kind":"unverified"}`。已确认支持读回的设备不接受用此方式跳过基线检查。ACK-only 成功保留零验证字段；Studio 展示“已获确认，尚未读回”，保留草稿。保存后所有字段已验证且 `saveAcknowledged` 为 true 时，才清理对应版本草稿并显示“写入并读回成功”。

单键动作和描述属于同一任务，失败可能部分生效，不提供硬件回滚。其他键、模式、设备和亮度草稿不参与提交。旧 `keymap.apply` 请求与旧任务日志仍可读取；缺少基线的旧 Studio 草稿需重新核对，不能借新缓存补造历史基线。
