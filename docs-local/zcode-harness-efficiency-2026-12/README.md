# ZCode harness 成本与效率设计（v4.0–v4.2，2026-12）

> 状态：**调研入库，未开工**（2026-12-09）。
> 对象：`zai-org/ZCode`，基准 `82a618d4`（v4.2.0，2026-12-07）；上一档 `a4b44451`（v4.0.0，2026-11-23）。
> 方法：读上游设计文档与 v4.0→v4.2 diff；未运行 ZCode，未复跑基准，未做本仓 A/B。文中效果均为设计目标或上游单测描述，不能直接外推到本仓 workload。
> 部分条目（MCP 动态目录、ToolSearch 状态事实等）仍在上游 e2e 的 manual-review/pending 阶段；本文按设计文档记录，不能视为已线上验证。
>
> 相关文档：
> [`zcode-v4-port`](../zcode-v4-port/README.md)（v4.0 移植增补与拍板清单）、
> [`agent-cli-tracking/notes/zcode.md`](../agent-cli-tracking/notes/zcode.md)（v3.17 源码笔记）、
> [`minimax-harness-efficiency-2026-12`](../minimax-harness-efficiency-2026-12/README.md)（同系列 MiniMax Code 专题）。

## 0. 结论先行

- **ZCode 最近两版的主线是“把可变上下文移出前缀”**：system 块按会话冻结；skill 列表首轮全量、之后只追加新增或变化的行；MCP 工具目录按 step 固定快照，变化用历史公告表达；语言、token 预算等会变的字段改为附件。目标是让请求前缀尽量字节稳定。
- **压缩侧从“百分比水位”转向“按输出预留算输入窗口”**：`outputReserve = min(模型输出上限, max(21K, 8% × 窗口))`，自动压缩阈值 `窗口 − reserve − 13K`；摘要输出上限等于 reserve，避免 1M 窗口下摘要被 20K 截断。
- **工具侧用“固定快照 + 按需实时搜索”降低首请求等待**：普通 step 不等待 pending MCP；ToolSearch 在执行时读实时目录，相关 server 仍 pending 时最多等 5 秒；工具目录带 `pending / needs-auth / failed` 事实，失败或未授权不再表现为“工具不存在”。
- **子代理侧把“等待”变成通知**：后台子代理默认开启；自己的后台工作未结束时进入 `parked`，给主会话发中间通知，工作结束后自动续跑；主代理和子代理不再注册 `TaskOutput`，靠完成通知唤醒，避免轮询请求。
- **与本仓的关系**：本仓已有后台默认、技能增量公告、`search_tool`/`use_tool`、冷窗口 microcompaction、压缩账本；ZCode 值得补的是 **system 前缀审计、技能指纹与压缩补缺、MCP 状态事实与 5 秒等待、输出 reserve/preflight cap、read-state 哈希、output-limit 续写、压缩后文件回补、子代理 parked**。这些都需要先量前缀变化频率，再决定落点。

## 1. 版本窗口与变更地图

仓库提交是“sync source”快照，按版本同步；下表来自版本提交、设计文档 diff 与根 `package.json`。

| 版本 | 日期 | 与成本/效率相关的增量 |
| --- | --- | --- |
| v3.18.2 | 2026-11-13 | 对照基线；已有双层压缩、microcompact、system-reminder 三轴建模、skills 文件监听 |
| **v4.0.0** | 2026-11-23 | Prompt Snapshot；Skill 实时目录与增量列表；MCP 动态目录、异步连接、工具目录缓存、`WaitForMcpServers`；ToolSearch 的 `pending/needs-auth/failed` 事实与 5 秒等待；MCP 结果去重（content vs structuredContent）；read-state 只存正文哈希；microcompact / 压缩后文件回补 / task_status；output-limit 续写；subagent 默认后台；Bash 前台长 sleep 拦截 |
| **v4.2.0** | 2026-12-07 | 子代理 `parked`（等待自己的后台工作）与中间通知；`TaskOutput` 只留给 workflow actor；Bash 反轮询文案、同步子代理后台命令清理；Skill 扫描失败分级、超长描述截断；文件变更 checkpoint；`node_repl` 裸引用提醒 |

官方版本元数据：根 `package.json` 为 `4.2.0`，CLI 工作区为 `0.18.4`；v4.0 的 CLI 工作区为 `0.18.0`。

## 2. 前缀稳定：把“会变的东西”移出 system

### 2.1 Prompt Snapshot

**做什么。** 会话第一次主循环请求时，把实际发送的 leading system messages 存进 `session_entry`（`runtime/prompt_snapshot`）；之后同一 provider + model id 的请求直接复用这份 system 块，不再按当前代码重新渲染。作用域是主会话；子代理和 workflow actor 不使用快照。

**什么时候重置。**

