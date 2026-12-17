# 定时任务定稿：会话内 loop 与 host 计划（2026-12-13）

> **状态：定稿。** 本文是后续实现的参考原型；本轮只定稿，不改实现。
> 取代 2026-12-12 的 Phase 2 草稿（同文件旧版），保留其安全边界与 AV 处理结论。
>
> 对标源码版本：DeepSeek harness `4b399c39a6`、zcode `a4b44451`、MiniMax Code
> `30dd6f2`、Kimi Code `21406fb`、qwen-code `84b5b53f`（1.0 preview，
> `docs/users/features/scheduled-tasks.md`、`packages/core/src/services/cron-gate.ts`）。
> 源码指针见附录 B。
>
> 已落地基线：Phase 1 的 `/loop`、墙钟日程（`19:00` / `weekdays 19:00`）、
> session actor、单会话 50 条上限、interval 任务 7 天 TTL，随 v1.0.90/91 发版。

## 0. 结论

1. **双层模型，硬隔离。** 模型工具只能创建“会话内 loop”；常驻计划只能由本地交互
   用户通过 TTY 或 TUI 确认页创建。模型和 subagent 都拿不到写 OS 定时器、拉起
   headless、指定任意 exe 的能力。
2. **Job 是签过名的 JSON 文件，运行台账是 SQLite。** 定义可读、可审计、可备份；
   调度状态与幂等靠数据库事务，不靠扫描文件猜。
3. **调度表达式三种：`once`、`interval`、`calendar`。** `calendar` 用 5 段 cron +
   IANA 时区；CLI 提供 `19:00` / `weekdays 19:00` / `1h` 等糖衣。
4. **三种投递目标：固定会话、首次新建后复用、每次新建。** 与 DeepSeek 的三种
   delivery target 对齐；`new_each` 带 `keep_sessions` 保留策略。
5. **错过的 occurrence 只补最近一次。** 默认 `latest` 合并补跑，`skip` 可关；
   one-shot 超过 `max_lateness` 记 `missed` 并终结，不无限追。
6. **幂等键 `run_key = <job-id>:<scheduled-at-ms>`。** SQLite 主键认领 +
   `claim_token` + 心跳；timer 抖动、崩溃重入、手动重跑都不会重复执行。
7. **固定权限档位，禁 `--yolo`。** headless 没有交互审批，只认创建时固化的
   profile 与 allow 规则；被拒的工具调用写进 run 记录。
8. **默认单飞、单并发。** 全局 tick 锁 + 每 job 单飞 + 默认 1 个 headless
   run；超时杀进程树，失败按分类退避，连续失败自动暂停。
9. **本机 50 条 host job、单会话 50 条 loop、prompt 8 KiB、最短间隔 60 秒。**
10. **v1 不做外部 IM/webhook 投递、不做远程创建、不做 `kind: command`。**
    需要多脚本管线时用 skill + prompt，由 agent 在固定权限内执行。
11. **Gate 与模型无关。** 到期先跑一条创建时确认过的 shell 命令；静默退出 0
    就跳过整轮（不建 turn、不进对话、不调模型），有输出才作为数据附着到
    prompt。失败/超时只报一次，之后静默计数直到恢复。Tier A 先落地，Tier B
    的 `execution.gate` 复用同一语义。

## 1. 问题与边界

### 1.1 两类需求

| 需求 | 例子 | 生命周期 | 谁创建 |
|---|---|---|---|
| 会话内 loop | “每 5 分钟看下部署状态” | 跟着当前 TUI 进程；`durable` 只保证会话 resume 后恢复 | 模型工具 `scheduler_create` |
| 常驻计划 | “工作日下午 7 点写日报，TUI 关了也要跑” | OS timer 拉起 headless，跨重启 | 本地交互用户 |

两类需求共用一套调度语汇，但执行位置、权限和信任级别不同。把它们合成一个
“模型可以创建一切”的接口，等于把提示注入升级成常驻后门；把常驻计划砍掉，
又满足不了日报场景。定稿采用双层。

### 1.2 威胁模型

| 威胁 | 后果 | 对应控制 |
|---|---|---|
| 提示注入让模型创建常驻任务 | 对话结束后仍反复执行攻击者 prompt | 模型工具无 host 路径；创建必须 TTY + 人工确认 + 签名 |
| 备份/同步工具或离线编辑改 job | 把日报 prompt 改成窃取/外传 | 属主校验 + DPAPI/Keychain 保护的 HMAC |
| 其他本机用户读/伪造 job | 冒用计划、读 prompt | per-user 目录 ACL；`created_by` SID/UID 校验 |
| 备份/同步工具带走 job | prompt 中的业务信息泄露 | job 不存密钥；文档明确 prompt 的敏感性 |
| 安全软件拦截 headless | 每天静默失败 | 预检 + 失败分类 + 延迟重试 + 自动暂停 + 状态页 |
| 定时器抖动/进程崩溃 | 重复日报、重复发消息 | `run_key` 主键、claim token、心跳、单飞 |
| 计划任务费用失控 | 高频 headless 烧 token | 最短 60 秒、并发 1、超时、连续失败暂停、50 条上限 |

### 1.3 与现有实现的关系

- **Tier A 已落地**：`scheduler_create/list/delete`、`SchedulerActor`、
  `durable` 资源持久化、单会话 50 条、interval 7 天 TTL、每次 fire 走
  loop subagent。本轮补三项行为：prompt 8 KiB 上限、`gate` 命令、
  gate 的 subagent 拒绝（普通 `scheduler_*` 调用仍对 loop 子代理开放，
  因为它需要更新/删除自己的任务）。Tier B 未实现：本文定义 job schema、
  CLI、run-due、headless exec、session lease、timer 安装与验收，按 §10
  分期实现。

## 2. 五家对标

### 2.1 对照表

