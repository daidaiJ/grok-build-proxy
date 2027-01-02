# WebUI 多端适配 M1：局域网网关 + 看板 / Inbox / Outbox 薄前端（2027-01-02）

> 状态：**已作废（2027-01-02 方向修正）**：M1 原生薄壳、二进制内嵌与看板优先不再作为 WebUI 交付；WebUI 改为父目录 T3 Code fork
> `D:/CODE/ai/grokwebui`（见 [`ui-fork.md`](ui-fork.md)），`xai-grok-gateway` 移除内嵌静态资源改为 API-only 瘦接口。
> 以下保留为 M1 协议面与历史验证记录。
>
> 原状态：**M1 已实现，待 CI 构建与本机部署验证**。协议总纲见 [`README.md`](README.md) §3.2 / §3.7 / §3.8；
> 薄渲染壳路线见 [`ui-fork.md`](ui-fork.md)。本文件记录 M1 的落点、协议面、弱网行为、TCS 薄桥接层预留契约与已知限制。

## 1. 范围与结论

- 目标：先在局域网支持两类 ADE 风格 —— **状态看板**（5 列）与 **Inbox / Outbox 消息盒**；同一份网关投影同时驱动两种视图。
- 后端：新增独立 crate `crates/codegen/xai-grok-gateway`（不依赖 `xai-grok-shell`），CLI 入口 `grok agent gateway`；
  网关内部通过 ACP stdio 子进程驱动 agent（默认 `current_exe agent --no-leader stdio`），不进入 leader。
- 前端：`web/` 下的原生 ES module 薄壳（无构建链、无框架，`include_str!` 嵌入二进制），由同一网关 HTTP 服务托管；
  T3 Code 裁剪壳保留为后续可替换渲染层（见 `ui-fork.md`）。
- 后续：TCS Debian 上的**薄消息桥接层**只做 O(消息) 的转发/游标/确认，不持业务状态机；本轮只定契约（§8）。
- 非目标（M1 不做）：持久化会话/重启恢复、多用户角色与 scope、推送通知、WebSocket 通道、bridge 实现、T3 源码 fork。

## 2. 启动与配对

```text
grok agent gateway [--bind 0.0.0.0:24190] [--secret <token>] [--cwd <dir>]
                   [--agent-bin <path>] [--agent-arg <arg> ...]
```

- `--secret` / `GROK_GATEWAY_SECRET` 省略时：读取 `~/.grok/gateway-token`（Windows `%USERPROFILE%\.grok\gateway-token`），
  不存在则生成 64 hex token 写入（unix 设 0600）。
- 终端仅打印监听地址与配对 URL：`http://<LAN-IP>:<port>/#token=<token>`；token 只在 URL fragment，不进 query/日志。
- 前端启动时捕获 `#token=` 存入 `localStorage`（键 `grok.gateway.token`）并用 `history.replaceState` 清掉 hash；
  也可在配对页粘贴配对链接或裸 token；`⋯` 菜单可「更换 Token」。
- 服务默认绑定 `0.0.0.0:24190`，静态资源公开；`/v1/*` 需 `Authorization: Bearer <token>`（常量时间比较），
  请求若带 `Origin` 则必须与 `Host` 同源（防跨站）；响应带 CSP（`script-src 'self'; style-src 'self'` 等禁用 inline）、
  `nosniff`、`no-referrer`、`frame-ancestors 'none'`。前端不使用 inline script/style。

## 3. 架构与落点

```text
浏览器 / PWA（web/ 原生 ES module，视频/面板按需）
        │  HTTP POST /v1/rpc/{method}（命令）
        │  SSE GET /v1/events（control 全局流）
        │  SSE GET /v1/sessions/{id}/events（该会话 control+delta 流）
        ▼
xai-grok-gateway（axum + tokio）
  server.rs   路由/鉴权/CSP/SSE/静态资源
  runtime.rs  写命令串行化、ACP 子进程桥接、命令账本、事件分发
  core.rs     纯状态机：sessions 投影/快照/预算/refs/交互/队列/账本/回放
  acp.rs      ACP stdio 子进程客户端（JSON-RPC 行协议、反向请求）
  types.rs    协议与投影 DTO
        │  ACP stdio
        ▼
grok agent --no-leader stdio（xai-grok-shell）
```

