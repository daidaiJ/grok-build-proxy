# Fork harness 成本与效率专项（2026-12）

**状态：** 立项评估完成，待用户排期。本轮只写文档与只读取证，不改代码、不跑构建。
**输入：** `docs-local/minimax-harness-efficiency-2026-12/README.md`、`docs-local/zcode-harness-efficiency-2026-12/README.md`、`docs-local/zcode-v4-port/README.md`、`docs-local/token-economy-port/harness-cost-roadmap-2026-11-20.md`。
**数据快照：** 2026-12-09 13:26（本地），本机 v1.0.87，默认模型 `ocgo-deepseek-v4.1-flash`（Responses，300k context，max output 128k，auto compact 80%）。
**证据标记：** `[实测]` 本地账本/日志；`[代码]` 只读代码审查；`[估算]` 按 `$0.15/M` 未命中输入、`$0.03/M` 缓存输入、`$0.60/M` 输出计价；`[待测]` 需补采样。

## 0. 结论（先读）

1. **当前 7 天基线：** 1,969 次调用、19 个会话、236.93M 输入 token，缓存命中 97.44%，总成本约 **$8.83**，`$0.00449/call`。缓存读取占支出 78.4%，输出占 11.3%，未命中输入占 10.3%。`[实测]`
2. **当前最大的可归因浪费是 send-now 取消：** 30 次取消、29/78 个回合被取消；被取消回合的毛成本 **$0.94/7d（10.7%）**（2026-12-10 复测 23.1%，见 §12）。本仓已有 `[ui].follow_up_behavior = "steer"` 的 step 边界插话底座，`Ctrl+C` 仍是取消；剩余工作主要是默认值、路由与观察，不需要重写回合模型。`[实测][代码]`
3. **前缀稳定已经基本到位：** 28 次缓存断崖中 18 次是 `history_rewrite`（压缩/重写），10 次 `unknown` 多数是新回合冷启动或首次请求的正常未命中，未发现系统提示、skill 名单或工具声明在会话中反复改写。MiniMax/ZCode 的 Prompt Snapshot、窗口冻结在本仓的剩余收益很小。`[实测][代码]`
4. **冷窗口 microcompaction 在工作：** 16 次 `shell.idle_microcompact.fired`，累计释放约 901k token；`shell.replay_diet` 另有 20 次事件。27 次跳过中 19 次是“等待期有排队输入”，属于设计内行为。无需新机制，先观察和微调门控。`[实测]`
5. **工具/MCP 层已经比较省：** MCP 工具默认不内联，走 `search_tool`/`use_tool`；MCP 结果已做 content/structuredContent 二选一；本机只有 13 个 MCP 工具。剩余缺口是 per-server 状态事实，不是“工具 schema 太大”。`[代码][实测]`
6. **压缩调用本身便宜：** 13 次压缩调用约 $0.148；压缩引发的 `history_rewrite` 缓存断崖约 $0.34（一阶上界）。两项合计约 5.5% 支出，且压缩断崖无法靠“保留旧前缀”完全消除——历史被替换，前缀必然失效。`[实测][估算]`
7. **输出上限、preflight cap、压缩后文件回补目前都缺本地证据：** 7 天日志未见 `max_tokens_truncation`/上下文溢出事件，1,194 次推理 0 次重试。先测量，再决定是否实现；不要按厂商设计直接排 P0。`[实测]`

**建议：** 第一批先做“归因测量 + 切/验证 steer 插话”；`search_tool` 状态事实、文件回补、skill 指纹作为低风险小件；preflight cap、output-limit Continue、窗口冻结、PTC 等有数据或用户拍板后再进。具体候选见 §5。

## 1. 范围与方法

**范围：** 本仓 harness 的 token 成本、请求次数、缓存命中、压缩、工具发现、后台/子代理与交互取消。以两篇厂商专题为机制来源，以本仓账本和只读代码为事实来源。

**非目标：**
- 不改 `auto_compact_threshold_percent`（用户已冻结）。
- 不重复已核实存在的机制（system 快照、skill 增量、MCP 去重、replay diet、microcompact、后台 subagent 等）。
- 不把厂商评测百分比当本仓预期收益。
- 不做上游同步、不碰 `.qwen/` 未跟踪目录、不跑本地构建。

**方法：**
1. 从两篇专题抽取候选机制，按“前缀稳定、工具与 MCP、压缩、子代理与后台、行为与注意力”分组。
2. 用 `rg`/只读代码把每条映射到本仓：已有 / 部分 / 缺口，并记录文件指针。
3. 用本机账本与统一日志做零编译取证：`~/.grok/cache/model-usage.jsonl`、`~/.grok/cache/cache-breaks.jsonl`、`~/.grok/logs/unified.jsonl`。
4. 按“收益 × 证据强度 × 改动风险”给出建议优先级；最终排期由用户决定。

**口径限制：**
- 计价是估算，不是账单；网关可能有折扣、缓存计价差异或免费额度。
- 统一日志覆盖 TUI 会话的一个子集，且会轮转；账本覆盖更全，但没有回合边界。
- 7 天窗口是移动的；本文所有数字锁定在 2026-12-09 13:26 快照。
- `cache-breaks.jsonl` 的 `unknown` 分类对“新回合导致命中率下降”有误报，§2.4 已按 `cachedBefore/After` 与 `gap` 做人工归因。

## 2. 当前基线（v1.0.87，2026-12-03~09）

### 2.1 总量

| 指标 | 7 天 | 说明 |
|---|---:|---|
| 调用次数 | 1,969 | `purpose` 含 main/compaction |
| 会话数 | 19 | 账本 `sessionId` |
| 输入 token | 236.93M | `promptTokens` |
| 缓存命中 token | 230.87M | 97.44% |
| 未命中输入 | 6.06M | 10.3% 支出 |
| 输出 token | 1.663M | 11.3% 支出 |
| 估算成本 | **$8.83** | `$0.00449/call` |
| TTFT p50 | 2,435ms | 账本样本 |

**成本构成（估算）：**

| 项 | 金额/7d | 占比 | 说明 |
|---|---:|---:|---|
| 缓存输入 | $6.93 | 78.4% | 230.87M × $0.03/M |
| 未命中输入 | $0.91 | 10.3% | 6.06M × $0.15/M |
| 输出 | $1.00 | 11.3% | 1.663M × $0.60/M |
| 合计 | **$8.83** | 100% | |

### 2.2 调用构成

