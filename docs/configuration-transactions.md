# 配置写入的暂停、核验与续写

X1 的 `keymap.apply`、`keymap.edit`、`configuration.patch`、`configuration.apply` 现在使用逐字段事务。受理仍沿用原请求和 operationId；`operation.pause` / `operation.resume` 控制同一任务，不新建写入请求。Operation 出现可选 `configurationProgress` 时表示该任务支持配置续写；旧型号/旧 journal 未启用事务的记录保留原有失败语义。

## 写入与暂停

亮度、单个键位动作、单个描述是各自的字段；当前固件灯效必须按一整个模式的九种状态写入，因此是一个不可分组。键位动作的清除旧层、设置新层两帧也不可在用户暂停时拆开。固件没有可回滚事务，已执行字段不会因暂停回滚。

Runtime 在第一条设备写入前持久化原始观察值、已确认字段和在途字段；每个字段执行前后更新 journal。暂停在当前完整字段完成后生效，剩余字段与保存命令不发送。关 Runtime 时同样请求暂停。退出 Studio 不会暂停 Runtime。

新事务失败进入 paused / unknown，保留原任务；基线冲突等写入前拒绝仍为 failed。Runtime 崩溃后在途事务恢复为 paused / unknown / RUNTIME_RESTARTED，禁止自动重放；显式继续前必须核验设备。

## 首写与继续前核验

支持读回的设备首写前、所有事务继续前，通过型号适配器重新读取设备配置，逐个比较全部目标字段，完成所有比较后才允许任何写入：

- 当前值等于目标值：跳过该字段，不能仅凭旧 ACK 跳过。
- 当前值等于任务受理时的已知原值：允许续写。
- 当前值无法表示：停在 CONFIGURATION_UNVERIFIABLE。
- 当前值既不是原值也不是目标值，或原值未知且当前值不等于目标值：停在 CONFIGURATION_CONFLICT，保留外部修改。用户需显式读取、核对后创建新的修改任务。

Studio 单键编辑额外携带开始编辑时的完整动作和描述基线，首写必须整体匹配。冲突回执携带这次读到的值，采用和再次确认覆盖都以它为准；不会用 Runtime 新缓存替换用户的编辑基线。详见 [keymap.edit](keymap-api.md#studio-单键编辑keymapedit)。

Voice 编辑的可选宿主提案另携带 `voice.baseline`。它在任何硬件写入前与持久保存的设备×模式策略比较，变化返回 `voiceConflict`。硬件保存失败时不更新宿主策略；成功时策略和完成回执在同一 journal 保存中提交，保存失败恢复原宿主策略。Fn 的实时映射回执单独记录，不用硬件保存 ACK 代替 OS 映射证据。

若清除/设置动作两帧之间丢失连接，设备可能处于第三种中间值；不将它推断为本任务所有，仍按冲突处理。重发原写入请求只返回原记录；继续必须显式调用 operation.resume。

继续时若所有字段已经一致，只执行尚未得到确认的保存步骤。保存 ACK 丢失时读回不能证明 Flash 持久性，因此再次继续可重发一次保存命令，但不重写已一致字段。每次继续只执行一次计划；不会盲目重试失败的写入。

## 完成证据

`configurationProgress` 包含 fieldsTotal、fieldsAcknowledged、fieldsVerified、phase 和 saveAcknowledged。phase 为 writing / verifying / saving / paused / complete / failed。字段确认数和验证数分别表示 ACK/读回证据；saveAcknowledged 只表示保存命令的 ACK，不表示断电保留已验证。

已经确认设备具有读回能力时，写完后验证全部目标字段，再发送保存命令，并在保存 ACK 后再次读回。只有保存后的目标值仍一致，任务才完成；不一致返回 `paused / CONFIGURATION_VERIFY_FAILED`，不能凭保存前的值或保存 ACK 报告成功。失败或基线失效不会清除已确认的读回能力，下一次写入仍须核验。

成功任务保留保存后的新 readback，连续写入复用该观察基线。没有读回能力的旧固件仍可完成首次明确写入，但 fieldsVerified 为 0；暂停后的续写必须有读回证据。MockX1 没有硬件读回，所以首次写入只有 ACK 证据，续写将暂停为不可核验，不伪造读取值。

支持 `0x9E` K1 路由的固件将 Voice/K1 独立持久化；适配器把 K1 动作字段编码为 begin/chunk/commit 事务，同一字段内不能暂停。其他键位、描述和灯效仍使用原命令。K1 能力来自带 nonce 的结构化查询，不按 catalog 版本推断。

K1 动作强制要求真实路由读回，不能以 ACK-only 完成。局部修改时，计划同时列出未修改的 Voice 模式，预检读取其 102 字节原始记录并写入检查点 `voiceGuardValues`。保存前后核对这些记录，防止保存过程改动其他模式；守卫模式不计入修改字段数量。显式恢复须与持久基线一致，发生变化返回 `CONFIGURATION_CONFLICT`，旧检查点缺失这份证据则返回 `CONFIGURATION_UNVERIFIABLE`。丢失 COMMIT 回执后先重连、重新读取，再显式恢复；已一致的目标不会再次 COMMIT。

完整读回最多受适配器 45 秒和事务 50 秒超时约束。期间设备 worker 独占，暂停在本次读取结束后处理。该事务没有通用取消或自动回滚。设备真实保存持久性、暂停后的键盘输入恢复，以及蓝牙中断的实际表现仍须真机验收。

## 验证

`tests/runtime/configuration_transaction.rs` 还覆盖编辑基线经过缓存刷新、动作描述联合保存、描述单独修改不重写动作、覆盖后的再次冲突、旧固件 ACK 与已支持读回时禁止无基线绕过、WebSocket 编辑契约，以及字段边界暂停、原任务重启恢复、在途日志恢复、丢失字段/保存 ACK、保存时回退旧值、连续写入保持读回核验、外部冲突、完整模式的字段核验和 WebSocket pause/resume。`src/ahakey/x1/commands.rs::transaction_plan` 定义型号专属分组，`src/ahakey/x1/k1.rs` 负责 K1 独立存储事务；Runtime 不解析硬件帧。

## 按字段选择读回

事务从计划中的亮度、按键动作/描述和灯效生成去重查询目标，动作与描述共用该键的一次查询。K1 动作修改另读取其余模式的 Voice 路由作为保护基线；其余查询仅覆盖涉及的组件。未知亮度使用 `null`，部分配置不能生成完整基线。

检查点新增可选 `verifyFields`，分别记录字段的读回要求；已有观察或明确支持的字段必须验证，明确不支持的字段仅计 ACK。旧日志缺少该数组时按原 `readbackRequired` 恢复。显式初始化可以包含这两类字段，`fieldsVerified` 如实返回已验证的数量。结果未知的恢复仍重新核对全部目标，不自动重放不可读字段。