- 同步面改动（详见 `docs-local/PATCHES.md` v1.0.110 节）：根 `Cargo.toml`（member + workspace dep）、
  `xai-grok-pager-bin/Cargo.toml`、`xai-grok-pager-bin/src/main.rs`（`AgentCmd::Gateway` 早退路径 + unreachable 臂）、
  `xai-grok-pager/src/app/{cli.rs,mod.rs}`（`GatewayArgs`）、`xai-grok-pager/src/agent_runtime.rs`（非 leader 资格）、
  `xai-grok-pager/src/agent_runtime_tests.rs`（`gateway` 用例）。
- 网关退出/`Ctrl+C` 时杀掉 ACP 子进程；ACP 子进程退出时（`agent.exited` 事件）会话标记 offline、非终态 outbox 置 failed、
  pending 交互取消并归档。

## 4. 协议面（`protocol_version = "grok-gateway/1"`）

### 4.1 HTTP / SSE

- `POST /v1/rpc/{method}`：body 为 JSON 对象参数；成功 `{"ok":true,"result":...}`；失败 `{"ok":false,"error":{"code","message","data"?}}`；
  请求体上限 `MAX_REQUEST_BODY_BYTES`（256 KiB）。
- `GET /v1/events?since=<seq>&epoch=<log_epoch>&category=control|delta`（可省略 category）与
  `GET /v1/sessions/{session_id}/events?...`：SSE，帧格式 `id: <seq>`、`event: <type>`、`data: <EventEnvelope JSON>`；
  15s keepalive 注释帧；`Last-Event-ID` 与 `since` 均可续传。
- `Authorization: Bearer` 对 RPC 与 SSE 都生效；401 时前端回到配对页提示「令牌无效或已更换」。

### 4.2 读方法

| 方法 | 参数（要点） | 返回（要点） |
|---|---|---|
| `bootstrap` / `server.info` | — | `log_epoch`、`latest_seq`、`server_time_ms`、`protocol_version`、`version`、`agent_alive`、`agent_info`、`capabilities`、`limits`、`sessions`/`inbox`/`outbox` 初始查询、`queues` |
| `session.list` / `sessions.list` | `if_none_match_rev` | `rev`/`log_epoch`/`sessions`+`workspaces`；rev 命中返回 `not_modified:true` |
| `session.attach` / `sessions.attach` | `session_id`、`message_limit`（默认 10）、`byte_budget`（默认 200k，范围 16k–900k） | 会话 summary、`latest_seq`/`rev`/`log_epoch`、`entries`（裁剪）、`refs`、`interactions`、`queue`、`has_older`、`older_cursor`、`active_turn_id` 等 |
| `events.pull` | `session_id?`、`from_seq`、`limit`、`log_epoch` | 回放窗口内事件；超窗/epoch 不符返回 `resync_required` 等信息 |
| `events.older` | `session_id`、`before_seq`、`limit`、`byte_budget?` | 反向分页更旧消息 + 新游标；用于「加载更早消息」 |
| `refs.get` | `ref_id`、`hash`、`offset`、`limit`（256 KiB 分块） | `content` 分块、`next_offset`、`complete`、`size_bytes`；ref 过期/不存在 `REF_GONE`，哈希不一致 `REF_HASH_MISMATCH` |
| `inbox.query` | `include_archived?`、`limit?` | `rev`、`log_epoch`、`items`（含嵌入的 pending interaction） |
| `outbox.query` | `session_id?`、`limit?` | `rev`、`log_epoch`、`items`（queued/sent/running/done/failed/cancelled） |
| `commands.query` | `command_ids[]` | 账本中已记录命令的结果（对账用） |