| 项 | 调用 | 输入 | 命中 | 输出 | 估算成本 |
|---|---:|---:|---:|---:|---:|
| main | 1,956 | 235.19M | 97.55% | 1.560M | $8.685 |
| compaction | 13 | 1.74M | 83.54% | 0.103M | $0.148 |
| 合计 | 1,969 | 236.93M | 97.44% | 1.663M | $8.833 |

### 2.3 回合与取消

| 指标 | 数值 | 说明 |
|---|---:|---|
| 日志内回合 | 78 | `turn.complete` |
| 推理调用 | 1,194 | `shell.turn.inference_done` |
| 平均调用/回合 | 15.3 | 日志样本，非账本全量 |
| `send_now` 取消 | 30 次 | `shell.cancel.processing`，trigger=`send_now` |
| 被取消回合 | 29 / 78 | 37.2% |
| 被取消回合的调用 | 259 | 从 prompt start 到 cancel 的账本行 |
| 被取消回合毛成本 | **$0.944** | 占 7d 支出 **10.7%** |
| 被取消回合输入 | 22.51M | 命中 94.70% |
| 被取消回合输出 | 209.3k | 占输出 token 12.6% |

> 毛成本包含取消前已经完成的有效工作，净浪费会低一些；但这是当前最清晰的可归因交互浪费。

### 2.4 缓存断崖

| 项 | 次数 | 一阶额外成本 | 说明 |
|---|---:|---:|---|
| `history_rewrite` | 18 | $0.340 | 压缩/历史重写，前缀被替换 |
| `unknown` | 10 | $0.044 | 多数为新回合/冷启动；见下 |
| 合计 | 28 | **$0.383** | 占 7d 支出 4.3% |

`unknown` 的 10 次逐条归因：

- 2 次空闲 >300s：缓存本来就会过期，不算 harness 浪费。
- 3 次新会话冷启动（16:59、10:46、10:49）：首次请求本来没有可复用前缀，属于正常未命中。
- 2 次间隔低于 300s 但 `cachedAfter=0`（26s、165s）：可能是网关提前过期或换 worker，需请求 dump 才能确认。
- 1 次部分下滑（26.2k → 18.4k）：新回合插入内容导致，不是 system/skill 改写。
- 2 次 `cachedAfter≈上一请求 prompt`：新回合正常未命中，检测器误报。

**结论：** 当前数据不支持“系统提示/skill/工具声明在会话中反复改写”是主要断崖来源。`history_rewrite` 才是主因；13 次压缩调用是其中可归因的主要来源，其余可能来自 replay diet 或手动压缩。

### 2.5 冷窗口 microcompaction / replay diet

| 指标 | 数值 | 说明 |
|---|---:|---|
| `shell.idle_microcompact.fired` | 16 | 7d 日志；冷窗口 microcompaction |
| 每次释放 token | 9,051 ~ 139,846 | 中位约 56k |
| 累计释放 | 901,295 | 触发时快照 |
| `skipped` | 27 | 19 排队输入、4 低于最小 prompt、2 低于回收阈值、2 本回合已执行 |
| `shell.replay_diet` | 20 | 7d 日志；账本无单独 token 字段 |
| `shell.relay_compact` | 2 | `relay_summary_verbatim_missing=0` |

冷窗口 microcompaction 的 16 次 fired 说明 `[compaction] idle_microcompact` 默认开启；跳过的主因是“等待期有排队用户输入”，这是为了避免在用户马上要发下一条消息时做无意义压缩，属于设计内行为。`replay_diet` 在本机未显式配置，默认开启；它的释放量目前没有单独入账，M0 需要把 `shell.replay_diet` 与 `shell.idle_microcompact` 的 token 效果分开归因。

### 2.6 MCP、skills、工具面

| 项 | 数值 | 说明 |
|---|---:|---|
| MCP ready 事件 | 14 | 7d 日志，5 个 server |
| MCP 工具数 | 13 | 快照事件 |
| MCP 初始化耗时 | 4–15s | 样本小，仅作量级参考 |
| 首提示 grace | 2s | `mcp_snapshot.rs:15` |
| 交付工具前缀等待 | 默认 15s / 模板 60s | `mcp_snapshot.rs:16` |
| 本机 skills | 58 | 用户 36 + bundled 22 |
| skill 名单估算 | ~11.2k chars / ~2.8k tokens | 描述总 5.6k chars + 名称/路径 |
| 压缩后全量重发 | 13 次 × ~2.8k ≈ 36k token/7d | 约 $0.001，可忽略 |

工具 schema 在 2026-11 路线中约占 5.7% 上下文；MCP 工具默认不内联，本机只有 13 个 MCP 工具，因此“工具目录预算/2k catalog”不是当前瓶颈。

## 3. 机制对照表（本仓现状）

### 3.1 前缀稳定

| 机制 | 本仓状态 | 证据/指针 | 评估 |
|---|---|---|---|
| System Prompt Snapshot / 窗口冻结 | **已有主收益** | `xai-chat-state/src/actor/request_builder.rs:135-215` 的 in-history placement；`state.rs:210-230`；压缩会重建快照 | 默认 Responses 模型走 in-history，system 变化追加到尾部，旧头保留；Messages 后端仍有 in-place 回退，但非当前默认。无需重复立项。 |
| 变量字段移出 system（日期/语言/预算） | **已有** | `<user_info>` 在首条用户消息（`xai-grok-agent/src/prompt/user_message.rs`）；system 模板字段变化由 in-history 处理 | 日期变化不会改写 system 头；会话内前缀稳定。无需动作。 |
| Skill 增量公告 + 指纹 + 压缩后回补 | **部分** | `skills/types.rs:132-137` 的 `dedup_key` 只用 `plugin:name`；`skill_discovery_tracker/mod.rs:420-435`；`listing.rs:605` 压缩后全量重发 | 描述变化不会重新公告；压缩后全量重发约 2.8k token/次，13 次/7d ≈ 36k，收益 <$0.01。只适合做低成本卫生项。 |
| 工具声明在压缩窗口内冻结 | **部分** | MCP 工具默认不内联（`sampler_turn.rs:538`）；每回合 `prepare_tool_definitions` 重建；无显式窗口冻结 | 本机 mid-session MCP 变化少，断崖数据未指向它；优先级低。 |
| 工具目录预算 / ≤2k catalog | **部分** | `tool_index.rs:16-40` 的 deferred builtins 静态列表；MCP 13 工具 | 当前没有目录膨胀问题；不做。 |
| MCP 步骤快照 / 首提示 grace | **已有** | `mcp_snapshot.rs:15` 2s；`sampler_turn.rs:426`；交付等待 15s/60s | 影响首 token 延迟，不是 token 成本；归 startup-perf 观察，不并入本专项。 |