| 维度 | DeepSeek harness | zcode | MiniMax Code | Kimi Code | qwen-code 1.0 | 本 fork 定稿 |
|---|---|---|---|---|---|---|
| 调度宿主 | Host Schedule service，内存加载 + SQLite | desktop main 进程，20s 轮询 | agent daemon 的 cron 模块 | agent-core 会话内 cron actor，1s tick | 会话内 CronScheduler；durable 任务文件 + daemon | Tier A 进程内 actor；Tier B OS timer + `run-due` |
| 表达式 | RFC 5545 + IANA 时区 | `scheduleRule` 权威，`cronExpr` 兼容 | 5 段 cron / once，IANA 时区 | 5 段 cron，本地时区 | 5 段 cron（本地时区）；interval 归一成 cron | `once` / `interval` / `calendar(cron+tz)` |
| 投递目标 | 现有会话 / 首次新建复用 / 每次新建 | `targetTaskId` 绑当前会话，否则新建 task | root / sessionId / new + `keepSessions` | 当前会话 | current / unbound / durable；channel 投递 | 同 DeepSeek 三种 + `keep_sessions` |
| 错过处理 | 重启补 one-shot；recurring 只补最近一次 | 5 分钟宽限外记 skipped，不补跑 | 未见统一补跑策略 | 合并为一次，带 `coalescedCount` | 忙时等到 idle，只补一次；durable 重启恢复 | 每 job 可选 `latest`/`skip`，默认 `latest` |
| 幂等 | 投递记录，不保证 exactly-once | `runId=automationId:scheduledAt` + 事务认领 | BusyQueue latest-wins | `cron.add/delete/cursor` + in-flight | task id + minute slot，无 exactly-once | `run_key` + SQLite 主键 + claim token + 心跳 |
| 并发 | 同一会话 due 任务可合并一条消息 | claim 单飞 + 派发状态机 | 同 cron 忙时入队，已运行则 skip | agent loop 忙时不下发 | 每会话 1s tick；idle 才入队 | 全局 tick 锁 + 每 job 单飞 + 默认 1 并发 |
| 上限/保留 | 记录 30 天/200 条 | 20 条 automation | `keepSessions` 默认 3 | 50 条/会话，prompt 8 KiB，7 天过期 | 50/会话；recurring 默认 7 天；gate 2 KiB | 50 host + 50 会话，prompt 8 KiB，90 天/1000 条 run |
| 模型工具 | 4 个 schedule 工具，subagent 拒绝 | 会话内创建，管理页可编辑 | 配置面为主 | `CronCreate/List/Delete` | `CronCreate/List/Delete` + gate | Tier A 沿用；Tier B 模型不可写 |
| 权限边界 | Host 与模型同权，靠 subagent 拒绝收口 | 派发透传 `mode` | session/channel 配置 | 会话内，跟随会话权限 | 会话内全工具；durable 经 daemon；gate 按 Monitor 规则确认 | headless 固定 profile + allow 规则，禁 yolo |

### 2.2 各家要点与本 fork 的取舍

**DeepSeek harness（采用语义最多）**

- 采用：RFC 5545 级时区语义（wall time、跳过不存在的本地时刻、重复时刻取较早
  的 instant）、三种 delivery target、重启后 recurring 只补最近一次、pause /
  resume / run-now、subagent 拒绝、记录保留窗口。
- 调整：它的模型可以直接创建 Host 任务；本 fork 把这一步移到 TTY 确认，
  因为本地 harness 的 prompt 注入面更大。
- 不采用：把记录仅定义为“inbox 投递回执”。headless 需要诊断失败，本 fork 的
  run 台账同时记录投递与执行结果。

**zcode（采用调度状态机）**

- 采用：定义与 run 分表；`runId` 内嵌理论触发时刻；事务认领（single-flight）；
  `claimed → dispatched → failed_to_dispatch` 的派发态；`retryAt`/`attempts`
  退避；`active/completed/failed/paused` 生命周期；misfire 分类后写 skipped。
- 调整：zcode 的 5 分钟宽限外一律跳过，对“晚上关机、早上开机”的日报太苛刻。
  本 fork 把宽限用于“是否准点”的观测，补跑由每 job 的 `misfire` 策略决定。
- 不采用：20 条全局上限偏紧；本 fork 用 50 条，与现有 Tier A 上限一致。

**MiniMax Code（采用运行期体验）**

- 采用：`activeHours`（含时区）；session 的 root/sessionId/new 三种模式；
  `keepSessions` 归档旧会话；忙时 BusyQueue 的 latest-wins（同 cron 只保留
  最后一条，TTL 30 分钟）；运行状态字段 `lastRun/lastResult/lastError/nextRun`。
- 调整：它的 latest-wins 队列在 host 侧落成“session inbox + 租约”，由持有
  会话锁的进程执行；headless 与 TUI 不会同时写同一会话。
- 不采用：外部频道投递（飞书等）放到 v2 之后，v1 只做本机会话。

**Kimi Code（采用模型面与持久化细节）**

- 采用：模型工具保持三个动作（create/list/delete）；prompt 8 KiB；单会话
  50 条；recurring 默认 true、7 天过期；`cron_fired` / `cron_missed` 事件；
  错过的多次 occurrence 合并为一次并记录 `coalesced_count`；cursor 持久化；
  小幅 jitter；fork 时清空任务并注入提示。
- 调整：Kimi 的任务只活在会话里。本 fork 的 Tier A 与它同构；Tier B 把同一套
  合并、cursor、TTL 语义搬到 host runner。
- 不采用：只支持本地时区。Tier B 的 job 必须显式带 IANA 时区，避免跨时区/
  夏令时漂移。

**qwen-code 1.0（采用 gate 与运行期语义）**

- 采用：
  - 会话内 cron + durable 任务文件双层：`/loop` 默认只活在进程里，`durable`
    才落盘并跨重启；Tier A 与它同构。
  - 1 秒 tick、只在会话 idle 时入队；忙时到点的 fire 合并为一次，不逐次追。
  - `CronCreate` 的 interval 糖衣（`5m`/`2h`/`1d`）、5 段 cron、单会话
    50 条、recurring 7 天过期、一次性提醒 fire 后自删。
  - **gate**：创建时存一条 shell 命令，到点先在模型外跑。stdout 为空且
    退出 0 → 整轮跳过，不进对话、不建 turn；有输出 → 输出作为数据附着到
    prompt（`<gate-output>`，`<` 转义为 `&lt;`，stdout 截 16 KiB）；失败、
    超 60 秒、二进制输出 → 首错报一次，之后静默计数，恢复后清零。
  - gate 状态随任务持久化：`lastOutcome`、`quietSinceDelivery`、
    `lastDeliveredAt`、`consecutiveFailures`、`lastError`；`CronList` 直接
    展示 streak。一次性任务不能带 gate（静默就把唯一一次机会吞掉）。
  - gate 命令按 `Monitor` 命令确认一次，持久化任务重启后按“保存的 allow
    规则 / 只读检查 / auto|yolo”决定能否无人值守运行。
- 调整：
  - 本 fork 的 Tier A gate 先复用 `scheduler_create` 的工具审批作为“创建时
    确认”，不引入第二套 Monitor 规则匹配；因此禁止 subagent 创建或修改
    gate，且 Tier A 的 gate 在会话进程内运行。
  - Tier B 把 gate 放进 `execution.gate`，由 job 创建时固化的 profile 与
    allow 规则裁决；不读交互审批豁免。
  - 时区：Tier A 保持本地时区（与现有 `/loop` 一致）；Tier B 仍要求 IANA
    时区。
- 不采用：channel/IM 投递、Web Shell、无人值守的 `/loop`（no prompt）模式；
  v1 仍只做本机会话。

### 2.3 收敛结论

五家共同收敛到五件事：**显式的 next_run_at、run 级幂等键、单飞、错过合并、
可查的运行记录**。分歧集中在三处：调度宿主（会话内 vs 常驻）、创建权限
（模型 vs 用户）、错过策略（补 vs 跳）。本 fork 的选择是：