### 4.3 写方法（必须带 `command_id`，也接受 `commandId` 别名）

| 方法 | 参数（要点） | 语义 |
|---|---|---|
| `session.create` | `title?`、`cwd?` | `session/new`（ACP）后建投影，返回 `session` |
| `session.rename` | `session_id`、`title`、`expected_version?` | 改标题；版本冲突 `STALE_REVISION` |
| `turn.submit` | `session_id`、`text`、`delivery?`（prompt/steer） | 立即返回 `{turn_id,outbox_id,accepted_seq,state,turn_epoch}`；会话空闲走 `sent` 并起回合，活动回合走队列/插话 |
| `turn.steer` | `session_id`、`text`、`turn_epoch?` | 先使 pending 交互 `expired`（`turn_epoch_changed`）并递增 `turn_epoch`，再 `x.ai/interject` 注入当前回合 |
| `turn.cancel` | `session_id`、`turn_id?` | `session/cancel`，置 cancelling，等待终态事件 |
| `queue.run_now` | `outbox_id` | 队列项立即发送：活动回合存在则合并为插话，否则激活为新回合 |
| `queue.run_all` | `session_id` | 合并该会话全部 prompt 队列项立即发送 |
| `approval.respond` | `approval_id`、`option_id?`/`decision?`、`turn_epoch?` | 权限/计划审批回包；也接受 `approval_id` → `interaction_id` 同义 |
| `interaction.respond` | `interaction_id`、`decision?`、`option_id?`、`answers?`、`annotations?`、`feedback?`、`content?`、`turn_epoch?` | 统一交互回包（权限/提问/计划/elicitation） |
| `inbox.archive` | `item_id` | 归档；若关联 pending 交互则同时取消并回 agent |

- 幂等账本：容量 256 条，按 `command_id` + `digest`（排除 `command_id`/`client_id`）去重；同 key 同 digest 直接重放并附
  `replayed:true`；同 key 不同请求 `DIGEST_MISMATCH`；账本满后旧条逐出并标记 `degraded` 与 `eviction_horizon`。
  前端写命令（`rpcWrite`）在网络错误时自动重试 1 次，靠账本保证只执行一次。
- 错误码（HTTP 映射见 `server.rs::api_error_response`）：
  `INVALID_REQUEST` / `METHOD_NOT_FOUND` 400、`UNAUTHORIZED` 401、`FORBIDDEN`/`FORBIDDEN_ORIGIN` 403、
  `NOT_FOUND`/`SESSION_NOT_FOUND`/`OUTBOX_NOT_FOUND`/`INBOX_ITEM_NOT_FOUND`/`APPROVAL_GONE`/`REF_GONE` 404、
  `PAYLOAD_TOO_LARGE` 413、`AGENT_ERROR` 502；`SESSION_EXISTS`/`STALE_REVISION`/`APPROVAL_ALREADY_RESOLVED`/
  `APPROVAL_EXPIRED`/`DIGEST_MISMATCH`/`AGENT_UNAVAILABLE`/`SESSION_OFFLINE`/`OUTBOX_NOT_QUEUED`/`TURN_NOT_ACTIVE`/
  `NO_ACTIVE_TURN`/`QUEUE_EMPTY`/`INTERJECT_FAILED`/`REF_HASH_MISMATCH` 409。

### 4.4 事件（SSE envelope + `category`）

- envelope 字段：`event_id`（`<epoch>-<seq>`）、`seq`、`log_epoch`、`ts_ms`、`type`、`category`、`session_id?`、`payload`。
- `control`（必达，不能合并）：`sessions.updated`、`inbox.updated`、`outbox.updated`、`queue.updated`、
  `message.user`、`turn.started`、`turn.completed`、`turn.failed`、`turn.cancelled`、`approval.required`/`approval.resolved`、
  `question.required`/`question.resolved`、`elicitation.required`/`elicitation.resolved`、`agent.exited`。