- 成功压缩（手动、自动、reactive）后清空快照并写 tombstone；下一次主循环请求重新记录。跳过的压缩和 microcompact 保留快照。
- 会话模型切换（guide 输入、off-peak takeover）后，下一次请求为新模型记录新快照。
- fork 复制父会话当前快照；rewind 不改快照。
- 快照只在 provider id + model id 匹配时使用，reasoning level 不参与比较。

**工具列表不冻结。** 每次请求仍按当前 registry 准备工具列表；MCP server 可能在首请求之后才连上，工具列表无法固定。缓存前缀按 `tools → system → messages` 匹配，所以工具列表一变，从 tools 起的整段前缀都可能失效。ZCode 接受这个事实，用异步 MCP、工具目录缓存、ToolSearch 和工具变更公告降低影响。

**后加的系统段。** 新版本新增的 system 段（例如 token budget、finishing work、memory notes）只在该会话下一次成功压缩或模型切换后进入；在此之前，新版本追加到历史的 reminder 不改变已发送前缀。total-tokens 提醒开关也遵循同一规则：快照里记了 budget line 就继续保留，没记就继续没有，直到下一次压缩或模型切换。没有快照的会话是例外：下一次请求直接记录当前 system。

**为什么有效。** system 是工具之后的第一段；日期、cwd、git 状态、语言、token 预算每轮变化会让整段前缀从第一个差异字节起失效。把这些字段移出 system，或冻结 system，能消掉最常见的缓存断崖。

**边界。** 它只冻结 system，不冻结 tools；会话中途连接/断开 MCP、安装插件仍可能造成缓存未命中。要判断收益，先量本仓会话里 system 和 tools 的实际变化次数。

### 2.2 Skill 列表：首轮全量，之后只追加增量

**做什么。** 进程级 skill 目录跟随文件系统变化：root 或提交点事件经 300ms 尾部去抖后全量重读，采纳为新快照；每个普通 model step 只读内存，不扫目录、不读 `SKILL.md`。模型可见列表的来源仍是 `skills_listing`：

- 每个 skill 一行，描述截断到 250 字符，`when_to_use` 追加到描述预算里。
- 每一行算一个指纹（整行文本的短 sha256，按完整格式计算，不受预算降级影响）。
- 从有效历史回放 `skillsListingDelta.fingerprints`，得到已发集合；当前目录里指纹不在集合中的行进入本次公告。
- 新增或内容变化（描述、`when_to_use`、别名、路径、限定名）追加一行；没有新行时不追加。
- 删除的 skill 不发通知；模型调用时 `Skill` 返回 `Unknown skill: <name>`。删除后用相同内容恢复，不重发。
- 冷恢复、fork、rewind 从有效分支恢复 metadata，不按当前目录原位改写已恢复的列表，因此不会损失一次 prompt cache。
- compact 用同一收集器：保留段为空时补完整列表，部分保留时只补缺失的行；旧版本冷恢复会把每条列表改写成完整列表，只增加 token，不读取失败。

**为什么有效。** 列表只追加、不改写，已发前缀保持字节稳定；新增 skill 的边际成本是一行文本，整份列表只在首轮或压缩后补缺时出现。删除不公告，避免把“删除”变成前缀变化；模型真正调用时再报错，错误信息明确。

**边界。** 删除后的列表仍包含旧行，直到下一次全量重读；这是用少量陈旧 token 换前缀稳定。subagent 的列表在启动时从实时快照取一次，运行期间不变；运行期间新增的 skill 不在列表里，但按名可以加载。

### 2.3 可变上下文改为附件

- **回复语言**：语言偏好不在 system prompt 里，作为 `language` 附件注入；只在变化时追加，压缩后重述。语言切换不会改写 system。
- **total-tokens 提醒**：默认关闭；开启时用固定预算和倒计时附件，不把变化值写进 system。ZCode v4 默认关闭，旧会话的快照行为由 Prompt Snapshot 固定。
- **Finishing work / Memory notes**：作为 system prompt 的稳定段；新段只在压缩或模型切换后进入。前者要求模型穿过普通障碍继续工作、只在真正被阻塞时提问；后者把持久偏好、约束和背景写入记忆，减少用户重复解释。
- **环境公告**：Desktop 形态、Gen UI 可视化目录等每进程/每会话可能变化的值放在环境公告，不放进 system。

**共同规则。** 会变的字段放历史或附件；不变的放 system；历史里写过的内容不回头改；精度够用即可。这套规则和 MiniMax 的“时间戳放用户消息、不放 system”是同一原则。

## 3. 工具目录与 MCP：固定快照 + 按需实时

### 3.1 异步 MCP 与工具目录缓存