- 宿主：双层，Tier A 会话内、Tier B 常驻；
- 权限：Tier A 模型可建、Tier B 只认本地交互用户；
- 错过：默认补最近一次，按 job 可关；
- 幂等：host 侧用 SQLite run 台账，显式记录认领、执行与重试；
- 观测：投递与执行结果都记，避免“日报没出来但记录显示成功”。

## 3. 双层模型

### 3.1 Tier A：会话内 loop

- 入口：`/loop [schedule] <prompt>` 或模型直接调用 `scheduler_create`。
- 执行：`SchedulerActor` 在 TUI 进程内按 tick 触发，每次 fire 起一个 loop
  subagent，串在父会话的 chain 上。
- 持久化：session resources；`durable: true` 让任务在会话 resume 后恢复。
- 终止：TUI 进程退出即停；interval 任务 7 天 TTL；单会话 50 条。
- 日程：`5m` / `2h` / `1d` / `60s`、`19:00`、`weekdays 19:00`。
- 模型面：`scheduler_create` 支持 `task_id` 原地更新、`fire_immediately`。
- `gate`：可选 shell 命令，创建/更新时校验（非空、≤2048 字符、不能只有
  注释）。到期先在模型外执行：静默退出 0 → 记一次 quiet fire 并跳过本轮；
  有输出 → 截 16 KiB 后作为数据附在 prompt 后；失败/超 60 秒 → 首错报一次，
  之后静默计数。一次性任务与 gate 互斥；subagent 不能创建或修改 gate。
- 新增约束：prompt 上限 8 KiB；`durable` 不改变“只在本地会话进程内执行”
  的语义。

### 3.2 Tier B：host 计划

- 入口：本地 TTY 的 `grok2 schedule add ...`，或 TUI 的 `/schedule` 确认页。
- 执行：OS timer 每分钟调用 `grok2 schedule run-due`；到期 job 由
  `grok2 schedule supervise --job <id> --run-key <key> --token <nonce>`
  拉起，supervisor 再启动 `schedule exec` 并负责超时杀进程树。
- 持久化：job 文件 + SQLite run 台账 + 审计日志。
- 终止：`schedule remove` 删除 job、state、runs；`uninstall-timer` 只停 timer。
- 投递：固定会话、首次新建复用、每次新建。
- 模型面：无。模型可以建议一条 `grok2 schedule add` 命令，但不能执行；
  ACP/leader/远程客户端只读。

### 3.3 边界规则

1. `scheduler_create` 的 schema 不增加 `headless`/`install_timer`/`exe` 字段。
2. Tier B 的 job 文件不能指定可执行文件；runner 永远调用当前 `grok2` 的
   canonical path。
3. 模型工具创建的任务，`durable` 最多恢复为会话内任务，不注册 OS timer。
4. 任何“把 loop 升级成 host 计划”的操作都必须重新走 TTY 确认，不能由已有
   job 或模型调用隐式升级。
5. subagent 不能创建或修改 `gate`（gate 在模型外无人值守执行）；普通
   `scheduler_*` 调用保留给 loop 子代理，用于更新/删除它自己的任务。
   fork 出的会话不继承父会话的 Tier A 任务（Kimi 的 fork 语义）。

## 4. 领域模型

### 4.1 Job 文件

路径：`~/.grok/schedules/jobs/<job-id>.json`。示例见附录 A。

| 字段 | 类型 | 约束 |
|---|---|---|
| `version` | int | 固定 1 |
| `id` | string | ULID，创建时生成 |
| `name` | string | 1–80 字符 |
| `schedule` | object | 见 4.2 |
| `misfire` | object | `policy`、`grace_seconds`、`max_lateness_seconds` |
| `active_hours` | object/null | `start`、`end`、`timezone` |
| `delivery` | object | 见 4.3 |
| `execution` | object | prompt/skill/cwd/model/permission/allow/timeout/attempts |
| `created_at` | RFC3339 | 带偏移 |
| `created_by` | string | Windows SID / Unix UID |
| `signature` | string | `hmac-sha256:<hex>`，覆盖除本字段外的 canonical JSON |

`execution` 字段：

| 字段 | 约束 |
|---|---|
| `kind` | 固定 `agent`；v1 不支持 `command` |
| `gate` | 可选；≤2048 字符的 shell 命令。到点先在模型外执行，静默退出 0 则整轮跳过；有输出则作为数据附在 prompt 后。只能由本地交互用户创建，不允许 subagent 写入 |
| `prompt` | 1–8192 bytes UTF-8 |
| `skill` | 可选；skill 名 |
| `skill_sha256` | 有 `skill` 时必填；运行前校验 |
| `cwd` | 已 trust 的本地绝对路径；拒绝 UNC/网络盘/`..`/symlink 逃逸 |
| `model` | 可选；缺省用创建时会话的模型 |
| `permission_profile` | 固定档位；缺省 `workspace-write` |
| `allow_rules` | 字符串数组；headless 只认这份规则 |
| `timeout_seconds` | 60–7200，默认 1800 |
| `max_attempts` | 1–5，默认 3 |

### 4.2 Schedule

```json
{"kind": "once", "at": "2026-12-14T19:00:00+08:00"}
{"kind": "interval", "every_seconds": 3600, "anchor_at": "2026-12-13T10:00:00+08:00"}
{"kind": "calendar", "cron": "0 19 * * 1-5", "timezone": "Asia/Shanghai"}
```

- `once.at` 必须是未来时间；触发一次后 lifecycle 变 `completed`。
- `interval.every_seconds` ≥ 60；`anchor_at` 固定相位，重启后不漂移。
- `calendar.cron` 为标准 5 段（分 时 日 月 周），dom 与 dow 同时出现时按 OR。
- `timezone` 必须是 IANA ID；缺省拒绝创建，避免机器换时区后行为变化。
- CLI 糖衣：`--daily 19:00`、`--weekdays 19:00`、`--every 1h`、
  `--at "2026-12-14 19:00"` 都归一化成上面的结构。

### 4.3 Delivery

```json
{"target": "existing", "session_id": "01J..."}
{"target": "new_once"}
{"target": "new_each", "keep_sessions": 3}
```

- `existing`：投递到指定会话；会话由 TUI 打开时走 session inbox，由 TUI
  在 idle 时执行；TUI 关闭时由 headless runner 执行。
- `new_once`：第一次触发创建会话，之后复用；会话 id 写 `job_state.target_session_id`。
- `new_each`：每次触发新建会话；`keep_sessions` 默认 3，`null` 表示全留；
  `job_state.target_session_id` 记录最近一次。
- 新会话继承 job 的 `cwd`、模型、权限档位；标题带 job 名和触发时刻。

### 4.4 Run 台账

路径：`~/.grok/schedules/scheduler.db`（SQLite，WAL）。