### 3.2 工具与 MCP

| 机制 | 本仓状态 | 证据/指针 | 评估 |
|---|---|---|---|
| `search_tool` BM25 + deferred builtins | **已有** | `implementations/search_tool/mod.rs:1-14`；`tool_index.rs:16-40`；MCP 工具从直接声明中过滤 | 基础能力完整；不需要重做。 |
| per-server `pending/needs-auth/failed` 事实 | **部分** | `search_tool/mod.rs:318-341` 只有 `ready/partial` + 一句通用提示 | 候选 R5；主要收益是减少无效重试，不是省 token。 |
| 无匹配时最多等 5 秒 | **缺口** | `search_tool` 无等待；只有 2s 首提示 grace | 可能增加首 token 延迟；先量 TTFT 再决定。 |
| MCP 结果 content / structuredContent 二选一 | **已有** | `xai-tool-runtime/src/render.rs:237`；`xai-grok-mcp/src/call_result.rs:36` | 已落地，不重复。 |
| 延迟工具参数无损修复 | **部分** | `use_tool/mod.rs:146-211` 只做 `normalize_mcp_arguments` | 失败率未测；低优先级。 |
| PTC / `run_code` | **缺口** | 无 PTC；只有 `use_tool` 单次调用 | 请求数杠杆大，但改动和模型适配风险高；等测量后再评估。 |

### 3.3 压缩

| 机制 | 本仓状态 | 证据/指针 | 评估 |
|---|---|---|---|
| 自动压缩阈值 + reserve 公式 | **部分** | `compaction.rs:2269` 按百分比触发；本机 80%；`request_builder.rs:90` 的 `max_output_tokens` 直接取配置，无 preflight cap | 300k context + 128k output + 80% 阈值存在理论溢出窗口；但 7d 无溢出/重试证据。先测。 |
| Output-limit 3 次 Continue | **缺口** | `xai-grok-sampling-types/src/conversation.rs:569` 的 `LengthPolicy` 只决定 salvage/fail；无续写循环 | 7d 日志未见 truncation；低优先级，除非 M0 采到。 |
| 冷窗口 microcompaction | **已有** | `compaction.rs` + `shell.idle_microcompact.fired/skipped`；16 次 fired | 工作正常；只需观察跳过门控。 |
| 两阶段压缩（工具结果先落盘再摘要） | **缺口/部分** | replay diet 会把旧工具结果打 stub，但没有“落盘 + 二次摘要” | 与 replay diet 重叠；等压缩质量数据。 |
| 压缩后文件正文回补 | **缺口** | `compaction_context.rs:1-150` 只带编辑文件路径；无 read ledger | 候选 R3；先量压缩后重复 Read 次数。 |
| 压缩后任务/子代理状态 | **已有** | `compaction_context.rs:157-234`；`format_active_agent_sections` | 已覆盖运行中任务、子代理、待办、计划循环、工作流。 |
| 压缩后按需检索 | **部分** | 压缩后有 memory 搜索；无文件正文召回 | 质量项，不是直接成本项。 |
| 压缩后 skill 名单增量补发 | **部分** | `listing.rs:605` 全量；无 delta | R8；收益很小。 |

### 3.4 子代理与后台

| 机制 | 本仓状态 | 证据/指针 | 评估 |
|---|---|---|---|
| subagent 默认后台 | **已有** | `grok_build/task/mod.rs:1325-1331` 默认 `run_in_background=true` | 已落地。 |
| 完成通知 / 无需轮询 | **已有** | `spawn.rs:402`、`:469-493` 自动唤醒；`subagent/mod.rs:2110` 2s 进度通知 | 已落地；轮询调用量仍可测。 |
| parked 状态 | **缺口** | 子代理代码未检索到 `parked`；只有并发队列/等待语义 | 候选 B1；先量子代理空转/轮询。 |
| 强编排 + 便宜 worker | **部分** | `[subagents.models]` 当前三角色都指同一模型；配置支持 per-role | 战略项；需要质量评估。 |
| 停滞提醒 | **缺口** | shell 未检索到 `stall` 计时器；zcode R4 | 2–3 人天；低优先。 |
| send-now 改为 step 边界插话（steer） | **已有底座** | `interjection.rs:334-440` 在 tool batch / loop top / turn end 前 drain；`commands.rs:955-970` 的 `Interject`；`follow_up_behavior.rs` 的 `queue|steer`；7d 30 次取消 | 打开 `[ui].follow_up_behavior="steer"`，运行中 Enter 先入 server queue，在 safe point 提升为 `<user_query>` 插话；`Ctrl+C` 仍是 cancel。剩余是默认值与 "Send now" 路由。 |
| 前台预算 15s vs 45–60s | **部分** | `tools/config.rs` 默认 15s；`auto_background_on_timeout` 默认 true | 可配置 A/B；影响取消率和 UX。 |
| 长 sleep 拦截 | **缺口** | 无顶层 `sleep N` 校验；zcode R7 | 0.5–1 人天；低优先。 |

### 3.5 行为与注意力

| 机制 | 本仓状态 | 证据/指针 | 评估 |
|---|---|---|---|
| 收尾/不要停在中途 | **部分** | prompt 层能力，未单独测量 | 不是当前成本瓶颈；不做。 |
| silent-turn 时间窗提醒 | **部分** | fork 机制与 zcode 不同，无本地证据 | 低优先。 |
| 90/10 编排 | **产品决策** | 不是代码移植项 | 不并入本专项。 |
| 旧工具结果 hard clear | **已有** | `request_builder.rs:17` 占位符，`hard_clear_age_turns=10` | 已落地。 |
| read-state `contentSha256` | **缺口** | 仅在 memory 读账本出现，不是文件工具状态 | 省存储/防重复读，不直接省 token；暂缓。 |
| batch tool calls | **部分** | 模型可并行调用；无 `batch_tools` meta-tool；既有 P3 | 请求数杠杆；等 P3 评估。 |

## 4. 逐项评估

### 4.1 先测量（不改行为）