- **普通 step 固定快照**：每个 step 开始时取一份工具目录快照；pending 的 MCP 不阻塞首请求，也不在 step 中途把新工具塞进同一份列表。重试和续写看到同一份列表。
- **ToolSearch 读实时目录**：执行时读最新的作用域目录；关键词命中立即返回，包括 pending 中保留的工具。无匹配或 `select` 缺失项先刷新；相关 server 仍 pending 时最多等 5 秒再搜索；明确目标不等待无关 server。等待复用连接任务，不发起连接或授权。
- **ToolSearch 关闭时的 `WaitForMcpServers`**：本 step 有 pending，或本会话主 agent 已发送过它时加入工具列表并锁存；没有 pending 后不再出现。它只读、不可并发、无需审批、无副作用；目标是按配置名或模型可见名匹配，不传时取全部 pending，没有 pending 时取全部 failed。
- **状态事实**：`pending / needs-auth / failed` 三类事实进入公告；ToolSearch 无匹配时只附 pending 与 failed；名称超过 30 个时截断为 `…and N more`。状态变化也产生公告，同状态去重。
- **目录缓存**：协议入口（App 经 ZCode Protocol 启动的 CLI）在 MCP 功能开启时创建共享连接池，默认开启 stdio 进程内缓存；容量 32 条、TTL 30 分钟、单条 2 MiB、总量 16 MiB；只补当前有效 pending 连接尚未知的目录，无连接记录、租约释放、最终失败和有效空列表不回退到缓存；远程不使用本地目录缓存；缓存不持有 client，不作为执行和权限事实。TUI 和 headless 不使用这份缓存。

**成本/效率含义。** 首请求不必等全部 MCP 连上；模型可以先开始工作。ToolSearch 只在需要时等 5 秒，避免“为了一个工具等全部 server”。目录缓存主要省启动延迟和重复握手，不直接省 token。

### 3.2 ToolSearch 的四种模式

| 模式 | 行为 | 适用 |
| --- | --- | --- |
| `off` | 不注册 ToolSearch / DeferredToolCall；工具全量内联；移除引用块，保留 call/result 配对 | 工具少、前缀稳定优先 |
| `auto` | 按工具数量/窗口选择 native 或 local | 默认 |
| `native` | 常驻工具与已发现 deferred 工具发完整 schema，仅后者 `deferLoading`；其他工具只公告名称；目录变化才追加增删公告 | 协议支持 deferred loading |
| `local` | 未加载工具通过 `DeferredToolCall` 调用；加载反馈在 `tool_result` 内，不派生结果外文本 | 协议不支持原生 deferred |

关键行为：

- 同一 step 的列表固定；重试和续写看同一份列表。
- 目录变化只追加增删公告，不改写已发前缀；关闭 ToolSearch 时删除引用块，保留 call/result 配对。
- 延迟工具没有内联 schema 约束；参数校验失败且目标是尚未发现的 deferred 工具时，错误正文追加纠错段落，说明定义尚未进入已发现集合、字符串化参数会导致校验失败，避免模型把“参数不匹配”误判成工具不存在。
- 被移除的工具调用时返回明确“不可用”，不静默消失。

**边界。** ToolSearch 加载新工具会改变后续 step 的 tools 列表，可能造成一次缓存未命中；ZCode 接受这次 miss，用公告把变化限制在目录变化时。真正的零 miss 需要 MiniMax 那种压缩窗口内的工具冻结。

### 3.3 MCP 结果去重

每次 MCP 工具调用只选一种模型可见表示：

```text
有 content → 用 content
无 content → 回退 structuredContent
→ 再走原有结果预算
→ 持久化 modelContent
```

规则适用于所有 server 和工具名；content 里的文本、图片、资源继续投影；错误标志沿原错误路径。旧历史按原格式读取，原始结果继续供其他消费者使用。这样不会把同一份结构化数据在 content 和 structuredContent 里各发一遍，直接省 token。

## 4. 压缩与上下文：先算窗口，再决定压什么

### 4.1 自动压缩的窗口算法

```ts
const outputReserve = Math.min(
  effectiveMaxOutputTokens,
  Math.max(21_000, Math.floor(contextWindow * 0.08)),
);
const inputWindow = Math.max(0, contextWindow - outputReserve);
const compactThreshold = Math.max(0, inputWindow - 13_000);
```

| context / effective output | reserve（= 摘要 max_tokens） | compact threshold |
| --- | ---: | ---: |
| 128K / 64K | 21K | 94K |
| 200K / 128K | 21K | 166K |
| 500K / 128K | 40K | 447K |
| 1M / 128K | 80K | 907K |

窗口不超过 262,500 时，8% 不超过 21K，阈值与旧算法相同；小于 21K 的输出上限原样保留。摘要输出上限直接等于 reserve，不再固定 20K。这样 1M 窗口下摘要不会因为推理和 `<analysis>` 共用 20K 而被 `length` 截断；代价是大窗口模型更早、更频繁地压缩，但每次摘要更短。

摘要成功响应仍以输出上限结束时，记录 `compact.summary.output_limit` warn 日志（finish reason、输出与推理 token、请求上限、正文长度），摘要按原逻辑落库；空正文的 normalized `length` 先按超窗压力处理，不记该 warn；其他空正文的输出上限结束会记 warn，随后按既有逻辑报摘要生成失败。