```sql
CREATE TABLE job_state (
  job_id TEXT PRIMARY KEY,
  lifecycle TEXT NOT NULL,          -- draft|active|paused|completed|failed
  next_run_at INTEGER,              -- unix ms
  last_run_at INTEGER,
  target_session_id TEXT,           -- new_once/new_each 的最近会话
  consecutive_failures INTEGER NOT NULL DEFAULT 0,
  pause_reason TEXT,
  updated_at INTEGER NOT NULL
);

CREATE TABLE runs (
  run_key TEXT PRIMARY KEY,         -- <job-id>:<scheduled-at-ms> | <job-id>:manual:<uuid>
  job_id TEXT NOT NULL,
  scheduled_at INTEGER NOT NULL,
  trigger TEXT NOT NULL,            -- schedule|manual
  status TEXT NOT NULL,             -- claimed|queued|running|retry_wait|succeeded|failed|skipped|missed
  attempt INTEGER NOT NULL DEFAULT 1,
  coalesced_count INTEGER NOT NULL DEFAULT 1,
  executor TEXT,                    -- runner|tui
  pid INTEGER,
  claim_token TEXT,                 -- claimed/running/retry_wait 行必填
  claimed_at INTEGER NOT NULL,
  heartbeat_at INTEGER,
  retry_at INTEGER,
  started_at INTEGER,
  finished_at INTEGER,
  session_id TEXT,
  exit_code INTEGER,
  error_class TEXT,
  error TEXT,
  prompt_sha256 TEXT NOT NULL
);

CREATE INDEX runs_job_time ON runs(job_id, scheduled_at DESC);
```

`run_key` 用理论触发时刻，不用实际派发时刻；重试、重启、timer 抖动都复用
同一个 key。手动触发用 UUID，不推进 `next_run_at`，不占 occurrence。

### 4.5 Lifecycle

```
draft ──预检/试跑通过──> active ──pause──> paused ──resume──> active
  │                        │
  │                        ├── one-shot 完成 / recurring 到期 ──> completed
  │                        └── 连续 3 个 occurrence 失败 ──> failed（自动暂停）
  └──删除──> removed
```

- `draft` 不参与调度；`schedule add` 先写 draft，预检/试跑通过后才 arm。
- `failed` 是自动暂停，保留 job；`resume` 清零 `consecutive_failures` 后回 active。
- 删除 job 同时删 state、runs、inbox；审计行保留作为历史。

## 5. 调度语义

### 5.1 时区与 DST

- `calendar` 与 `once` 都带显式偏移/IANA 时区；recurring 按 wall time 计算。
- 本地时刻不存在（春季跳变）：跳过该次，记录 `skipped: nonexistent_local_time`。
- 本地时刻重复（秋季回拨）：取较早的 instant，只触发一次。
- `interval` 按绝对时间累加，不受 DST 影响。
- 机器时区变化不影响 job；所有计算用 job 的 `timezone`。

### 5.2 到期判定

`run-due` 每个 tick：

1. 取全局 `scheduler.lock`（非阻塞）；拿不到直接退出。
2. 遍历 `jobs/*.json`：校验属主、签名、schema；同步 `job_state`。
3. 对 `lifecycle=active` 且 `next_run_at <= now` 的 job 计算到期形态：
   - `on_time`：`now - next_run_at <= grace_seconds`（默认 300 秒）；
   - `late`：超过 grace，但 `now - next_run_at <= max_lateness_seconds`；
   - `too_late`：超过 `max_lateness_seconds`。
4. 按 §5.3 决定补跑、跳过或终结。
5. 认领成功的 run 拉起 `schedule supervise`，然后退出；不等待长任务。

`run-due` 每次写 `last_tick.json`（时间戳、版本、耗时），`schedule status`
用它判断 timer 是否还活着（超过 3 分钟未更新即告警）。

### 5.3 错过与补跑

| 情形 | recurring (`latest`) | recurring (`skip`) | one-shot |
|---|---|---|---|
| on time | 正常跑 | 正常跑 | 正常跑 |
| late，未超 max_lateness | 只跑最近一次，记 `coalesced_count=N` | 记 `skipped: missed_window`，推进 next | 跑一次 |
| too late | 记 `missed`，推进 next | 记 `missed`，推进 next | 记 `missed`，lifecycle=completed |
| 上一个 run 仍在跑 | 记 `skipped: previous_run_active`，推进 next | 同左 | 60 秒后重试，3 次仍忙则 `missed` |
| active hours 外 | 记 `skipped: outside_active_hours`，推进 next | 同左 | 记 `missed` |
| 进程重启 | 按上表重算；不补中间每一次 | 同左 | 同左 |

默认值：

- recurring：`policy=latest`，`max_lateness_seconds=86400`（24 小时）；
- one-shot：`policy=latest`，`max_lateness_seconds=3600`（1 小时）。

补跑只产生一条 run，`coalesced_count` 记录合并了几次理论触发；`next_run_at`
从规则重新计算到下一个未来时刻，不逐次追发。

### 5.4 合并

- 同一 job 的多个错过 occurrence 合并成一条 run。
- 同一 `delivery.existing` 会话在同一个 tick 内有多个 job 到期，允许共享一条
  消息（DeepSeek 行为）：按 job 分组渲染，run 台账仍各自独立。
- 合并只发生在“投递”层；每个 job 的成功/失败仍单独记账。

### 5.5 Active hours

- 仅对 `interval` 和补跑生效；`calendar` 的准点触发由 cron 本身表达，不受窗口
  限制，补跑时受窗口限制。
- 窗口用 job 的 IANA 时区解释；`start > end` 表示跨午夜。
- `interval` 的下次触发落在窗口外时，顺延到下一个窗口起点。
- 创建时校验 `calendar` 的 occurrence 至少有一个落在 active hours 内；否则拒绝。
- 处于窗口外的 due occurrence 记 `skipped: outside_active_hours`，不累计失败。

### 5.6 Jitter

- 默认 0；可选 0–300 秒。
- 由 `hash(run_key) % (jitter+1)` 决定，同一 run_key 的重试不变。
- 用途是多 job 同分钟到期时错峰；单用户场景不默认开启。

### 5.7 上限

| 项 | 值 | 说明 |
|---|---:|---|
| host job 总数 | 50 | 所有生命周期都计入 |
| 单会话 loop | 50 | 现有 `MAX_SCHEDULED_TASKS` |
| prompt | 8 KiB | UTF-8；模型工具与 CLI 都校验 |
| `interval` 最短 | 60 秒 | 与现有工具一致 |
| headless 并发 | 1 | 可配 1–4 |
| run 超时 | 30 分钟 | 可配 60 秒–2 小时 |
| 尝试次数 | 3 | 可配 1–5 |
| run 保留 | 90 天 / 1000 条每 job | tick 时清理 |
| 审计保留 | 90 天，单文件 10 MB 轮转 | |

## 6. 执行

### 6.1 Tick 与认领