**M0 — 缓存断崖归因与基线报告（2–3 人天）**
- 现状：`cache-breaks.jsonl` 只有 `reason`/`cachedBefore/After`，无法区分“新回合正常未命中”“压缩重写”“MCP/工具/skill 变化”“网关提前过期”。
- 做法：在缓存断崖记录里补 `promptDelta`、`previousPromptTokens`、`systemDigest`、`toolsDigest`、`skillsDigest`、`mcpGeneration`、`compactionSeq`；报表按原因分组，并把新回合/冷启动单独标记。
- 收益：让后续所有缓存/前缀优化可归因；预计把当前 10 次 `unknown` 中的误报剔除，给出真实 mid-session 断崖数。
- 风险：低；只加观测字段。
- 验收：≥90% 断崖有原因；误报率 <10%；不改变请求字节。

**M1 — 压缩后行为与文件回补采样（1–2 人天）**
- 现状：压缩上下文只带编辑文件路径；没有“压缩后重复 Read”的统计；`output-limit` 事件未入账本。
- 做法：从会话 JSONL/工具日志统计压缩后 1–3 个回合内的 `read_file` 重复率、同路径重复次数、`max_tokens_truncation`、reactive compact、上下文溢出错误。
- 收益：决定 R3（文件回补）和 Z2（output-limit Continue）是否值得做。
- 风险：低；只读统计。
- 验收：给出压缩后重复 Read 的调用数与 token 估算；输出截断/溢出计数。

**M2 — 取消、工具失败、子代理轮询采样（1 人天）**
- 现状：send-now 取消已有 30 次/7d 的粗账；工具失败率和子代理轮询量未归因。
- 做法：按 `turn.complete.send_now_cancel`、`shell.tool.exec_done.success`、`task` poll 调用统计；把取消按“用户主动发新消息/长等待/误触”分类（可从 prompt 间隔和工具停留时间近似）。
- 收益：为 H1、B1、R5 提供排期依据。
- 风险：低。
- 验收：取消原因分布；工具失败 top 5；子代理 poll 次数/回合。

### 4.2 低风险、可直接做

**H1 — send-now 改为 step 边界插话（已有底座，0.5–1 人天 + 观察）**
- 证据：30 次取消、29/78 回合、毛成本 $0.94/7d（10.7%）。本仓已有 `[ui].follow_up_behavior = "steer"`：运行中的新消息先入 server queue，在 tool batch / loop top / turn end 前的 safe point 提升为 `<user_query>` 插话；`Ctrl+C` 仍是 `CancelKind::StopGesture`。`[实测][代码]`
- 做法（按你想要的程度选）：
  1. 只改配置：`[ui] follow_up_behavior = "steer"`；验证 Enter 在运行中不再 cancel。
  2. 改默认：把 `queue` 默认改为 `steer`，或首次启动引导。
  3. 改 "Send now" 按钮语义：把 pager 的 `dispatch_send_prompt_now` 路由到 `dispatch_interject`；保留 `Ctrl+C` 作为唯一取消。
- 收益：避免取消回合的 259 次推理 / $0.944 毛成本；插话在下一个 step 被模型看到，不需要重建上下文。
- 风险：插话只在 safe point 生效，长工具期间会等待；UI 需要显示“已插话 / 等待当前步骤”；如果消息在最终 drain 之后到达，会转成 fallback prompt turn（不丢失，但变成下一回合）。
- 验收：取消回合占比下降；插话在一个 step 内被模型看到；`Ctrl+C` 仍立即取消；无消息丢失。

**R5 — `search_tool` per-server 状态事实（1–2 人天）**
- 证据：当前只有 `ready/partial`；失败/需要授权公告在别处，但 `search_tool` 结果里看不到。`[代码]`
- 做法：分组结果增加 `status: ready|pending|needs_auth|failed` 与一句可操作提示；无 MCP 会话的 tools 段字节不变。
- 收益：减少“工具没出现→重试/换关键词”的无效调用；token 收益小，成功率收益中。
- 风险：低；注意不要每回合改变字节，避免前缀抖动。
- 验收：慢 server 场景下 `search_tool` 返回明确状态；无 MCP 会话字节不变；工具失败重试率下降。

**R3 — 压缩后文件正文回补（2–3 人天，先等 M1）**
- 证据：压缩上下文只有编辑文件路径；zcode v4 的 read ledger 方案未移植。`[代码]`
- 做法：记录最近读过的文件（路径、时间、内容 hash、token 估算）；压缩后按时间取最近 5 个，重读磁盘当前内容；单文件 >5k token 或总 >50k token 只放引用；跳过 plan/指令/`.git`；不走工具调用，按读权限过滤。
- 收益：减少压缩后重复 Read；若 M1 显示重复 Read ≥3% 调用，收益可见。
- 风险：中；读盘失败、权限、冷恢复一致性。
- 验收：压缩后重复 Read 调用下降 ≥30%；无权限越界；冷恢复不重复读盘。

**R8 — skill 名单指纹与压缩后增量（1–2 人天）**
- 证据：`dedup_key` 只用名称；压缩后全量重发约 2.8k token/次。`[代码][实测]`
- 做法：dedup key 改用“名称 + 描述/触发词指纹”；压缩后只补未出现在保留段的条目。
- 收益：< $0.01/7d；主要是正确性（描述变更能重新公告）和少量 token。
- 风险：低；注意保留段格式差异。
- 验收：描述变更后能重新公告；压缩前后 skill 段 token 下降 ≥50%；保留段已有名单时不重复。

**R6 — `[skills]` 配置变化触发重载（0.5 人天）**
- 证据：`ConfigUpdate::Skills` 目前只打日志；文件监听不覆盖 `config.toml`。`[代码]`
- 收益：改配置不用重启；不是成本项。
- 风险：低。
- 验收：改 `[skills] paths` 后一次重载，slash 列表与新目录一致。

**R7 — Bash 前台长 sleep 拦截（0.5–1 人天）**
- 证据：无顶层 `sleep N` 校验；zcode R7。`[代码]`
- 收益：避免 25s+ 前台空等和用户取消；与 H1 互补。
- 风险：低；需放行赋值前缀、`timeout`、`;` 组合、`sleep 25s`、background。
- 验收：规则单测覆盖；正常长工具不误报。

### 4.3 条件项（先有数据/拍板）

**Z1 — preflight output cap（1–2 人天）**
- 证据：`max_output_tokens` 直接取 128k；300k context + 80% 阈值 + 128k output 存在理论溢出窗口；7d 无溢出/重试事件。`[代码][实测]`
- 做法：按 `context_window - estimated_input - 1k` 计算本次 `max_tokens`，下限 16k，上限配置值。
- 收益：减少超窗失败/反应式压缩；可能牺牲长输出。
- 风险：中；输出被截断会触发续写/失败。
- 验收：超窗错误为 0；输出截断率不升；长回复完成率不降。

