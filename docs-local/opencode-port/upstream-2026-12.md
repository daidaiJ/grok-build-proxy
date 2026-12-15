# opencode 上游更新评估（v2.4.2 → v2.5.1，2026-12）

> **状态：调研入库（2026-12-15）；纯文档。**
> 基线：`plugin-harness-survey-2026-11` 的 opencode `v2.4.2` + `dev eeeeeaa0db3c1`（2026-11-28）；
> `opencode-port/README.md` 的 TUI 快照仍为 `v2.0.32`（2026-10-17）。
> 本次覆盖：`v2.4.3`–`v2.5.1`（2026-11-29 至 12-09）与 `opencode-native`
> `cli-rs-v0.1.0-preview.1`–`.6` / `process-daemon v0.6.1`（12-08 至 12-11）。
> **依据：官方 release notes / PR 编号；未重新读源码，未运行。**

## 0. 结论

opencode 这一轮最值得拿的是 **automations（提示/脚本/命令 + 定时/cron/MCP 事件）**、
**MCP Events 的 push/心跳/重连**、**跨客户端状态同步与 server pairing 策略**，以及
**fork/revert 保留 prompt cache 的边界语义**。前两项与 `scheduled-headless-runner.md`
Tier B / 调研 B1 直接同域；pairing 策略给 HAPI §9 另一个可对照模型。

## 1. 调度与自动化（对照 scheduled-headless-runner / B1）

| 更新 | 内容 | 对本仓的判断 |
|---|---|---|
| **Automations**（v2.4.0，#65296/#65186） | agent 可安排 prompt、Code Mode 脚本或固定 shell 命令，触发形态：一次、interval、cron、或连接的 MCP server 推送事件；`/automation` + automation 工具；shell 动作在**创建时一次性审批**，记录每次运行的退出码与输出；`"automations": false` 可关 | 与 fork Tier A loop 相近但多了 shell 动作和 MCP 事件。**不照搬"模型可创建常驻 shell"**（fork Tier B 威胁模型要求本地用户确认）；可借：创建时固化审批、逐 run 退出码/输出台账、全局关闭开关 |
| **MCP Events**（v2.4.0，#65271/#65673） | 遵循 MCP Events beta 推送：参数校验、心跳、自动重连；事件过大超出 prompt 时跳过该事件但 automation 继续运行 | B1 事件/webhook 信任边界与 v2 参考：签名/参数校验、心跳、重连、超限丢弃而非中断任务 |
| **Automation 运行面**（v2.4.3/2.4.5/2.4.6） | Automations 视图跨 server 查看计划/事件触发、所属文件夹与目标会话，可暂停/恢复/删除（#66393）；Run now 立即跑且不移动计划（#68034）；点击后实时显示 running 并每秒轮询（#68521）；subagent prompt automation 可设目标 model 并报告 running（#68503/#68521）；scheduler 在存储失败后存活（#68145） | Tier B 验收/调度页参考：pause/resume/delete/run-now（不顺延下次）、逐 run 状态、存储故障恢复 |
| **事件唤醒去重**（v2.4.3，#66332） | 修复 watched status 突发导致同一会话被多次唤醒 | 对应 B3 合并唤醒 / workId 去重；HAPI 通知去重 |

## 2. 多端协同 / server pairing / 跨客户端

| 更新 | 内容 | 参考点 |
|---|---|---|
| **Pairing 策略**（v2.4.5/2.4.6，#68919/#69039/#68034） | `experimental.server.pair` managed policy 可禁止配对链接、配对会话、非 loopback 请求与远程 tunnel，同时保留本地访问；配对的会话保持登录直到 **server password 变更**；Desktop/TUI 可修改 pairing 地址 | HAPI §9.2 设备配对/撤权模型：把"改密码即吊销所有配对"作为全局撤销手段，另可加管理员策略关闭远程访问；本地 loopback 不受影响 |
| **跨客户端模型/agent 同步**（v2.5.1，#69482） | composer 的 model / agent picker 在另一个客户端改变会话模型/agent 时同步更新 | HAPI §5/§6.2 多端会话状态同步（同一会话设置变更 fanout） |
| **MCP 连接池**（v2.5.0，#68977） | 远端 MCP server 在同一配置下跨所有打开目录共享一条连接；`pool: false` 单独关闭；按 2026-07-28 协议池化 | HAPI runner 多会话/多工作区共享 MCP 连接，减少连接数；凭据隔离与断线恢复仍需按 fork 现状核对 |
| **权限/队列幂等语义**（v2.4.4/2.4.5/2.5.x） | 重复 permission request ID 返回 409（#68073）；新权限请求不再替换屏上旧请求、长列表可滚动（#68043/#68139）；拒绝权限干净结束回合、失败工具停止并行兄弟、断流不遗留 open step（#68079/#68077）；重启续跑时 queued prompts 保持排队、移动空闲会话不唤醒、删除/移动会话取消 pending forms 与审批（#67880/#68090） | 直接支撑 addendum B2/B3：审批请求 ID 幂等、审批队列不丢、Stop/拒绝作用域、重连后 pending 状态恢复 |
| **Session 取消/中断**（v2.4.x） | `full_codemode` 下工具可 `session.interrupt` 停止另一会话及其后台任务与子代理（#65718）；`session_info_update` 经 ACP 转发 goal 变化（#68394） | HAPI 跨会话控制参考；fork 不需要跨会话互杀默认能力 |
| **原生客户端**（cli-rs previews / process-daemon 0.6.x） | `opencode-native` Rust CLI 预览版（0.1.0-preview.1–.6）+ `process-daemon` 包；与 server 同版本配对、旧 server 重启时终端与后台任务保持运行、会话自续但可能重复步骤 | 观察项：Rust host/client 与 daemon 生命周期；不作为当前 fork 移植候选 |

