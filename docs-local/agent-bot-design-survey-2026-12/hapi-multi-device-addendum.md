# 多端协同设计对照：调研包 × HAPI Web Shell 架构期望

> **状态：设计对照（2026-12-15）；纯文档，无代码改动。**
> **对照对象：** `D:\pro\agent-teams-docs\hapi-grok-build-web-shell-task-gui-architecture.md` v1.0（下称“目标文档”）。
> **调研依据：** 本目录 `README.md` 的 B2 / B3 / B5 / B7 与来源快照（Grok Bot `a9f633e09d49`、
> Codync `ac4f939b5225`、OpenClaw `df834ba4a32e`）。目标文档中的 HAPI / fork 现状本轮未重新核码。
> **标注：** 未特别标注的机制来自上述源码/官方文档；【设计建议】为基于源码机制推导、未在来源中直接实现。

## 结论

目标文档的多端期望与本调研的 B2（审批时序）、B3（投递幂等/唤醒）、B7（多客户端协议）高度重合。
目标文档已经写出了大方向：快照 + 增量 + 游标、资源引用、单写者终端、审批与发送幂等、SSE 断线恢复。
需要补进文档和实现契约的是**状态机细节**，主要 6 处：

1. 审批的 **turn epoch / CAS / 结算幂等**（B2，Grok Bot + Codync）
2. 发送与重试的 **nonce 账本与退化边界**（B3，Grok Bot）
3. 能力协商之外的 **旧客户端写回兼容规则**（B7，Codync）
4. **设备配对与逐设备撤权**，以及 loopback token 的边界（B7，Codync）
5. **runner/host 看门狗与重启后的 pending wake 重新挂起**（B7 + B3）
6. **终端输入不自动重放**与单写者租约的协议语义【设计建议】

## 逐项对照

| 目标文档位置 / 期望 | 调研已有机制 | 建议补进目标文档的规则 | 优先级 |
|---|---|---|---|
| §5.2 / §5.3 能力协商、rev、快照、订阅、ack | Codync 全局 `rev` + `since` 追赶、additive wire、typed error；本 fork leader 只有当前 roster 快照 | 明确 rev 是会话级还是全局；旧客户端写回时不得覆盖/清空 host 保留的新字段；能力未声明时隐藏入口且拒绝写请求；长 catch-up 占满通道时断开并从游标重连（Codync 用 4008） | P0 |
| §5.4 权限 v2、§6.2 多端审批幂等 | Grok Bot direction epoch、`always` grant epoch、pending 合并键、settled LRU、TTL；Codync 共享写 CAS / team lock | `permission.respond` 带 request id + turn epoch + 期望 revision/hash；任意设备发新用户消息/steer 后旧卡立即 `expired`；两台设备同时点“允许”只执行一次，后者得 `gone/already settled`；`always` 只放行授予后发起的新请求；共享写入（hunk、设置、插件安装）不匹配时返回 `stale` 并附 diff；host 自动触发的 turn 不开放需要用户判断的卡 | P0 |
| §5.4 权限 v2 的卡片限制 | Codync 审批窗受工具超时约束、卡片详情长度上限（2,000 字符） | 卡片 TTL 必须小于工具超时；超时统一 `expired` 并给 agent 拒绝原因；超长详情在弹卡前拒绝 | P1 |
| §6.2 消息发送幂等、§9.4 审批幂等 | Grok Bot `clientNonce` + canonical digest、`accepted/rejected/pending`、256 条上限、eviction horizon / degraded 元数据、`NONCE_DIGEST_MISMATCH` | 明确同 nonce 同 digest 跨重连/进程重启的 coalesce 语义；同 nonce 不同 payload 报 digest mismatch 且不改旧结果；响应中返回幂等保证退化窗口，而不是假装永久可靠 | P0 |
| §6.2 断线恢复、任务/审批事件投影 | Grok Bot pending wake 持久化 + 启动 rearm；Codync bounded event log + resync；目标文档已有游标与最新快照兜底 | 事件带稳定 id 便于多端去重；超出事件窗口时协议返回显式 resync 原因，而不是静默跳号；重启后未结算的后台完成唤醒各触发一次 | P1 |
| §6.2 “不自动重放不确定操作”、Stop 语义 | Grok Bot 队列集中 actor + lane；Codync 区分“停当前聊天 turn”与“取消具体 task/排队 report” | Stop 请求明确作用域（当前 turn / 某任务 / 队列项）；对结果不确定的发送与审批先查账本再决定，不盲目重放 | P1 |
| §9.2 令牌即全权、§9.3 工作区隔离 | Codync：账号仅发现，每台 computer 6 位码单独批准设备；loopback bearer 仅本机；逐设备撤权；relay 端到端加密仍有元数据泄露 | `cliApiToken` 定为管理/本机凭证；手机/浏览器设备走逐设备配对与独立 token，可撤销、可审计；若引入 relay，文档显式写元数据边界 | P0（安全） |
| §9 / §7 runner 生命周期与长任务 | Codync host 看门狗：10s 心跳、外部线程 30s 检查、5 分钟无心跳重启、30 分钟冷却防重启风暴；单实例锁 | 给 HAPI hub 与 runner/grok2 适配层补心跳与 stall 重启策略；移动端把“执行器失联”与“任务仍在跑”分开显示 | P1 |
| §6.1 / §6.2 终端单写者、可观察可接管 | 目标文档只有“租约/锁与提示”，调研来源未给出完整终端协议 | 【设计建议】租约带 fencing token 与连接 generation；占用时其他设备只读并显示持有者；输出按 seq 缓存有限回放窗口；**未确认的终端输入重连后不自动重试**，由用户确认后重发；接管需显式操作并产生审计 | P1 |
| §3.3 扩展命名空间 `_x.ai/*` vs `x.ai/*` | 调研范围不含 HAPI 内部实现 | Phase 0 独立修复，不阻塞 `grok UI` 契约；兼容层同时接受两种前缀，未知方法返回 `unsupported` | P0（目标文档既有） |