**Z2 — output-limit 3 次 Continue（1–2 人天）**
- 证据：`LengthPolicy` 无续写循环；7d 未见 truncation。`[代码][实测]`
- 做法：检测 `finish_reason=length` 且非工具调用时，注入“从断点继续”并重试，最多 3 次；累计 3 次仍截断则失败。
- 收益：长回复/长文件生成少一次重来。
- 风险：中；可能多一次请求；需防止无限续写。
- 验收：截断后完成率提升；请求数增加 ≤10%；无重复内容。

**Z3 — Bash 前台预算 15s vs 45–60s A/B（0.5 人天 + 1 周观察）**
- 证据：默认 15s 自动转后台；send-now 取消 30 次/7d。`[代码][实测]`
- 做法：配置切换，不改代码；两组用新会话，比较取消率、自动转后台次数、用户等待。
- 收益：可能减少“等不及→发新消息→取消”的循环。
- 风险：长前台命令占用交互；需用户体感拍板。
- 验收：取消率下降 ≥20%；无“该后台却在等”的投诉。

**B1 — subagent parked / 无轮询（3–5 人天）**
- 证据：无 `parked` 状态；已有后台默认与完成通知。`[代码]`
- 做法：子代理等待自己的后台任务时进入 parked，父会话不再收到无进展 tick；完成时一次唤醒。
- 收益：减少空转请求/通知；需先量 poll 次数。
- 风险：中；生命周期与取消边界。
- 验收：poll 调用下降 ≥30%；完成唤醒不丢；取消不悬挂。

**B2 — 强编排 + 便宜 worker（2–3 人天 + 评估）**
- 证据：`[subagents.models]` 三角色同模型；配置支持 per-role。`[代码]`
- 做法：主会话用强模型，explore/plan 或低风险子任务用便宜模型；按任务类型路由。
- 收益：子代理密集任务 10–20% 成本下降；质量需评估。
- 风险：中；子任务质量下降。
- 验收：子代理任务成本下降；成功率不降；人工抽检通过。

**B3 — 两阶段压缩（5–10 人天）**
- 证据：replay diet 只打 stub；无“工具结果落盘 + 二次摘要”。`[代码]`
- 收益：压缩输入更小、摘要质量更高；13 次/7d，收益有限。
- 风险：中；落盘格式、清理、冷恢复。
- 验收：压缩调用 token 下降 ≥20%；摘要质量不降；无残留文件泄漏。

**B4 — 压缩后按需文件召回（10–15 人天）**
- 证据：只有 memory 搜索；无文件正文召回。`[代码]`
- 收益：质量/连续性，不是直接成本；与 R3 重叠。
- 风险：中高；检索质量、权限。
- 验收：压缩后任务完成率提升；重复 Read 下降。

### 4.4 结构性/高风险

**C1 — PTC / `run_code` 有界原型（10–20 人天）**
- 证据：无 PTC；当前 15.3 calls/turn。`[代码][实测]`
- 收益：MCP/只读工具密集任务可把多次往返压成一次代码执行；潜在 10–30% 请求数下降。
- 风险：高；模型适配、沙箱、错误处理、可观测性。
- 建议：等 M0/M1 证明“请求数”是主要瓶颈后再立项；先做 MCP-only、只读、无网络的纯解释器原型。

**P3 — 轮次 → code mode（1–2 周，2026-12-10 调整）**
- 证据：无 `batch_tools` meta-tool；模型可并行调用但缺显式引导；54.6% assistant 消息只带 1 个工具调用。`[代码][实测]`
- 收益：calls/turn 降 5–15%；比 PTC 风险低。
- 建议：reminder 保留；batch 能力并入 code mode 有界原型，参考 OpenCode codemode / psychoscript（见 §12）。

**P2 — 长 turn 中点裁剪（1–2 周，既有路线，数据门控）**
- 证据：长回合 >150k 占日志样本 25.7%；既有路线盈亏平衡 12–16 次调用。`[实测][代码]`
- 收益：长回合 10–20%；短回合不升。
- 风险：缓存断崖、Responses 配对。
- 建议：2026-12-10 暂缓；v1.0.88 样本缓存命中 97.04%，mid-turn 重写前缀会吃掉收益。等更多 >150k 且 >30 calls 回合或 cache-neutral 裁剪点，见 §12。

**B5 — 工具/skill 声明窗口冻结（5–10 人天）**
- 证据：本机 mid-session 变化少；断崖未指向它。`[实测][代码]`
- 收益：低；可能减少少量前缀抖动。
- 建议：暂缓。

### 4.5 不做/暂缓

| 项 | 原因 |
|---|---|
| 改 `auto_compact_threshold_percent` | 用户已冻结；收益与风险需单独拍板。 |
| Prompt Snapshot / system 冻结 | 主收益已由 in-history placement + 顶层 resume 覆盖。 |
| Skill 文件监听/增量公告 | 已有；只差指纹与压缩 delta。 |
| MCP 结果去重 | 已有。 |
| Replay diet / microcompaction | 已有且在工作；先观察。 |
| Tool Search 目录预算/2k 阈值 | 本机 MCP 13 工具，无膨胀。 |
| read-state `contentSha256` | 省存储/防重复读，不直接省 token。 |
| Bunny 90/10、QuickJS/V8、桌面端压缩 | 架构/产品级，超出本轮。 |
| 回复语言附件、total-tokens 提醒 | 无成本证据；P3 可选。 |
| R1/R2 协议与 reasoning 投影 | 属 `zcode-v4-port` P1，不是成本专项。 |

## 5. 排期候选清单（请用户选择）

> 下面是候选，不是最终排期。建议按“先测量 → 低风险 → 条件项 → 结构项”推进；你可以只选其中几项。

### 5.1 建议第一批（测量，4–6 人天）

| ID | 内容 | 目的 | 依赖 | 验收 |
|---|---|---|---|---|
| M0 | 缓存断崖归因 + 基线报告 | 把 28 次断崖归因，剔除误报 | 无 | ≥90% 有原因；误报 <10% |
| M1 | 压缩后重复 Read / output-limit 采样 | 决定 R3/Z2 | 无 | 给出重复 Read 与截断计数 |
| M2 | 取消/工具失败/子代理轮询采样 | 决定 H1/B1/R5 | 无 | 取消原因分布、失败 top 5、poll 次数 |