### 4.2 主请求 Preflight Cap

每个主模型 step（含 tool continuation）发送前，复用 Auto Compact 已有的 token 估算：

- 找一个带有效 `tokens` 的真实 assistant 作为上下文基线；只对它之后的新用户消息做估算。
- 请求的 `max_tokens` 取 `min(基线输出, 上下文窗口 − 估算 usage − 1K)`；估算不超过 cap 时保持基线输出。
- 不新增第二份 `providerUsage` 持久化字段，也不持久化绝对消息下标；preserved assistant 的原始 usage 在运行时和冷启动 projection 的副本上归零，transcript 原始 tokens 不改。
- Compact summary、标题、TCV、workspace/internal 请求不使用 Preflight Cap。

**为什么有效。** 主请求不会因为“按最大输出预算发请求”而超出窗口；减少 provider 拒绝、reactive compact 和失败重试。代价是每条请求的 `max_tokens` 可能比模型上限小，长回复会更早触发 output-limit Continue。

### 4.3 Output-limit Continue

一次成功响应在以下任一条件成立时视为 output-limit：

- normalized `length`，或 raw reason 为 `max_tokens` / `max_output_tokens` / `model_context_window_exceeded`；
- 完整 tool call 的优先级高于 output-limit：本 step 已有完整 tool call 时按 tool call 处理，不续写；判断使用 adapter 组装的全部 tool calls，本地可执行性不参与这个判断。

恢复链：

- 写一条固定文案的 `user` 消息，`metadata.source = "output_token_continuation"`：
  `Output token limit hit. Resume directly — no apology, no recap of what you were doing. Pick up mid-thought if that is where the cut happened. Break remaining work into smaller pieces.`
- 最多 3 次 Continue；第 4 次响应仍命中 output-limit 时不再发第 5 次请求。
- 有真实 text/reasoning 时先作为 partial assistant 提交，再追加 Continue；空 output-limit 在前三次中间态不生成 assistant entry。
- partial assistant 的 usage 全零占位，不能成为 usage anchor，也不进入 live/cold-hydrated provider history。
- Continue 与普通历史一样进入 compact；Compact boundary 和 summary 立即持久化，Continue 进入 post-compact entries，恢复计数不因 Compact 重置。
- 恢复链视为一个原子 Turn：链内模型、语言或 output-style 刷新不改写当前请求的 prefix。

**成本/效率含义。** 一次几乎完成的回复被截断时，续写只多 1–3 次请求；重新生成要重付整段输入和已有输出。代价是请求数增加，需要和“截断后直接放弃”比较。

### 4.4 Microcompact

ZCode 把 microcompact 定义为“请求前的 active-context projection”，它与 full compact 的边界如下：

- **local microcompact**：对旧 tool result 做 provider-visible 内容清理，只保留占位符、原始大小、tool id 和可追踪 artifact/session 引用；不修改原始 transcript、tool part 或 workspace checkpoint。
- **time-based**：长时间 idle 后如果 provider cache 预计过期，主动清理旧 tool result，减少下一次请求重写成本。
- **pressure-based**：活跃上下文超过 microcompact 阈值但还没到 full compact 阈值时，先清理旧 tool result，避免过早生成有损 summary。
- **provider-specific cached microcompact**：只有 adapter 明确声明支持时才用 cache edit/reference 删除服务端缓存中的旧 tool result；它是可选路径，主路径是 local microcompact。

它需要自己的 `microcompact_boundary` 等价事件，不创建 full `CompactBoundary`；resume 后可以按同一 policy 再次投影。旧 tool result 被清空后模型无法复查原始输出，所以只清“旧到可以放弃”的结果，并保留 artifact 引用。

### 4.5 摘要选择与质量

Compaction 从模型输出里选最后一段 `<summary>` 块。若正文只有一行 preamble 却带了工具调用，则拒绝这次摘要并重试；自动重试 3 次。这样避免把“好的，我来总结……”这样的空壳当成摘要落库，也避免未闭合 `<summary>` 原样进入历史。

### 4.6 Read-state 只存正文哈希

`Read`、`Write`、`Edit` 与内联草稿成功后写入 tool part metadata 的 `readFileState` 快照，用 `contentSha256`（按 UTF-16LE 计算，与比较字符串等价）代替 `content` 全文：

- live 记录仍存正文；内存只留哈希是后续一步。
- 冷恢复或同进程 rewind 从新快照重建的记录只有哈希；写前 stale 校验在 mtime 前进时比较 `sha256(当前内容)`，结果与比较正文相同。
- 没有 `contentSha256` 的旧快照不迁移，冷恢复或 rewind 重建后照旧带正文比较；旧版本 CLI 读到新快照会跳过恢复。
- `readFileState` 在协议投影前删除；schema、description、权限、副作用声明、模型可见结果、事件、V4 与 UI 不变。