- `delta`（可合并/可丢，由控制事件收口）：`text.delta`、`thinking.delta`、`tool.call.start`、`tool.call.update`。
- 游标与回放：全局 dense `seq` + 随机 `log_epoch`；回放缓冲 ≤500 条且 ≤1MiB。客户端游标超前、epoch 不符或超窗时，
  SSE 发 `event: resync` 后关流；客户端重新 `bootstrap` 并清空去重集后从新 `latest_seq` 继续。事件按 `event_id` 去重。
- 细粒度投影事件：`sessions.updated {rev, upserted[], removed[]}`、`inbox.updated {rev, upserted[], removed[]}`、
  `outbox.updated {rev, item}`、`queue.updated {session_id, items[], active_turn_id}`。

### 4.5 会话投影（看板/收件箱/发件箱同源）

- 列：`needs_you`（`attention_rank` 0 审批 / 1 输入）、`running`（3）、`queued`（4）、`done`（5/6）、`failed`（2）。
- summary 字段：`session_id/title/cwd/workspace/created_at_ms/updated_at_ms/rev/status/column/attention_rank/
  attention_reasons/in_flight/pending_count/queue_len/cancelling/online/archived/pinned/active_turn_id/active_outbox_id/
  last_turn_summary/last_turn_outcome/last_error/model`。
- `status`：`idle/waiting_approval/waiting_input/running/queued/error/offline` 等；`online=false` 固定归入 `failed` 列并标离线。
- Inbox item：`id/kind/session_id/session_title/title/summary/status/attention_rank/action_required/created_at_ms/
  updated_at_ms/interaction_id/turn_id/expires_at_ms/interaction?`；交互结算（回答/过期/取消）时对应 item 归档删除并广播。
- Outbox item：`id/turn_id/session_id/command_id/client_id/text_preview/text_bytes/state/delivery(steer?)/steered/
  created_at_ms/updated_at_ms/sent_at_ms/completed_at_ms/accepted_seq/error`。

### 4.6 交互回包形状（与 shell 对齐）

- `permission`：`{"outcome":{"outcome":"selected","optionId":"<id>"}}` 或 `{"outcome":{"outcome":"cancelled"}}`；
  `option_id` 直传，或 `decision=allow/approve` 选 `allow_once`/`allow_always`，`decision=reject/deny` 选 `reject_*`；
  归档（`decision=archive`）无 reject 选项时回 cancelled。
- `question`：`{"outcome":"accepted","answers":{<question>:[labels]},"annotations":{<question>:{notes?,preview?}}}`；
  纯自定义（无预设选项）时 labels 填 `["Other"]`，文本放 `annotations[q].notes`；取消 `{"outcome":"cancelled"}`。
- `plan_approval`：批准 `{"outcome":"approved"}`；拒绝/取消 `{"outcome":"cancelled","feedback"?: "..."}`
  （`decision=reject` → status rejected；`cancel/archive` → cancelled）。
- `elicitation`：接受 `{"outcome":"accept","content":{...}}`；拒绝 `{"outcome":"decline"}`；取消 `{"outcome":"cancel"}`。
- 交互 ID：`{session_id}:{tool_call_id}`；TTL：permission 5min、plan/elicitation 10min、question 30min；
  first-write-wins，过期/已结算返回 `APPROVAL_EXPIRED` / `APPROVAL_ALREADY_RESOLVED` / `APPROVAL_GONE`。
- `turn_epoch` 防护：新用户消息/插话/立即发送会递增 epoch 并使旧 pending 交互过期；客户端回包带旧 epoch 返回
  `APPROVAL_EXPIRED`（data 含 `reason=turn_epoch_changed`、`current_turn_epoch`）。