```
run-due:
  lock scheduler.lock
  reap_stale_runs()                  -- 心跳超时 → retry_wait 或 failed
  promote_retry_wait()               -- retry_at 到期 → claimed
  for job in jobs:
    verify(owner, signature, schema)
    sync job_state
    if active and due:
      decision = decide(misfire)
      if decision in (skipped, missed):
        INSERT OR IGNORE runs(run_key, status=decision, reason=...)
        advance next_run_at
      if decision == run_now and running_count < max_concurrent_runs:
        INSERT OR IGNORE runs(run_key, status=claimed, claim_token=random)
        if inserted: advance next_run_at; spawn supervise
  release lock
```

- 认领靠 `runs.run_key` 主键；`INSERT OR IGNORE` 影响行数为 0 说明已有记录，
  直接跳过。
- 并发已满时本轮不认领，due job 留到下个 tick；超过 `max_lateness` 后按
  §5.3 记为 `missed`，不无限堆积。
- `claim_token` 是 128-bit 随机值，只有认领方能拉起对应 run；`schedule exec`
  校验 token。
- 认领或记 `skipped`/`missed` 时推进 `next_run_at`，崩溃不会导致同一
  occurrence 无限重认领。
- 全局锁只覆盖“读 job + 认领 + 起进程”，不覆盖 headless 执行。

### 6.2 Session lease 与 inbox

`delivery.existing` 需要保证同一会话只有一个执行者：

1. 会话目录下有 `session.lock`（OS 文件锁）。TUI 打开会话时持有写者租约，
   headless 执行时持有排他租约；同一时刻只有一个写者。
2. `run-due` 只做预判，不长期持锁：
   - 锁主 PID 存活（TUI 打开着）：把 run 标成 `queued`，写
     `~/.grok/schedules/inbox/<session-id>/<job-id>__<scheduled-at-ms>.json`
     （prompt、job_id、run_key、创建时间），由 TUI 在 idle 时认领执行，
     `executor=tui`。文件名避开 `:` 等 Windows 非法字符。
   - 没有 live owner：spawn supervisor，并把 `session_id` 传给它；
     supervisor 在启动 `exec` 前以非阻塞方式拿目标会话的排他租约。
     拿到则执行，`executor=runner`；拿不到（TUI 刚好打开）则写 inbox 并
     把 run 标成 `queued`。
   - 锁主 PID 已死：清理 stale lock 后按“没有 live owner”处理。
3. supervisor 持有租约直到 `exec` 退出；`exec` 退出后释放。
4. TUI 认领 inbox：`UPDATE runs SET status='claimed', executor='tui' WHERE
   run_key=? AND status='queued'`；执行完写回 `succeeded/failed`。
5. inbox 超过 `max_lateness` 未认领：标 `missed: inbox_expired`，删除文件。
6. `new_once` / `new_each` 由 runner 自己创建会话，不经过 lease。

这样 TUI 开着时日报进当前会话，TUI 关着时 headless 执行，两条路径不会同时写
同一份 transcript。

### 6.3 Headless exec

`run-due` 只传 job id、run key 和 token，不传 prompt/权限：

```
grok2 schedule supervise --job <job-id> --run-key <run-key> --token <nonce>
  └─ grok2 schedule exec --job <job-id> --run-key <run-key> --token <nonce>
```

`supervise` 是内部命令：创建 Job Object（Windows）或 process group（Unix），
启动 `exec`，按 §6.4 执行超时与心跳检查，杀掉整棵树后写终态。`run-due`
拉起 supervisor 后即退出，不占 timer。supervisor 以 detached 方式启动
（Windows `DETACHED_PROCESS`、Unix `setsid`），脱离 timer 的进程树；timer
任务不配置“结束时终止子进程”。

`schedule exec` 的步骤：

1. 读取 job 文件，校验属主、schema、签名。
2. 读 run 行，要求 `status=claimed` 且 `claim_token=token`；置 `running`，
   写 `pid`/`started_at`/`heartbeat_at`。
3. 解析 skill（项目 → 用户 → bundled），校验 `skill_sha256`；不匹配则
   `failed: skill_changed` 并暂停 job。
4. 若 job 有 `execution.gate`：按创建时固化的 profile/allow 规则在 job 的
   cwd 下前台执行，超时 60 秒。stdout 去控制字符、`<` 转义后截 16 KiB。
   - 空 stdout + 退出 0：run 记 `skipped: gate_quiet`，写 gate 状态后结束，
     不构建 agent。
   - 有输出：附在 prompt 后（`<gate-output>`，标注为命令数据）继续。
   - 非零/超时：首错写 `failed: gate_failed` / `timeout: gate_timeout` 并
     投递一次说明，后续静默计数；不推进 agent。
5. 用固定 profile + allow 规则构建 agent；不读用户交互配置中的审批豁免。
6. 执行 prompt；每 30 秒写心跳；工具调用/结果照常进会话 transcript。
7. 写终态：`succeeded` / `failed` / `timeout`；更新 `job_state` 的
   `last_run_at`、`consecutive_failures`、`pause_reason`。

`schedule exec` 拒绝以下情况：签名无效、job 已删除、run 不是 claimed、
token 不匹配、job 处于 paused/completed/failed、已有同 job 的 running run。

### 6.4 超时与进程树

- `supervise` 在 Windows 用 Job Object、Unix 用 process group 持有 `exec`
  及其工具子进程；超时杀整棵树。
- 心跳超过 `timeout_seconds` 未更新：`supervise` 标 `timeout`，杀进程树；
  不自动重试（长任务重试可能重复副作用），下次 `run-due` 保留终态供
  `run-now` 复查。
- supervisor 自身崩溃：`claimed/running` 且心跳超时 → `failed: runner_lost`；
  若 `attempt < max_attempts` 则 `retry_wait`，否则 `failed`。

### 6.5 重试与退避

- 同一 `run_key` 最多 `max_attempts` 次；延迟 60 秒、5 分钟。
- 重试在 `retry_wait` 状态等待，`run-due` 到期后提升为 `claimed`，token 重新
  生成。
- `skipped` / `missed` 不重试，不计入 `consecutive_failures`。
- 连续 3 个 occurrence 的 run 终态为 `failed` → job `failed`（自动暂停），
  写 `pause_reason`。
- `security_blocked` / `loader_blocked` 只做 1 次 60 秒延迟重试，仍失败立即
  暂停，避免安全软件把连续拉起判为可疑。

### 6.6 失败分类