**效率含义。** 21KB 文件的 edit 快照可以保持在每 tool part 8KiB 以下，避免一个大编辑把历史撑大；冷恢复的 metadata 更小。它主要省存储和恢复带宽，不直接省模型 token。

### 4.7 压缩后补什么

| 附件 | 内容 | 目的 |
| --- | --- | --- |
| 文件正文回补 | 按 `readFileState` 从新到旧重读磁盘，最多 5 个文件、单文件 5k、总计 50k token；跳过被其他写入者改过的文件、plan/instruction 文件、读取被拒的路径；只回补文本 | 压缩后模型不用重新 Read 文件，减少重复读取请求 |
| `task_status` | 运行中的 agent、30 秒内结束的 agent、运行中的后台 bash | 让模型知道还有哪些工作没回来，避免重复派发或提前收尾 |
| Skill 列表补缺 | 以保留段为历史，回放指纹；保留段为空补完整列表，部分保留只补缺失行 | 压缩后技能目录不丢，不重发整份列表 |
| 语言 | 压缩后重述回复语言 | 语言偏好不因压缩丢失 |

这些附件都放在压缩后的历史尾部，不改写已缓存前缀。

## 5. 子代理与后台：等待变通知

### 5.1 默认后台与完成通知

- `AgentRuntimeConfig.subagents.alwaysBackground` 默认开启（2026-11-18）：父会话发出 Agent 调用后立即拿到 `agentId` 继续工作，子代理完成时以 `<task-notification>` 唤醒父会话。workflow child 忽略这个开关，保持前台，因为它的结果只读一次。
- 通知字段固定顺序：`task-id`、`tool-use-id`、`output-file`、`status`、`summary`、`note`、`result`、`usage`。`status` 只有 `completed / failed / killed`；`parked` 是中间通知。
- `<usage>` 含 `subagent_tokens`、`tool_uses`、`duration_ms`，只在 completed 和 parked 中间通知出现；失败通知不带 `<error>`，失败原因走结构化 `originMeta.subagentResult`。
- `completed` 的 `<result>` 是原始报告；`failed` 是本次运行最近一段非空 step 正文；`killed` 不带结果。
- 同一 task-id 可以通知多次：用户发消息恢复、parked 中间通知、最终完成都会用同一个 id。

### 5.2 `parked`：子代理等自己的后台工作

后台启动的子代理一轮结束时，如果它自己还有后台工作（后台 bash、后台子代理等），它不结束，进入 `parked`：

- registry 任务仍是 `running`，加 `parked: true`；`metadata.json` 写 `parked`，开始新一轮时写回 `running`。
- 给主会话发中间通知：`<status>parked</status>`，summary 为 `Agent "<description>" is waiting on its own background work`，带中间 note 和 `<usage>`；不带 `subagentResult`，不算终态。
- 后台工作结束 → 通知进入 child runtime 自己的命令队列 → 队列开始新一轮；主会话 `SendMessage` 也可以把消息作为新的一轮放进队列，并在同一段同步代码里去掉 parked。
- 无进展提醒跳过 parked 任务：它是在等自己的后台工作，无需按卡住处理。开始新一轮时重设进展时间。
- 进程崩溃时，`metadata.json` 停在 `parked` 的 Agent 按被中断处理，子代理列表标 `lost`；对账时 parked 中间通知不算已通知。

**为什么有效。** 父会话不必为了等子代理的后台工作而挂起；子代理也不会在后台工作还活着时提前结束、丢掉结果。等待成本从“父会话轮询”变成“一次中间通知 + 一次完成通知”。

### 5.3 冷恢复与任务表

- 子代理目录登记表里没有本实例记录的任务算遗留；运行中的后台子代理在 CLI 后台任务表里显示 `running`（含 parked），冷恢复后不会错误显示为已结束。
- `SendMessage` 恢复活动的冷路径读取持久化的成功 `resumed_background` 回执；排队、steered、失败和仅开始调用不推进批次。
- 恢复的后台子代理在第一次 parked 之前也能显示运行中，不需要等第一次 parked 事件。

### 5.4 不再给主代理/子代理 `TaskOutput`

2026-11-20 起，`TaskOutput` 只出现在 workflow actor 的目录里；主代理和子代理不注册：

- 主代理和后台子代理等后台工作的方式是结束本轮、等完成通知唤醒（子代理进入 parked）。
- Bash 的 `run_in_background` 描述加一句 `You will be notified when it exits — do not poll.`；子代理的 skill 同步更新。
- 只有 workflow actor 可以用 `TaskOutput(block=false)` 读运行中 local_agent 的 `activity`；parked 时带 `<parked>true</parked>`。

**成本含义。** 删掉轮询工具，模型没有“每 30 秒查一次”的入口；每次轮询都是一次带完整上下文的请求，通知则是一条追加在历史尾部的消息。

### 5.5 Bash 后台语义