### 4.7 快照、预算与 refs

- 默认 `messageLimit=10`、`byteBudget=200_000`（16k–900k）；超预算先裁字段（消息文本裁到 280 字符、工具输入/输出裁到
  2000 字符），仍超再丢最旧消息（保留最新）；返回 `has_older`/`older_cursor`。
- 仅已结算（settled）的长内容生成 ref（`r-<sha256 前 16>`）：每条消息/工具字段一处，单会话 ≤64 条、总量 ≤8MiB、
  单 ref ≤2MiB；`refs.get` 分块 256 KiB 拉取，展开时按需加载并缓存于详情页 `refContent`。
- 运行中（live）内容不建 ref，预览处提示回合结束后可展开（避免把未落盘正文当稳定引用）。

## 5. 前端实现（`web/`）

- 视图：顶部 tab（桌面）/底部固定 tab（≤760px）：**看板**、**收件箱**、**发件箱**；`⋯` 菜单（刷新数据/新建会话/更换 Token）。
- 看板：5 列（需要你/运行中/排队中/已完成/失败·离线），工作区 chips（含待办点，`localStorage` 记忆），卡片状态/注意力标签，
  列内滚动位置与横向滚动位置跨重渲染保存；桌面 5 列自适应铺满 1440，窄屏/移动横向 scroll-snap（列宽 84vw，保留下一列探出）；
  移动隐藏列滚动条。
- 收件箱：按 `attention_rank` + 更新时间排序；普通通知（完成/失败）与需处理项共用列表；待处理项内嵌交互卡（权限按钮 /
  提问单选+多选+自定义+选项预览+多选说明 / 计划全文+反馈输入 / elicitation 表单）；倒计时按服务端时钟偏移显示，过期标「已过期」；
  共享 `state.drafts` 保证切换视图/重渲染不丢草稿；keyed DOM 缓存避免整列表重建。
- 发件箱：队列/运行中/已完成/失败消息列表；队列项「立即发送」，失败显示错误；打开会话。
- 会话详情：桌面右侧抽屉（带遮罩），移动全屏；`session.attach` 快照 + 详情会话 SSE（`since=snapshot.latest_seq`）；
  delta 流式渲染（text/thinking/tool 卡片，合并到对应 entry）；折叠工具卡 `details` 展开时才触发 `refs.get`；
  「加载更早消息」调用 `events.older` 并补偿滚动保持视口；上滚退出 follow 并显示「回到底部」；回到底部跟随新内容；
  头部支持内联重命名；composer 发送/插话/排队/停止，队列条（单条立即发送 / 全部立即发送）；交互卡在详情底部独立滚动区；
  新建会话 modal（标题/工作目录可空）。
- 弱网与后台恢复：`EventStream` 基于 fetch 流（带 Bearer，不能只用 EventSource），指数退避重连（0.8s 起，上限 15s）；
  连接代次校验防止 pause/resume 竞态覆盖新连接；`resync` 触发 `fullResync`（bootstrap + 重建流 + 详情重载），`state.resyncing` 防重入；
  标签隐藏时暂停流并标「已暂停」，15s 内恢复走 `resumeAllStreams`（已有连接不误标连接中），超 15s 或离线走全量同步；
  浏览器 `online/offline` 事件联动；时钟偏移用 `bootstrap.server_time_ms` 校正相对时间/倒计时。
- 移动适配：`visualViewport` 键盘高度变量 `--app-h`、底部 tab 安全区 padding、输入框 16px 防缩放、按钮最小点击高度 40px、
  详情 composer 固定底部、`viewport-fit=cover` + PWA manifest/theme-color。

## 6. M1 验证记录（2027-01-02）

- 本机禁止运行 Rust 构建（见 `AGENTS.md`）；Rust 侧静态审查两轮（core.rs 全量 + runtime/server/acp/lib 交叉签名检查），
  修正账本方法可见性、`refresh_session` 借用冲突、`select_permission_option` 生命周期与两个 `must_use` 警告；真实编译走 CI。