| 现象 | `error_class` | 处理 |
|---|---|---|
| 非零退出码 | `agent_failed` | 退避重试 |
| gate 非零退出 | `gate_failed` | 首错投递一次；后续静默计数，不计 agent 连续失败 |
| gate 超 60 秒 | `gate_timeout` | 同 `gate_failed` |
| gate 被 allow 规则拒绝 | `gate_blocked` | 首错投递一次；提示补规则或停用 gate |
| 超过 run 超时 | `timeout` | 不自动重试；计入连续失败，3 次后暂停 |
| runner 崩溃/心跳丢失 | `runner_lost` | 重试 |
| `PermissionDenied` / Windows 5 | `access_denied` | 重试 1 次后暂停 |
| Windows 225 / 安全软件拦截 | `security_blocked` | 60 秒后 1 次，随后暂停 |
| `ERROR_FILE_NOT_FOUND(2)` / `(3)` | `binary_missing` | 暂停，提示修路径 |
| `0xC0000135` / `0xC0000142` | `loader_blocked` | 同 `security_blocked` |
| skill 哈希不匹配 | `skill_changed` | 暂停，要求刷新 |
| 会话不存在/已归档 | `session_missing` | 暂停，提示改 delivery |
| 模型不在 catalog | `model_unavailable` | 暂停，提示改模型 |
| 签名/属主校验失败 | `signature_invalid` | 拒绝执行，审计告警 |
| 同一会话忙 | `session_busy` | 60 秒 ×3，然后 `skipped` |

### 6.7 首次预检与试跑

`schedule add` 写 draft 后做两档检查：

- **preflight（默认）**：exe 存在且 `--version` 5 秒内返回；cwd/skill/脚本路径
  在允许范围；cron 能算出下一次；delivery 会话存在；profile/allow 规则可解析；
  `execution.gate` 非空、≤2048 字符、shell 可解析，且 allow 规则覆盖它。
- **trial run（可选 `--trial run`）**：用与正式 fire 相同的 spawn 路径和权限
  跑一次，流式回显输出，检查退出码与产物。适合日报这类可重跑的 job；有外部
  副作用的 job 用 preflight。

预检失败 → job 保持 `draft`，写 `pause_reason=preflight_failed`，不装 timer，
状态页给出具体原因。预检通过 → 询问是否安装 timer；安装后 job 转 `active`。

### 6.8 Timer

| 平台 | 注册方式 |
|---|---|
| Windows | `schtasks /Create /SC MINUTE /MO 1 /TN GrokSchedule-<SID> /TR "\"<grok2>\" schedule run-due"` |
| Linux | systemd user timer，`OnCalendar=*-*-* *:*:00` 或 `OnUnitActiveSec=60` |
| macOS | launchd `StartInterval=60` |

- 任务名带用户 SID/UID，避免多用户冲突。
- `install-timer` 幂等；`uninstall-timer` 只删 timer，保留 job。
- 安装/卸载都打印完整命令，并在 TTY 里确认。
- timer 的 stdout/stderr 写 `~/.grok/logs/schedule-timer.log`，由 `run-due`
  自身轮转。

## 7. 安全

### 7.1 控制清单

1. **同用户 ACL**：Windows owner-only DACL；Unix `0700`/`0600`。读取前校验
   `created_by` 与当前 SID/UID。
2. **HMAC 验签**：Windows 用 DPAPI（CurrentUser）保护 32 字节密钥；Unix 用
   `0600` 密钥文件或 OS keychain。签名覆盖除 `signature` 外的 canonical JSON。
3. **模型与 host 分离**：`scheduler_*` 没有 host 能力；`schedule add` 要求
   TTY；TUI 确认页显示完整 job 与 timer 命令。
4. **命令面最小化**：job 默认只存 prompt/skill/cwd/模型/权限；runner 固定调用
   当前 `grok2`。唯一允许存储的 shell 命令是 `execution.gate`，必须在创建/
   编辑确认页完整显示并经本地交互用户确认，模型、subagent 与远程端不能写入。
   prompt 里的 shell 走 agent 工具权限、审计和 allow 规则。
5. **cwd trust**：只允许 trust store 中的本地路径；拒绝 UNC、网络盘、`..`、
   symlink 逃逸、系统目录。
6. **权限固定**：headless 禁 `--yolo`；`permission_profile` 与 `allow_rules`
   在创建时固化，运行中不能扩权；需要更高权限必须重新创建并二次确认。
7. **单飞/频率/上限**：全局 tick 锁、run 主键、每 job 单飞、并发 1、50 条
   上限、最短 60 秒、超时与连续失败暂停。
8. **远程只读**：ACP/leader/API 客户端只能 list/status/records；create/edit/
   pause/resume/remove 一律拒绝。
9. **可撤销**：`pause` 立即停止后续触发；`remove` 删 job 与 runs；已投递的
   消息不回滚。
10. **审计**：`~/.grok/logs/schedule-audit.jsonl` 记录创建、编辑、暂停、恢复、
    删除、run 开始/结束；只记 prompt 的 sha256，不落明文。

### 7.2 签名与文件写入

- canonical JSON：键按字典序、无多余空白、UTF-8、数字用最短表示；签名覆盖
  除 `signature` 外的全部字段。
- 创建/编辑：写临时文件 → fsync → rename；签名在 rename 前完成。
- 读取：属主校验 → schema 校验 → 签名校验 → 运行期再校验一次（防 TOCTOU）。
- 密钥轮换：`schedule rekey` 重新签名全部 job；旧密钥归档到
  `~/.grok/schedules/keys/`，保留一个版本。
- 手工改 JSON 会验签失败；`schedule edit` 是唯一受支持的修改入口。

### 7.3 信任边界

这套控制防的是：提示注入、其他本机用户、离线备份/同步工具的误改、手工编辑
事故，以及模型/远程客户端越权创建。它防不住已经以当前用户身份执行任意代码
的恶意进程：这类进程可以解密 DPAPI 密钥、直接改 SQLite 台账，也能读会话
transcript。OS 账户边界之外的安全不在本设计范围内。

TTY 要求的作用是让“创建常驻计划”始终经过一个人类可见、可拒绝的确认页，
从而切断提示注入到 host 的路径；它不把本机用户当成敌人。

### 7.4 Prompt 的敏感性

job 文件不存密钥，但 prompt 可能包含业务信息。备份/云同步
`~/.grok/schedules/` 前要提示用户；`schedule list` 默认只显示 name 与摘要，
`--json` 才输出完整 prompt。

## 8. UX

### 8.1 CLI

```
grok2 schedule add --name "工作日日报" --weekdays 19:00 \
  --prompt-file D:\tmp\daily-report.txt --skill daily-report \
  --cwd D:\CODE\ai\daily-report --model relay/deepseek-flash \
  --gate-file D:\tmp\check-report.txt \
  --permission-profile workspace-write \
  --allow "Bash(python scripts/index_logs.py:*)" \
  --allow "Write(reports/**)" \
  --deliver new-each:keep=3 --catch-up latest --max-lateness 24h

grok2 schedule list [--json]
grok2 schedule show <id> [--json]
grok2 schedule edit <id> [--name|--schedule|--prompt-file|--deliver|...]
grok2 schedule pause <id>
grok2 schedule resume <id>
grok2 schedule run-now <id> [--foreground]
grok2 schedule records <id> [--limit 20]
grok2 schedule remove <id>
grok2 schedule install-timer
grok2 schedule uninstall-timer
grok2 schedule status
grok2 schedule rekey
```