- 前台默认等待预算 120 秒，最大 600 秒；eligible 命令到达预算后提交为后台任务，首 token 是 `sleep` 的命令返回结构化 `timed_out`（模型看到 `Exit code 143` 与超时行）。
- 前台顶层 `sleep N`（N ≥ 25 秒）在 hook 与权限前被 `validateInput` 拒绝；等条件用后台 until 循环，等已启动的命令用 `run_in_background`，两者结束都会通知。
- 显式 `run_in_background` 在进程启动成功后立即提交后台，清除前台 deadline，解绑 parent turn abort；后台任务不继承前台预算。
- 同步启动的子代理，其后台命令在最终回复时随 child runtime 关闭而终止，文案明确“结束后不会再有通知”；后台启动或 SendMessage 恢复的子代理，后台命令未结束时进入 parked，结束后开始新一轮。
- 后台 bash 最长 1 小时（子代理场景）；普通前台大输出保留完整文件，默认读头部 30,000 bytes（最大 150,000），返回完整路径；不再有 64 MiB artifact 截断。

## 6. 行为与注意力：少打断、少轮询、少重复解释

| 设计 | 行为 | 成本/注意力含义 |
| --- | --- | --- |
| silent-turn 提醒 | 60 秒时间窗，无每段上限；可见文本、AskUserQuestion、ExitPlanMode、新用户轮次结束当前段 | 避免“每 N 步催一次”的提醒刷屏；只在真正沉默时提醒 |
| Finishing work | 穿过普通障碍继续工作，只有真正被阻塞才问用户 | 减少提前收尾和用户重复“继续” |
| Memory notes | 持久偏好、约束、背景写入记忆；不存密钥；少量高价值条目 | 减少跨会话重复解释；记忆只作提示，强制执行交给 hook |
| total-tokens 提醒 | 默认关闭；开启时固定预算 + 倒计时附件 | 避免把变化值写进 system；也避免模型把预算当硬约束 |
| 回复语言 | 附件，仅变化时追加，压缩后重述 | 语言切换不改写 system |
| 文件变更 checkpoint | 每轮文件修改事实、Changes 摘要、失败隔离、整批结算 | 冷恢复和交接时不用重扫工作区；属于恢复/交接效率项，token 收益需要单独量 |

## 7. 与本仓对照

| ZCode 机制 | 本仓现状 | 判断/下一步 |
| --- | --- | --- |
| Prompt Snapshot（system 按会话冻结，压缩/换模型重置） | 已有 in-history system prompt snapshot（`xai-grok-sampling-types/src/conversation.rs` 的 `InHistoryUpdate`）与顶层 resume 保留旧 head；`agent-cli-refresh` 记录“主要缓存收益已覆盖” | 先审计：本仓 system 在会话中途是否仍因日期、cwd、git、语言、token 预算变化而改写；若会，按 ZCode 规则移到用户消息/附件 |
| Skill 列表增量 + 指纹 + 压缩补缺 | 已有 `SkillManager` 的 `announced_names` 去重、持久化、压缩重置；`skill_listing_budget_chars` 控制预算 | 对照 ZCode：整行指纹、删除不公告、compact 部分补缺、冷恢复回放指纹；先量当前重复公告和压缩后重发成本 |
| MCP 工具目录固定 step 快照 + ToolSearch 实时搜索 + 5 秒等待 | 已有 `search_tool`/`use_tool`（BM25）、deferred builtin、failed/needs-auth 公告、执行期握手等待；`mcp_snapshot.rs` 首提示仍等最多 2 秒 | 补 `search_tool` 的 per-server `pending/needs-auth/failed` 事实与“无匹配等 5 秒”；量首 token 延迟、首次有效调用、调用错误率 |
| MCP 结果 content / structuredContent 二选一 | 未检索到等价的“只选一种表示”规则 | 审计 MCP 结果投影；若两者都进模型，按 ZCode 规则去重并放在结果预算之前 |
| Auto Compact reserve 公式 + Preflight Cap | 已有按百分比阈值的 auto compact、压缩账本；未检索到按真实 usage 的 preflight cap | 评估 `reserve = min(maxOutput, max(21K, 8% window))` 与 `threshold = window − reserve − 13K`；先量 1M/500K 窗口的摘要截断和 reactive compact |
| Microcompact | 已有冷窗口确定性 microcompaction、旧 tool result hard-clear、`compress-fast` | 对照 ZCode：请求时投影、`microcompact_boundary`、time-based 与 pressure-based 分界；避免把 microcompact 写成 full compact |
| Read-state 只存 `contentSha256` | 未检索到；本地 `agentic-loop-token-cost-2026-11` 已记录“本仓没有对应机制” | P2：在 read ledger 上加快照哈希，保留旧快照正文兼容；量冷恢复 metadata 大小与 stale 校验 |
| Output-limit Continue（最多 3 次） | 已有 `Length` 终态与截断提示；未检索到 3 次 Continue 恢复链 | 评估：先量 output-limit 发生率与截断损失；若高，按 ZCode 的文案、partial 持久化、冷恢复回放实现 |
| 压缩后文件正文回补 | 未实现；`zcode-v4-port` R3 已立项待拍板 | 按 5 文件/5k/50k 规则做，跳过被改文件、plan/instruction、读拒绝路径；验收看压缩后重复 Read 次数 |
| 子代理默认后台 + 通知 | 已有后台默认（`run_in_background` 默认 true）、后台任务协调器、完成通知 | 对照 parked：本仓的 `parked` 是“并发队列等待”，与 ZCode“等自己的后台工作”不同名同义；若要补，先定义 parked 状态和中间通知契约 |
| Bash 反轮询 + 长 sleep 拦截 | 已有 `auto_background_on_timeout`，启用时前台预算默认 15 秒；未检索到 25 秒 sleep 拦截 | 先做 15s vs 45–60s 的 A/B，看自动转后台率、轮询调用、通知数；sleep 拦截可作为小件 |
| silent-turn 60 秒窗口 | 机制不同；本地 `zcode-v4-port` 已定为 P3 | 只在观察到提醒刷屏或注意力成本时再做 |