### 5.2 建议第二批（低风险，7–12 人天）

| ID | 内容 | 预期收益 | 风险 | 证据 |
|---|---|---|---|---|
| H1 | steer 插话（已有底座；切默认/路由） | 避免取消毛成本 10.7%；保留 Ctrl+C 中断 | 低（交互/默认值） | 强（$0.94/7d） |
| R5 | `search_tool` 状态事实 | 工具成功率/重试下降 | 低 | 中 |
| R3 | 压缩后文件回补 | 重复 Read 下降 | 中 | 待 M1 |
| R8 | skill 指纹 + 压缩 delta | <$0.01/7d；正确性 | 低 | 中 |
| R6/R7 | skills 配置重载 / sleep 拦截 | 便利/避免空等 | 低 | 中 |

### 5.3 建议第三批（条件项，2–3 人天 + 1 周观察）

| ID | 内容 | 进入条件 |
|---|---|---|
| Z1 | preflight output cap | M1 发现超窗/反应式压缩 |
| Z2 | output-limit Continue | M1 发现 truncation |
| Z3 | 前台预算 15s vs 45–60s | H1 后仍高取消率 |
| B1 | subagent parked | M2 显示 poll 空转 |
| B2 | 强编排 + 便宜 worker | 子代理成本占比可见 |

### 5.4 建议第四批（结构项，2–4 周）

| ID | 内容 | 进入条件 |
|---|---|---|
| P3 | code mode（reminder 先行） | 第二批后 calls/turn 仍是瓶颈 |
| P2 | 长 turn 中点裁剪 | M0 归因完成，长回合占比确认 |
| B3 | 两阶段压缩 | 压缩质量/token 数据支持 |
| B4 | 按需文件召回 | R3 证明文件连续性重要 |
| C1 | PTC 有界原型 | M1/M2 证明请求数是主瓶颈 |
| B5 | 窗口冻结 | 出现明确的 mid-session 声明变化断崖 |

### 5.5 暂不排

- 改压缩阈值、Prompt Snapshot/system 冻结、skill watcher、MCP 去重、replay diet/microcompaction（已落地）。
- 工具目录预算、2k catalog、read-state hash、Bunny 90/10、QuickJS/V8、桌面端压缩。
- R1/R2 协议修复（走 `zcode-v4-port` P1）。

## 6. 测量计划与验收

### 6.1 数据源

| 数据 | 路径 | 字段/用途 |
|---|---|---|
| 用量账本 | `~/.grok/cache/model-usage.jsonl` | `sessionId`、`purpose`、`promptTokens`、`cachedPromptTokens`、`completionTokens`、`reasoningReplayTokens`、`toolResultTokens`、`ttftMs` |
| 缓存断崖 | `~/.grok/cache/cache-breaks.jsonl` | `reason`、`cachedBefore/After`、`promptTokens`；M0 增补 digest/delta |
| 统一日志 | `~/.grok/logs/unified.jsonl` | `shell.idle_microcompact.fired/skipped`、`shell.replay_diet`、`session.cache_break`、`turn.complete.send_now_cancel`、`shell.turn.inference_done.attempts`、`shell.tool.exec_done` |
| 请求 dump | `~/.grok/dump/` | 仅按需开启；用于 system/tools/skills 字节对比 |
| `/stats` | TUI | 分组成本、命中、断崖汇总 |

### 6.2 指标与门槛

| 主题 | 指标 | 验收门槛 |
|---|---|---|
| 缓存归因 | 断崖有原因比例；误报率 | ≥90%；<10% |
| 前缀稳定 | mid-session 真实断崖/周 | 先建基线，不设降幅 |
| 压缩 | 压缩次数、摘要截断、反应式压缩 | 基线 ±；不新增失败 |
| 压缩后回补 | 重复 Read 调用/压缩 | 下降 ≥30% |
| 输出上限 | truncation 次数、续写成功率 | 0 超窗；请求数 +≤10% |
| 取消 | 取消回合占比、取消毛成本 | 下降 ≥50% |
| 工具状态 | 工具失败重试率 | 下降 ≥30% |
| 子代理 | poll 调用/子代理任务 | 下降 ≥30% |
| 前台预算 | 取消率、自动后台次数 | 取消率降 ≥20%，无体感退化 |
| PTC | calls/turn、$/turn、任务成功率 | calls/turn 降 ≥20%，质量不降 |

### 6.3 方法

- 每个候选先做 3–7 天基线，再改；A/B 用新会话，避免旧历史污染。
- 缓存相关实验必须记录 `system/tools/skills` 字节摘要；只看命中率会被新回合误报。
- 成本估算统一用 `$0.15/$0.03/$0.60 per M`，并在报告中注明价格假设。
- 任何需要运行时证据的实验先向用户申请；本机默认不跑构建。

## 7. 里程碑与依赖

| 里程碑 | 内容 | 出口条件 |
|---|---|---|
| M0 立项评估 | 本文档 | 用户确认候选清单 |
| M1 测量报告 | M0/M1/M2 数据 | 断崖归因 ≥90%；重复 Read/truncation/取消原因有数 |
| M2 低风险批次 | H1、R5、R3、R8、R6/R7 | 无回归；取消成本或重复 Read 至少一项下降 |
| M3 条件项 A/B | Z1/Z2/Z3/B1/B2 | 每项有对照数据，不达标即止损 |
| M4 结构项 | P3/P2/B3/B4/C1/B5 | 由 M1/M2 数据决定，单独立项 |

**依赖关系：**
- M0 → 所有缓存/前缀项。
- M1 → R3、Z1、Z2。
- M2 → H1、R5、R8；R3 可并行。
- H1 → Z3（先看排队后取消率是否仍高）。
- M1/M2 → P3/P2/C1。

## 8. 风险与待拍板

**风险：**
- 计价是估算；网关折扣/缓存计价可能让绝对值偏差。
- 日志轮转和样本偏差；7 天窗口会随活动变化。
- `cache-breaks` 的 `unknown` 对新回合误报；M0 必须归一化，否则会高估前缀问题。
- send-now 排队改变交互；用户可能确实需要立即打断。
- PTC 改变模型行为；质量/沙箱风险高。
- 压缩后文件回补涉及读权限和磁盘一致性；需严格过滤。