- `add` 要求 stdin 是 TTY；`--yes` 只跳过第二次“确认安装 timer”，不跳过 TTY。
- `edit` 重新签名；改 schedule 会重算 `next_run_at`；改 prompt 会清空该 job 的
  连续失败计数。
- `run-now` 生成 manual run_key，不推进 `next_run_at`；默认后台执行，打印
  run_key。
- `status` 显示 timer 最后 tick、每个 job 的 next/last、未读失败、未认领 inbox。

### 8.2 创建流程

1. 解析参数 → 校验 → 生成 job JSON。
2. 展示完整 job（含 schedule 的人类可读形式、未来 3 次触发、cwd、skill、
   profile、allow 规则、timeout）。
3. preflight；可选 trial run。
4. 询问 `Install timer now? [y/N]`。
5. `y`：验签写盘、写 `job_state`、安装 timer、job 转 active。
6. `n`：job 保持 draft，`schedule install-timer` 后续可补。

### 8.3 `/schedule` 页面

- 列表：name、状态、下次触发、最近结果、连续失败数、gate 的 quiet/failure
  计数。
- 详情：规则、delivery、cwd/skill/model、allow 规则、gate 命令、未来 3 次、
  records。
- 操作：pause/resume/run-now/remove；创建与编辑走 CLI 同一套校验和确认页。
- 记录：默认最新 20 条，可加载更多；显示 scheduled_at、状态、耗时、退出码、
  error_class、会话跳转。
- 启动时横幅：有 `failed`/`paused`/未认领 inbox 时提示。

`/schedule` 只能在本地 TUI 打开；它调用与 CLI 相同的创建/编辑函数，不经过
模型工具，也不把 job 内容注入当前会话上下文。

### 8.4 记录与保留

- 默认保留 90 天或每 job 1000 条；tick 每天清理一次。
- `records` 按 `scheduled_at DESC` 分页；删除 job 时级联删除。
- 审计日志独立于 run 台账，删 job 不删审计。

## 9. 观测

| 事件 | 字段 |
|---|---|
| `schedule.job.created` | `job_id`, `name`, `schedule_kind`, `delivery_target`, `actor`, `prompt_sha256` |
| `schedule.job.edited` | `job_id`, `changed_fields`, `actor` |
| `schedule.job.paused` | `job_id`, `reason`, `actor` |
| `schedule.job.resumed` | `job_id`, `actor` |
| `schedule.run.claimed` | `job_id`, `run_key`, `scheduled_at`, `trigger`, `attempt` |
| `schedule.run.started` | `job_id`, `run_key`, `executor`, `pid` |
| `schedule.run.succeeded` | `job_id`, `run_key`, `duration_ms`, `session_id` |
| `schedule.run.failed` | `job_id`, `run_key`, `duration_ms`, `error_class`, `exit_code` |
| `schedule.run.skipped` | `job_id`, `run_key`, `reason` |
| `schedule.run.missed` | `job_id`, `run_key`, `coalesced_count`, `reason` |
| `schedule.timer.tick` | `duration_ms`, `due_count`, `claimed_count` |
| `schedule.timer.installed` | `platform`, `task_name` |

- 所有事件写审计 JSONL，并打 `tracing` span `schedule.run`。
- `schedule status --json` 输出 timer 健康、job 汇总、最近失败，便于脚本监控。
- v1 不引入 Prometheus/外部推送；失败在下次 TUI 启动时展示。

## 10. 分期与非目标

### 10.1 实现分期

| 阶段 | 范围 | 验收 |
|---|---|---|
| S0（已完成） | Tier A `/loop`、墙钟日程、durable、50 条、7 天 TTL | v1.0.90/91 已发 |
| S1 | job schema、签名/ACL、`schedule add/list/show/edit/remove`、preflight、gate 校验/确认 | 手改 job 验签失败；非 TTY 拒建；subagent/模型无法写入 gate |
| S2 | run 台账、`run-due`、`schedule supervise/exec`、Windows timer、gate 执行与状态、失败分类/退避 | TUI 关闭后到点产出；同 run_key 只执行一次；quiet gate 不建 turn |
| S3 | 三种 delivery、session lease/inbox、active hours、run-now、records | TUI 开着进当前会话；关着 headless；忙时 latest-wins |
| S4 | `/schedule` 页面、通知、Linux/macOS timer、rekey、清理 | 与 CLI 行为一致；三平台 timer 冒烟 |

S1/S2 先做 Windows（用户当前平台）；S3 的 session lease 是 Tier B 与现有
Tier A 的衔接点，优先级高于 S4 的 UI。

### 10.2 非目标（v1）

- 模型创建/修改 host 计划；远程创建；跨机器同步。
- 外部 IM/webhook/邮件投递；`kind: command` 的纯脚本 job。
- 追赶所有错过的 occurrence；无人值守的权限提升。
- 多用户共享 job；系统级（非 per-user）timer。
- exactly-once 投递到外部系统；本机会话内以 run 台账去重。

## 11. 验收

**创建与安全**

- [ ] 非 TTY 执行 `schedule add` 被拒；模型工具无法创建 host job。
- [ ] subagent 调 `scheduler_create` 返回明确错误。
- [ ] 手改 job 的 prompt/cwd/schedule → 验签失败，`run-due` 拒绝执行。
- [ ] 其他本机用户读取 `~/.grok/schedules` 被 ACL 拒绝。
- [ ] job 指定任意 exe / UNC cwd / `..` 逃逸 → 创建被拒。
- [ ] gate 为空/只有注释/超过 2048 字符 → 创建被拒；subagent 创建或修改
      gate 返回明确错误；一次性任务不能带 gate。
- [ ] gate 静默退出 0 → 不建 turn、不进对话，cadence 仍推进；有输出 → 输出
      以 `<gate-output>` 数据块附在 prompt 后，`<` 已转义。
- [ ] gate 失败/超 60 秒 → 首错报一次，后续静默计数；恢复后计数清零。

**调度与幂等**

- [ ] timer 每分钟 tick；`last_tick.json` 更新；停 timer 后 `status` 告警。
- [ ] 同一 `run_key` 在 timer 抖动、`run-due` 重入、崩溃重启后只执行一次。
- [ ] 关机错过 3 次日报 → 只补最近一次，`coalesced_count=3`，不连发 3 条。
- [ ] one-shot 超过 max_lateness → `missed`，lifecycle=completed，不再触发。
- [ ] 连续 3 个 occurrence 失败 → job `failed`；`resume` 后恢复。
- [ ] active hours 外的 interval 触发顺延，不累计失败。
- [ ] DST 跳变/回拨：不存在的时刻跳过，重复时刻只触发一次。

**执行与投递**