**已有、无需重复立项的项**（来自 `zcode-v4-port` 的核实）：skills 文件监听与增量公告、MCP failed/needs-auth 公告、压缩后运行中任务/子代理状态、subagent 崩溃对账、MCP 配置热重载、MCP 执行期握手等待、output-limit 续写提醒持久化、Prompt Snapshot 的主要缓存收益、配置深合并。

## 8. 与 MiniMax Code 的对照

| 维度 | MiniMax Code | ZCode |
| --- | --- | --- |
| 前缀冻结 | 在压缩窗口内冻结工具声明与技能目录；窗口中途变更走尾部通知 | 按会话冻结 system；tools 保持可变，靠 ToolSearch、目录缓存和变更公告降低影响 |
| 技能目录 | 所有启用技能列名称，描述按 30 天衰减频率填入 `min(2% × window, 5K)` 预算；窗口内冻结 | 实时目录；首轮全量，之后按整行指纹追加新增/变化；删除不公告；compact 补缺 |
| 工具发现 | Tool Search（BM25）+ ≤2K 目录 + 27.5K schema/64 tool 阈值 + 延迟 MCP；PTC `run_code` | ToolSearch off/auto/native/local；step 固定快照；实时搜索最多等 5 秒；pending/needs-auth/failed 事实；MCP 目录缓存 |
| 压缩 | 软阈值 0.6 Lmax 异步摘要 + 按需检索；BEAM 报告主请求成本 0.74× | reserve 公式 + preflight cap；microcompact；摘要选择；read-state 哈希；output-limit 续写；压缩后文件回补/task_status/skills 补缺 |
| 子代理 | Bunny 协调器；worker 约 90% token；选择性打断；模型配对 | 默认后台；完成通知带 usage；`parked` 等自己的后台工作；SendMessage 恢复；主/子代理无 `TaskOutput` |
| 后台 bash | 前台最多等 60 秒，之后转后台；完成通知，不轮询 | 前台默认 120 秒、最大 600 秒；到预算自动转后台；长 sleep 拦截；明确“不要轮询” |
| 输出处理 | 报告未展开 preflight cap / output-limit continue | reserve 与 summary 上限一致；preflight cap；3 次 Continue |
| 程序化工具调用 | PTC / `run_code`（QuickJS WASM） | 未检索到与 PTC 等价的 `run_code` 工具编排；另有 dynamic-workflow（TS 工作流脚本）与 `node_repl` JS 沙箱 |

**共同点。** 两者都在做“前缀稳定 + 工具按需加载 + 压缩后按需检索 + 子代理异步化”。差异在缓存策略：MiniMax 用“窗口冻结”把工具和技能也冻住；ZCode 只冻 system，承认 tools 会变，用 step 快照和公告把变化局部化。

## 9. 建议的评估顺序

1. **先量前缀变化。** 用请求 dump 对比同一会话内 system、tools、skills listing 的字节；统计缓存未命中次数与原因（system 改写、MCP 连接、skill 新增、压缩）。这一步零代码，决定后面值不值得做。
2. **低风险缓存项。** 审计 system 里的日期/cwd/git/语言/token 预算；能移附件就移。对照 skill 公告的指纹与压缩补缺，先量重复公告和压缩后重发成本。
3. **ToolSearch 状态事实与 5 秒等待。** 给 `search_tool` 补 per-server `pending/needs-auth/failed`；无匹配时只等相关 server 最多 5 秒；量首 token 延迟、首次有效调用、调用错误率。
4. **压缩算法。** 评估 reserve 公式与 preflight cap；先量 1M/500K 窗口的摘要截断、reactive compact、上下文溢出。read-state 哈希和压缩后文件回补并行评估，前者省存储，后者省重复 Read。
5. **Output-limit Continue。** 先量 output-limit 发生率；若高，按 3 次上限、partial 持久化、冷恢复回放实现，验收看“续写成功节省的 token”与“新增请求数”的比值。
6. **子代理 parked。** 先明确本仓 parked 与并发队列 parked 的命名冲突；定义“子代理等自己的后台工作”的状态、中间通知、恢复入口；量父会话轮询次数与完成通知延迟。
7. **Bash 预算 A/B。** 15s vs 45–60s 前台预算；看自动转后台率、轮询调用、通知数、用户中断体验。长 sleep 拦截可作为独立小件。
8. **最后再动 UX。** always-background、通知文案、`SendMessage` 恢复属于独立交互决策，先把 token/请求收益量出来。