## 建议加入目标文档的验收项

- 两台设备同时打开同一审批卡：一端处理后另一端卡片转为终态，重复点击不产生第二次执行。
- 任意设备在审批等待期间发送新用户消息：该卡 `expired`，再点“允许”不执行动作。
- 同一 nonce 同 payload 在断线重连后重发：只产生一个 turn；同 nonce 不同 payload 返回 digest mismatch。
- `always` 授权之前已排队的 ask 不被追溯放行；授权之后新发起的请求才直接放行。
- 审批等待期间 hunk/设置被另一设备或 agent 修改：提交返回 `stale`，磁盘不被覆盖，响应带差异来源。
- 客户端带 `since` 重连：窗口内事件精确补齐；超窗得到明确 resync 指示；超出 30 秒的 catch-up 不会拖死其他连接。
- 旧客户端写回不认识的设置：host 保留新字段原值；capability 未声明时客户端不展示、不发送该设置。
- 撤销某台已配对设备：其现有连接失效，其他设备不受影响；本机 loopback token 不能用于配对新手机。
- 执行器卡死 5 分钟后被看门狗重启，30 分钟内不反复重启；重启前已接受的后台任务完成唤醒只恢复一次。
- 两个设备操作同一终端：非持有者输入被拒绝并显示持有者；断线重连不重发未确认输入。

## 与本调研实施切片的关系

- B2 + B3 已在建议切片 Slice 2 中；目标文档 Phase 1 的权限 v2 / 任务投影落地时应直接复用这套状态机，不另起一套响应码。
- B7 原来列为“明确做多端时再启动”；目标文档就是该触发条件，多端阶段启动 `rev/since`、能力位、设备配对与看门狗。
- `grok UI` 扩展字段建议在 schema 中预留 `turnEpoch`、`expectedRev`、`idempotencyKey`、`resyncReason` 四类字段；否则 Phase 2 再补会破坏兼容。
- 终端输入重放、输出回放窗口为设计建议，落地前需单独做一次故障演练设计。

## 未验证 / 边界

- 未运行 HAPI、Codync、Grok Bot；源码结论来自本目录调研快照。
- 目标文档 §3.1 / §3.2 的 HAPI 与 fork 现状本轮未重新核对源码，命名空间与 `grok2` 启动缺口以目标文档为准。
- 目标文档引用的 ZCode 与 DeepSeek Harness Desktop 不在本调研源码快照内。