- [ ] TUI 关闭时，`new_each` 日报产出新会话与报告文件。
- [ ] TUI 打开目标会话时，run 进 inbox，idle 后由 TUI 执行，`executor=tui`。
- [ ] TUI 与 headless 同时可用时，只有一方执行（session lease）。
- [ ] 忙时同 job 的多次投递 latest-wins，TTL 30 分钟后丢弃。
- [ ] 超时杀进程树，run 记 `timeout`，不自动重试。
- [ ] kill runner → 下次 tick 记 `runner_lost` 并按 attempts 重试。
- [ ] 模拟 `ERROR_VIRUS_INFECTED` / `0xC0000135` → `security_blocked`/
      `loader_blocked`，暂停且不密集重试。
- [ ] skill 内容变更 → `skill_changed`，暂停并提示刷新。

**限制与记录**

- [ ] 第 51 条 host job 被拒；单会话第 51 条 loop 被拒。
- [ ] prompt 超过 8 KiB 被拒。
- [ ] `max_concurrent_runs=1` 时第二个到期 job 等到下一 tick。
- [ ] run 记录按 90 天/1000 条清理；`records` 分页正确。
- [ ] 审计只含 prompt sha256，不含明文。

## 12. 与现有代码的衔接

| 现有件 | 定稿后的角色 | 需要的小修 |
|---|---|---|
| `scheduler_create/list/delete` | Tier A 模型面 | 已加 gate 字段、8 KiB prompt 上限、gate 的 subagent 拒绝 |
| `SchedulerActor` | Tier A 执行与恢复 | 已加到期 gate 执行、gate 状态记账与 quiet skip |
| `SchedulerCreateInput.durable` | 会话 resume 恢复 | 文档明确不注册 OS timer |
| `MAX_SCHEDULED_TASKS=50` | Tier A 上限 | 与 host 50 条独立计数 |
| `RECURRING_TASK_TTL_DAYS=7` | interval 任务 TTL | wall-clock 不设 TTL |
| `grok2` argv0 identity | runner 调用当前可执行文件 | 无需改 |
| session transcript / resources | Tier B 投递目标 | 增加 `session.lock` 租约与 inbox 目录 |

新增模块（S1–S3）：

- `xai-grok-tools` 的 `scheduler/gate.rs`（Tier A 已实现：校验、执行、状态
  记账、prompt 包装）；
- `xai-grok-shell` 的 `schedule` 子命令与 CLI 参数解析；
- `schedule` 领域 crate/模块：job schema、签名、cron 计算、run 台账；
- `run-due`/`supervise`/`exec`/`install-timer` 子命令；
- TUI `/schedule` 页面与 inbox 认领。

实现顺序按 §10；本文不附带代码改动。

## 13. 实施状态（v1.0.99，2026-12-17）

S1–S3 代码随 v1.0.99（`4bbc1aed`）发版并部署，新增：
`crates/codegen/xai-grok-shell/src/schedule/{mod,cron,job,db,engine,timer}.rs`
与 `crates/codegen/xai-grok-pager/src/schedule_cmd.rs`。

- 已实现：§10.1 S1–S3 主体（签名 job、SQLite 台账、run-due/监督/执行、gate、
  三种 delivery、lease/inbox、active hours、run-now、records、Windows timer）；
  CLI 隐藏子命令 `run-due/supervise/exec`。
- 偏差／未完成（转 S4 或后续）：DPAPI 未接、`/schedule` TUI 页面/通知未做、
  trial run 未做、preflight 未跑 exe `--version`、gate 首错会话投递未做、
  `keep_sessions` 裁剪未做、Linux/macOS timer 未冒烟、run-now 未做 existing
  活跃预检、session lease 位于 `schedules/leases`。
- 发版证据与验证记录见 `docs-local/PATCHES.md` v1.0.99 节。

### TUI inbox 认领（v1.0.99 后，`c084fb2d`）

- 新增 `xai-grok-shell/src/schedule/tui.rs`：按打开会话扫描 inbox、原子认领
  `queued` run（保留 `claim_token`，记录 `executor=tui`/pid/会话）、30 秒心跳、
  过期标 `missed: inbox_expired`、校验 job 签名/lifecycle/`skill_sha256`、
  复用 exec gate 与 `finalize_run`。
- pager 新增 `app/schedule_inbox.rs`：每 2 秒对 idle 会话轮询；认领后生成
  `scheduler-fired-*` 本地 turn 并 `SendPrompt`，忙时挂起到会话空闲；
  `PromptResponse` 按 prompt id 匹配后写回终态。
- 验证：CI run `50063078758` Linux/Windows 双绿；shell 单测 6 个、pager
  单测 5 个（`schedule_inbox` filter 已加入 `build.yml`）。仍未部署。

## 附录 A：Job 示例

```json
{
  "version": 1,
  "id": "01JGF7V3M8YQ4K2N5P6R7S8T9V",
  "name": "工作日日报",
  "schedule": {
    "kind": "calendar",
    "cron": "0 19 * * 1-5",
    "timezone": "Asia/Shanghai"
  },
  "misfire": {
    "policy": "latest",
    "grace_seconds": 300,
    "max_lateness_seconds": 86400
  },
  "active_hours": null,
  "delivery": {
    "target": "new_each",
    "keep_sessions": 3
  },
  "execution": {
    "kind": "agent",
    "prompt": "执行今天的日报：索引增量日志、汇聚、生成报告并写到 reports/<date>.md。",
    "skill": "daily-report",
    "skill_sha256": "9f2c...",
    "cwd": "D:\\CODE\\ai\\daily-report",
    "model": "relay/deepseek-flash",
    "permission_profile": "workspace-write",
    "allow_rules": [
      "Bash(python scripts/index_logs.py:*)",
      "Bash(python scripts/aggregate.py:*)",
      "Write(reports/**)"
    ],
    "timeout_seconds": 1800,
    "max_attempts": 3
  },
  "created_at": "2026-12-13T10:00:00+08:00",
  "created_by": "S-1-5-21-0000000000-0000000000-0000000000-1001",
  "signature": "hmac-sha256:3a7f..."
}
```

## 附录 B：对标源码指针

- DeepSeek harness `4b399c39a6`
  - `docs/user/guide/schedule.md`
  - `packages/schedule/schedule/README.md`
- zcode `a4b44451`
  - `packages/shared/src/automation-types.ts`
  - `packages/services/src/session/automationService.ts`
  - `packages/desktop/src/scheduler/index.ts`
- MiniMax Code `30dd6f2`
  - `packages/agent-modules/cron/src/types.ts`
  - `packages/agent-modules/cron/src/executor.ts`
  - `packages/agent-modules/cron/src/busy-queue.ts`
- Kimi Code `21406fb`
  - `packages/agent-core-v2/src/features/cron/cronService.ts`
  - `packages/agent-core-v2/src/features/cron/tools/cron-create/cron-create.ts`
- qwen-code `84b5b53f`
  - `docs/users/features/scheduled-tasks.md`
  - `packages/core/src/services/cronScheduler.ts`
  - `packages/core/src/services/cron-gate.ts`
  - `packages/core/src/tools/cron-create.ts`