- WebUI 用 `python` mock 服务（同协议 RPC/SSE + 种子数据，已删除）在 Edge（browse 扩展）实测：
  - 桌面 1440：看板 5 列不横滚；打开会话、快照截断 + 展开全文/加载完整输出时才发 `refs.get`；`events.older` 追加 10 条并保持滚动锚点；
    回到底部；插话（`turn.steer`）、立即发送（`queue.run_now`）、停止（`turn.cancel`）、发送（`turn.submit`）与流式 delta/思考/工具卡；
    空队列后状态回到空闲。
  - 收件箱：权限「始终允许」→ `approval.respond{option_id:allow_always}` 并移除卡片/更新徽标；计划「批准计划」→ `interaction.respond{decision:approve}`；
    提问自定义 + 多选 → `answers` 纯自定义填 `["Other"]`、文本进 `annotations.notes`，多选选中的选项与 notes 并存；elicitation 表单
    → `{decision:accept, content:{email,env,notify}}`；过期交互经 TTL 清扫被移除；`inbox.archive` 路径由种子项验证。
  - 发件箱：队列项「立即发送」→ `queue.run_now{outbox_id}`，状态转运行中并自动续跑下一队列项；打开会话看到完整回合输出。
  - 会话：新建会话（`session.create` 后自动打开）、内联重命名（`session.rename{expected_version}`）。
  - 配对：错误 token 提示「令牌无效」且不落库；配对 URL（含 `#token=`）解析成功；`#token=` 深链捕获并清理 hash；
    更换 Token 后流与视图恢复。
  - 弱网：杀 mock 进程 →「重连中」，重启后自动恢复在线；`mock.set_epoch` → `resync` → `bootstrap` 后恢复；agent 退出 →
    全局提示、会话全部离线、pending 交互取消并清空收件箱。
  - 移动 390×844：看板列宽 84vw + 横向 snapping、无页面横向溢出、底部 tab 安全区；详情全屏 + 交互区/时间线独立滚动 + composer 固定；
    收件箱/发件箱卡片单列无溢出；菜单与新建会话 modal 适配。
  - 修复：flex 滚动容器子项被压缩（`flex-shrink:0`）；桌面 5 列铺满；board 滚动位置被 scroll-snap 首帧事件覆盖；
    重复/可见 `visibilitychange` 导致连接状态卡在「连接中」（连接代次校验 + `resumeAllStreams` 状态判定）。

## 7. 已知限制（M1）

- 状态在内存：网关重启后会话投影/账本/refs 清零（ACP 子进程同样重启）；重启后的跨端恢复依赖后续持久化与 `session/load`。
- 单一 ACP 子进程；多会话并发由 shell 侧调度；网关写命令串行化（`write_lock`），高并发写吞吐有限。
- 权限只有 `controller` 角色；无设备级 token、撤销、scope、presence/ephemeral 事件、推送通知。
- 大 ref 展开会整块缓存到详情页内存；单会话 ref 64 条/8MiB 上限外返回裁剪提示。
- `refs.get` 分块 256 KiB，但展开是阻塞式串行追加；超大内容（>16MiB）会报 `REF_TOO_LARGE`（前端防护上限 64 块）。
- 未提供 HTTPS（局域网明文 HTTP + Bearer；公网需经后续桥接/反代 TLS）。
- TCS 桥接层尚未实现，`capabilities.bridge = "reserved"`。

## 8. TCS Debian 薄桥接层契约（预留，未实现）

目标：在 TCS 瘦虚机上放一个**尽可能瘦的消息层**，让公网/蜂窝侧 WebUI 能连到局域网网关，同时把 CPU/内存/磁盘开销压到最低。
原则：**桥接层只搬消息和游标，不持业务状态机**。