**待拍板：**
1. **H1 采用哪种落地？** 选项：只切 `[ui].follow_up_behavior="steer"`（0.5 天）/ 改为默认 / 把 "Send now" 按钮也路由到 interject（约 1 天）/ 暂不做。
2. **第一批是否只做 M0/M1/M2（纯测量）？** 还是并行 R5/R8 这类低风险小件？
3. **PTC 是否本轮立项？** 建议等 M1/M2 证明请求数是主瓶颈后再开。
4. **replay diet A/B 口径：** 本机当前未显式配置 `replay_diet`（默认开，7d 20 次事件）；旧记录曾写“已设 false（A 组）”，本轮已核对并在 `AGENTS.md` 更正，需要确认是否还要做 A/B。

## 9. 与现有台账的关系

- `docs-local/zcode-v4-port/README.md`：R1/R2（协议/reasoning）不并入本专项；R3/R5/R8 在本专项中做成本收益评估，排期可复用该台账的验收。
- `docs-local/token-economy-port/harness-cost-roadmap-2026-11-20.md`：P1 已落地；P2/P3/P5 仍是本专项的候选。P5（取消）已有 `steer` 插话底座，剩余是默认值与 "Send now" 路由，证据最强，建议优先。
- `docs-local/startup-perf/`：R5 的首提示 grace 属于启动延迟，归该专题；本专项只评估 `search_tool` 状态事实。
- `.handoff/fork-harness-efficiency-special.md`：本专项的跨会话交接记录。

## 10. 统计账本补充（v1.0.88）

已加：

- `model-usage.jsonl`：`turnId`、`stepIndex`、`stopReason`、`attempts`；可按回合聚合取消前成本、插话后首个请求、截断与重试。
- `cache-breaks.jsonl`：`previousPromptTokens`、`promptDelta`、`gapMs`、`turnId`；`reason` 新增 `new_turn_cold`、`idle_expiry`，`unknown` 只留回合内无法解释的断崖。
- `shell.interjection.queued/drained/fallback`：回合号、来源、字符数、投递 safe point（`tool_batch` / `loop_top` / `turn_end`）；`shell.cancel.processing` 补 `turn_id`。
- `shell.turn.summary`：每回合一行，含 `outcome` / `cancellationCategory` / `durationMs` / `toolCalls` / 输入、输出、缓存、推理 token / `modelCalls` / `failedModelCalls` / `costUsdTicks` / `usageIncomplete`。
- `shell.tool.exec_done`：补 `turnId`、`toolId`、`argsBytes`、`resultBytes`；原有 `elapsedMs`、`success`、`outcome` 直接进同一行。
- `shell.compaction.completed`：`trigger` / `tokensBefore` / `tokensAfter` / `freedTokens` / `summaryChars` / 两遍与重试计数。
- `shell.session.config`：会话启动时记录 `followUpBehavior`、`replayDiet`、`idleWaitCompact`、`idleMicrocompact`、模型与是否子代理，供 A/B 自动分组。

余下（下一批）：

| 项 | 字段/事件 | 评估目标 |
|---|---|---|
| 子代理/任务 | `taskId` / `parentTurnId` / `role` / `polls` / `wakeups` | B1 轮询空转、B2 角色选模 |
| 请求组成 | `skills` / `tools` / `system` / `history` 估算 | R8 技能名单、MCP 工具声明 |
| 失败调用 | `errorClass` / `httpStatus` / `retryIndex` | Z1/Z2、429/5xx 成本 |
| 读取账本 | `path` / `contentHash` / `tokens` / `afterCompactionSeq` | R3 压缩后重复 Read |

## 11. 证据与复核入口

只读代码指针：

```bash
rg -n "apply_in_history_placement|InHistoryWireState|system_prompt_update" crates/codegen/xai-chat-state/src/actor
rg -n "dedup_key|announced_names|format_compaction_skill_listing" crates/codegen/xai-grok-tools/src/types/skill_discovery_tracker crates/codegen/xai-grok-tools/src/implementations/skills
rg -n "tool_definitions_builtins_only|deferred_builtin|search_tool" crates/codegen/xai-grok-shell/src/session/acp_session_impl crates/codegen/xai-grok-shell/src/session/tool_index.rs
rg -n "MCP_STARTUP_GRACE|DELIVERY_TOOLS_DEFAULT_PREFIX_WAIT|wait_for_mcp_startup_grace" crates/codegen/xai-grok-shell/src/session/acp_session_impl
rg -n "should_auto_compact|lossy_input_budget|fitted_input_budget|max_output_tokens" crates/codegen/xai-grok-shell/src/session/compaction.rs crates/codegen/xai-chat-state/src/actor/request_builder.rs
rg -n "send_now|CancelKind::Replace|send_now_cancel" crates/codegen/xai-grok-shell/src/session
rg -n "run_in_background|SubagentProgress|PROGRESS_PUBLISH_INTERVAL" crates/codegen/xai-grok-tools/src/implementations/grok_build/task crates/codegen/xai-grok-shell/src/agent/subagent
```

数据复核：

```bash
wc -l ~/.grok/cache/model-usage.jsonl ~/.grok/cache/cache-breaks.jsonl
rg -c "shell.idle_microcompact.fired|shell.idle_microcompact.skipped|shell.replay_diet|session.cache_break" ~/.grok/logs/unified.jsonl
```

## 12. 2026-12-10 账本复盘与排期调整

**样本**：v1.0.88 三个已结束会话（OpenSandbox、higress×2），20 个有调用的回合、304 次模型调用、28.54M 输入、97.04% 命中、270k 输出、423 次工具执行。美元按 `$0.15/$0.03/$0.60` 口径估算为 $1.12；按 DeepSeek 价目表 `$0.003/M` 缓存读重算为 $0.37。账本 `cost_usd_ticks` 全为 null。

**结论**：

- **H1 收口**：7 次取消 / 21 回合，取消毛成本 $0.259（23.1%；DeepSeek 口径 29.4%）。7/7 都走 queue-row `Send now`，`send_now_cancels_running_turn` 不读 steer。已改为：Steer 下 queue-row Send now 走 mid-turn interjection；Queue 模式保留 cancel-and-run-next；Ctrl+C 仍是取消。
  - 这 7 行在点击前已排队 47–739s，安全点没有自动提升；owner 匹配或 auto-wake 门控需单独观察，H1 只收口点击路径。
  - 发版后看 `shell.prompt.send_now_decision` 的 `steer_interjection=true` / `cancels_turn=false` 占比，以及取消毛成本是否下降。