## 3. 上下文/缓存与会话语义

| 更新 | 内容 | 对本仓的判断 |
|---|---|---|
| **revert/fork 指令状态**（v2.5.0，#69000；v2.5.1，#68219） | fork 与 revert 从边界处的指令状态开始，使 revert 保留 prompt cache；revert 在消息位置切分，保留其后的 queued/steered prompt 顺序 | 与 fork rewind/context snapshot/interjection 直接相关；"按边界重建指令状态以保缓存"可对照 `dsh-port` in-history 思路 |
| **媒体/载荷自动恢复**（v2.4.6，#68824/#69008） | provider 拒绝过多附件或请求体过大时，先裁旧内联媒体，再回退压缩；学习 route/session 上限并保留 cache headroom；密码保护 PDF 发送前拦截；图片 MIME magic 校验 | token/缓存保护式降级策略，可作为 HAPI/runner 媒体上限的参考 |
| **Blob 生命周期**（v2.4.0/2.4.4/2.5.1） | 存储 blob 一周后删除，`GET /api/experimental/blob/:id` 返回 404；项目内副本不动；Blob API 加 SHA-256 内容去重；hash 迁移遇临时读错下次启动重试（#69195） | HAPI 资源/Blob 接口 TTL、去重与失败重试参考 |
| **Code Mode 演进**（v2.4.6/2.5.1） | `classify` Code Mode tool（有 decision model 时）、`opencode.models` 增加 `"decision"`；`opencode.session.interrupt` 无需 full_codemode；psychoscript 0.11→0.15；中断子调用与错误分开记录、顶层调用按 schema 修复；`context.tool.call` 保留校验/hooks/权限（#66919） | 与 fork `codemode-monty` 方向同域；重点看"工具嵌套调用保留权限/hooks"与"中断子调用单列" |
| **会话/上下文可视化**（v2.4.3/2.4.6） | 移动端 push 包含 question/answer/error/permission 详情；`/usage` 显示 Go 5h/周/月额度窗口；工具结果截断后输出顺序调整等 | HAPI 移动端通知/用量面板参考 |

## 4. 不移植 / 仅记录

- opencode 桌面浏览器面板、视频生成、Claude Agent provider、OpenCode Go 订阅、语音等
  产品面功能：不进本仓。
- 新 TUI 设计默认开启、Desktop 浏览器 pane、快捷键 chord、主题/把手等：属 TUI/桌面视觉，
  与 `opencode-port/README.md` 的 TUI 候选分开，不因多端目标升格。
- `opencode-native` / process-daemon 作为观察项，不立项。

## 5. 建议

1. Tier B 设计补齐时吸收：创建时一次性审批、逐 run 退出码/输出台账、pause/resume/
   run-now（不顺延计划）、run 状态实时查询、存储失败恢复、MCP Events 心跳/重连/超限跳过。
2. HAPI 多端：pairing 全局撤销（改密码）+ managed policy 关闭远程；跨客户端模型/agent
   状态 fanout；重复 permission ID 409；审批队列不覆盖；revert/fork 保缓存语义。
3. 更新 TUI 快照（v2.0.32 → v2.5.1 差分）另开一轮再评估，避免把 2.4/2.5 的
   Desktop/Web 功能误算成 TUI 候选。

## 来源

- GitHub Releases：`https://github.com/anomalyco/opencode/releases`
  （`v2.4.2`–`v2.5.1`、`cli-rs-v0.1.0-preview.*`、`process-daemon-v0.6.1`，2026-12-15 抓取）。
- 相关：[README.md](README.md)、[`../agent-cli-tracking/notes/opencode.md`](../agent-cli-tracking/notes/opencode.md)、
  [`../scheduled-headless-runner.md`](../scheduled-headless-runner.md)、
  [`hapi-multi-device-addendum.md`](../agent-bot-design-survey-2026-12/hapi-multi-device-addendum.md)。