**职责（仅此）**
- 反向上游连接：局域网网关主动连桥（出站 HTTP 长轮询或 WebSocket 隧道），桥无需能回连局域网。
- 客户端接入：复用同一套 `/v1/rpc/{method}` + SSE `/v1/events`、`/v1/sessions/{id}/events` 路径与鉴权头，桥做透明转发；
  静态资源直接托管同一份 `web/` 文件（或 302 到网关）。
- 有界缓冲：按流（全局/每会话）保存**不透明事件帧**的环形缓冲，容量与网关回放窗口对齐（≤500 帧或 ≤1MiB/流，总上限可配）；
  游标 = `(log_epoch, seq)` + 每客户端最后确认 seq。
- 确认与重放：客户端断线重连只按游标补发缓冲帧；超窗返回 `resync` 并让客户端直接请求网关 bootstrap（请求经桥透传）。
- 请求-响应配对：RPC 请求带短时 `request_id` 经上游连接发给网关，按 ID 回送响应；不解析 method 语义、不改写 payload。
- 鉴权：只校验桥侧 token（网关 token 可原样透传校验，桥不落明文日志）；Origin/Host 同源规则沿用网关侧。

**明确不做**
- 不解析/存储会话、消息、工具输出、审批、队列、inbox/outbox 或任务状态；不做快照裁剪、`refs` 切分、账本去重、TTL 过期、
  `turn_epoch` 状态机（全部由网关负责）。
- 不持久化完整历史；重启允许丢缓冲（客户端会 `resync`）。
- 不终止 TLS 之外做内容改写；不跑 agent；不提供多租户或用户体系。

**资源口径（初始目标，待实现后量测）**
- 单进程（Rust 或 Go 均可，优先复用 workspace 内 Rust crate/二进制），常驻内存目标 ≤32 MiB（含 8 个活跃流 × ≤1MiB 缓冲），
  空闲 CPU ≈0（事件驱动长连接，无轮询定时器风暴），磁盘写入 ≈0（缓冲仅在内存；可选开启小容量 append log 时 ≤50 MiB 循环）。
- 单帧上限与网关一致（≤1MiB）；每流缓冲按字节淘汰最旧帧并使未确认客户端下次触发 `resync`。
- 可配置并发上限（默认 32 客户端 / 4 上下游连接），超限返回 429/503，不排队膨胀内存。

**接口草案**
- 上游注册（网关 → 桥）：`POST /bridge/upstream/register`（Bearer 网关 token）建立长连接（WebSocket 或 chunked SSE），
  桥下发 `{stream_request_id, kind:"rpc"|"events", method?, params?, since?, epoch?, category?}`，网关回报响应/事件帧；
  事件帧为原始 SSE `data`（envelope JSON）原样转发。
- 桥侧配置：`--listen`、`--upstream-token`、`--max-clients`、`--buffer-bytes`、`--client-token`（可选，M2）。
- 能力协商：`bootstrap.capabilities.bridge` 由 `"reserved"` 升级为 `"relay-v1"`；`server.info` 增加 `via:"bridge"`。
- M2 验收：桥进程无业务代码路径（新增 method 无需改桥）；上行断开时客户端收到重连状态且不丢未确认控制事件；
  断线重连按游标精确补齐，超窗 `resync`；单客户端慢消费不影响其他客户端（独立缓冲/淘汰）。

## 9. 后续（M2+，不在本轮）

1. 桥接层实现与 TCS 部署（含 TLS/反代、出站隧道、资源量测）。
2. 网关持久化（会话投影/outbox/交互/账本快照）与重启恢复（`session/load`）。
3. 角色/scope、设备 token 撤销、ephemeral（presence/activity/usage）、推送摘要。
4. T3 Code 裁剪渲染壳替换评估（`ui-fork.md`）；diff 查看器、图片缩略图与更丰富的工具卡。