- **P2 暂缓**：本样本缓存命中 97.04%，缓存读占支出 74%。mid-turn 裁剪会重写前缀，未命中与缓存读是 5 倍价差（$0.15 vs $0.03/M），一次重写会吃掉多轮节省；等 >150k 且 >30 calls 的回合更多，或有 cache-neutral 裁剪点，再评估。
- **P3 改走 code mode**：不再单独做 `batch_tools` 元工具。参考 `@opencode/codemode` 与 psychoscript：工具作为 host functions 暴露给受限解释器，一个程序内完成多步调用并只返回压缩结果；限制 `maxToolCalls` / `timeoutMs` / `maxOutputBytes`，支持 suspend/resume。先做只读/MCP 工具的有界原型；terminal 继续走现有工具。
  - 运行时边界：程序只看见 host 提供的工具与扩展；无 ambient filesystem/network/process；每次 host 调用走现有权限/审批/取消，`before` hook 可拒绝。
  - 返回契约：`value`（JSON-safe）+ `toolCalls` 轨迹 + `logs` + `truncated`；程序内失败返回诊断，不把中间大结果回灌主上下文。
  - 集成选择：psychoscript 的 npm 已到 0.16.1，但 crates.io Rust crate 仅 0.7.0；直接嵌入需 vendor 或等 crate 对齐，走 npm 则要 sidecar，代价是多一个运行时与进程边界。先做 30s / 50 calls / 32KB 上限的 read-only spike。
  - **2026-12-11 增补**：pi codemode 可当行为契约（单 `codemode` 工具、工具作为 host functions、`value + calls + output`、`error.kind`、`timeout_ms`/`memoryLimitBytes`/中断预算、确定性 `start()/deliver()` 恢复、`renderDeclarations` 生成声明）。运行时候选不再限定 psychoscript：Monty（Rust Python 1.7.0，快照/限额/host functions 原生）、psychoscript（npm 0.16.1 / Rust crate 0.7.0）、QuickJS（rquickjs 0.15.0）、RustPython 0.6.0、Boa 0.22.0。建议先做 Monty 只读/MCP spike；详见 `docs-local/codemode-port/pi-and-runtime-2026-12-11.md`。
- **观测缺口**：取消回合不落 `shell.turn.summary`（7/7 缺失，`cancellation_category` 全 null）；`cost_usd_ticks` 14/14 null。H1 验收继续用账本 `turnId` join 取消事件，或补这两处。

**参考**：

- <https://github.com/anomalyco/opencode/tree/main/packages/codemode>
- <https://github.com/anomalyco/psychoscript>
- pi codemode：<https://github.com/earendil-works/pi/blob/d57c2d2/packages/codemode/README.md>
- Monty（Rust Python 沙箱）：<https://github.com/pydantic/monty>
- 本仓 `docs-local/codemode-port/pi-and-runtime-2026-12-11.md`：pi 设计、运行时对比、ABI 与 spike 计划。
- 本仓 `docs-local/token-economy-port/harness-cost-roadmap-2026-11-20.md` §P3/P4 已同步调整。

## 13. 变更记录

- 2026-12-09：立项评估完成。基于 v1.0.87 的 7 天账本/日志，完成机制对照、成本归因、候选清单与测量计划。
- 2026-12-09：v1.0.88 账本字段落地（回合/步骤/插话/断崖归因/回合汇总/工具字节/压缩完成/会话配置），其余见 §10。
- 2026-12-10：新账本复盘；H1 改为 queue-row Send now→steer 并进入发版，P2 因缓存命中暂缓，P3 转 code mode（opencode codemode / psychoscript 参考）。
- 2026-12-11：P3 补充 pi codemode 契约与运行时候选（Monty / psychoscript / QuickJS / RustPython / Boa）；新增 `docs-local/codemode-port/pi-and-runtime-2026-12-11.md`，建议先做 Monty 只读/MCP spike。
- 2026-12-27：账本复核（7/14/30d `cache-breaks` + `model-usage`）：未命中结构转向压缩请求本身（7d compaction 1.04M，占 9.3%），two-pass 最终 pass 8/9 次命中仅 16–19%；新增 §14，后续顺位调整为压缩缓存对齐优先。

## 14. 2026-12-27 账本复核：压缩缓存对齐成为第一缓存优化项

> 全文数据、口径与代码锚点：`docs-local/cache-strategy-port/ledger-cache-breaks-2026-12-27.md`。

**样本**：`cache-breaks.jsonl` 237 行（7d 35 / 14d 92 / 30d 176 次断崖）、
`model-usage.jsonl` 7d 2,849 行、`unified.jsonl` 最近 4h16m、2 个运行中 TUI。
配置 `relay/deepseek-flash`（400k 窗口、72% auto-compact、append、pruning 关、
`replay_diet=false`）。

**结论**：

- **压缩请求是第一大可归因缺失**：7d `purpose=compaction` 未命中 1.04M（9.3%），
  其中 17 次低命中最终 pass 占 0.99M（均值 58.2k、命中 14.1%）；压缩后主请求
  `history_rewrite` 0.27M；合计 1.31M（11.7%）。最近 4h 9 次 auto-compact 中
  8 次 two-pass 最终 pass 命中 16–19%（未命中 51.6k–61.5k/次），唯一单 pass
  命中 99.0%（未命中 2.8k）；根因是 `build_two_pass_pass2_history` 只保留
  System + NOTE₁ + tail（`two_pass.rs:234-255`），前缀在约 11.5k 断开。
  9 次最终 pass 未命中合计 465,360，占同窗口主推理未命中（2,758,321）的 16.9%。
- **`unknown` 真断崖（7d 11 次 1.18M）呈短间隔跨会话簇发**（gap 中位 15.5s），
  指向 provider/relay 侧缓存未命中；另有 7d 3 次 / 30d 9 次稀释误报和 1 条
  `prompt_tokens=0` 异常行。
- **排期调整（数据依据见 ledger 文档 §5）**：
  1. 压缩请求缓存对齐：能单 pass 则单 pass + 尾部指令，否则让 pass2 复用主请求前缀；
  2. 账本归因加固：过滤退化行、拆分稀释/真断崖、记录前缀指纹与压缩来源；
  3. provider/relay miss 定位：同 prompt 短间隔对照 + 请求头，定位前不做客户端重试；
  4. sidecar 串行化（`title` 7d 0.12M / 1.1%，排后）。
- §12 的 P2（追加式裁剪）继续暂缓：pruning 已关闭，主回合命中 97.7%；item 8
  （前缀冻结/工具清单稳定）维持条件项，先等 P2 前缀指纹审计。