## 10. 开放问题

- **前缀变化频率未知。** 如果本仓会话中途很少改 system/tools/skills，Prompt Snapshot 和技能增量的收益有限；先量再定。
- **5 秒等待的体验权衡。** ToolSearch 等 5 秒能提高工具命中，但会推迟首 token；需要按任务类型统计“等待换来的成功率”。
- **目录缓存只覆盖协议入口。** TUI/headless 不用这份缓存；本仓主要形态是 TUI，收益需要另算。
- **Read-state 哈希省的是存储。** 它不直接省模型 token；价值在冷恢复 metadata 和 stale 校验，不能按 token 收益立项。
- **Output-limit Continue 会增加请求。** 只有截断率高、重生成损失大时才划算；先用账本量。
- **Parked 的状态契约。** 旧客户端把 parked 当 running；中间通知与终态通知用同一 task-id，App 必须按块解析，否则会把中间结果当终态。
- **ZCode 没有公开基准。** 本文的“效果”来自设计文档和单测描述；没有厂商基准分数，也没有独立复现。

## 11. 来源

### 仓库与版本

- 仓库：<https://github.com/zai-org/ZCode>
- v4.2.0 提交：<https://github.com/zai-org/ZCode/commit/82a618d4>
- v4.0.0 提交：<https://github.com/zai-org/ZCode/commit/a4b44451>
- v3.18.2 提交：<https://github.com/zai-org/ZCode/commit/fec97590>

### 设计文档（基准 `82a618d4`）

- `apps/zcode-cli/docs/design/v2/loop/prompt-snapshot.md`：system 快照、工具不冻结、压缩/换模型重置、fork/rewind。
- `apps/zcode-cli/docs/design/v2/loop/meta-user-context.md`：语言附件、total-tokens、环境公告、finishing work、memory notes。
- `apps/zcode-cli/docs/design/v2/loop/system-prompt-contract.md`：system 段契约与压缩后新增规则。
- `docs/skills-live-catalog.md`：实时目录、增量列表、指纹、冷恢复、compact 补缺。
- `docs/mcp-async-tool-catalog-cache.md`：异步 MCP、目录缓存、状态事实、ToolSearch 5 秒等待、`WaitForMcpServers`。
- `apps/zcode-cli/docs/design/v2/tool/19-tool-search.md`：ToolSearch 四种模式、deferred 工具、公告、`TaskOutput` 移除。
- `apps/zcode-cli/docs/design/v2/tool/07-subagent.md`：默认后台、完成通知、parked、SendMessage、冷恢复。
- `apps/zcode-cli/docs/design/v2/tool/04-bash.md`：前台预算、自动转后台、长 sleep 拦截、后台文案、同步/后台子代理差异。
- `apps/zcode-cli/docs/design/v2/compact/README.md`：压缩流水线、microcompact 边界、缓存失效、resume/rewind。
- `apps/zcode-cli/docs/design/v2/compact/plan.md`：压缩策略与后续计划。
- `apps/zcode-cli/docs/design/v2/rewind-compact.md`：read-state 哈希、output-limit Continue、压缩后文件回补、task_status。
- `docs/model-request-output-tokens.md`：reserve 公式、preflight cap、output-limit Continue、compact summary 上限。
- `apps/zcode-cli/docs/design/v2/tool/00-tool-change-chain.md`：MCP 结果去重、read-state 哈希、skill 实时目录、TaskOutput 移除、parked 登记。
- `docs/subagent-session-directory.md`：子代理目录与冷恢复。

### 本地相关

- [`zcode-v4-port/README.md`](../zcode-v4-port/README.md)：v4.0 增补与 R1–R11 拍板清单。
- [`agent-cli-tracking/notes/zcode.md`](../agent-cli-tracking/notes/zcode.md)：v3.17 源码级笔记。
- [`agent-cli-tracking/ADOPTION.md`](../agent-cli-tracking/ADOPTION.md)：移植定级与负面清单。
- [`agentic-loop-token-cost-2026-11/README.md`](../agentic-loop-token-cost-2026-11/README.md)：opencode/zcode/dsh 的成本机制对照。
