# 引入评估：五个 agent CLI 的设计如何落到 grok-build

> 范围定调（2026-09-19）：**不引入内置模型目录/厂商 preset**（维护不起）。只评估三件事：
> ① **协议接口兼容性**（OpenAI 兼容层的方言鲁棒性）；② **token 经济学**（前缀缓存/压缩/上下文成本）；③ **TUI 易用性与便利性**。
> 外部路径均为各仓库相对路径，机制细节见 [notes/](notes/) 分仓库笔记；现状证据来自 2026-09-19 对本仓库的摸底。

## 0. 现状基线（评估前提）

本仓库已完善：三协议流式（ChatCompletions/Responses/Messages，`xai-grok-sampler/src/stream/`）、指数退避+Retry-After 重试（`xai-grok-sampler/src/retry.rs`）、断路器（`crates/common/xai-circuit-breaker`）、循环检测（`doom_loop.rs`/`stream_classify.rs`）、压缩（`crates/common/xai-grok-compaction`，85% 阈值，`xai-compaction-transcript` 段落落盘）、会话持久化/搜索/记忆（`xai-chat-state` JSONL、`xai-session-search` FTS5、`xai-grok-memory` embedding+dream）、ratatui 流式 markdown（`xai-grok-markdown/streaming.rs` checkpoint 增量）。

薄弱点：① reasoning/方言处理偏 xAI 单一后端；② 前缀缓存**只有统计没有请求侧设计**（`sampling-types/types.rs:538` cached_tokens 有，注入/稳定性无）；③ 工具输出压缩仅一期简化版；④ TUI 便利件（队列状态、折叠展开、缓存提示）缺。**以下所有建议都对准这四点，不碰架构。**

---

## 1. 协议接口兼容性（适配性）

### 1.1 reasoning 方言自学习 ⭐ P0 ✅ 已落地（本分支）
- **来源**：kimi-code `packages/kosong/src/providers/reasoning-key.ts`（notes/kimi-code.md §C）——三方言 `reasoning_content`/`reasoning_details`/`reasoning`，入站按优先级扫描，出站**逐端点学习回放**（端点说什么方言就回什么方言），可显式 pin。
- **为什么**：不硬编码厂商映射，天然兼容任意 OpenAI 兼容网关/vLLM 版本漂移——正是"不做 preset 也要兼容性好"的正解。
- **落点**：`xai-grok-sampling-types`（reasoning 字段已有）加方言枚举 + sampler 层按 (endpoint,model) 记忆观察结果。
- **实现**（2026-09-19）：`sampling-types/src/reasoning_dialect.rs`——`ReasoningDialect` 三方言枚举（`wire_key`/`from_wire_key` 可扩展）+ `ReasoningDialectMemory`（按 model 的进程内记忆，宿主为 per-endpoint 的 `SamplingClient`，即 (endpoint, model) 作用域）；`ChatChunkDelta` 增 `reasoning` 入站解析（当前 vLLM 改名后的真实丢失点；`reasoning_details` 数组形态按 kimi 语义跳过）；L2 stream 观察方言，client 在 `conversation_stream`/`conversation` 出站回放（`reasoning_content` → 学到的方言字段）。kimi 的 detect-never-clears / last-write-wins 语义已测试移植。显式 pin 留给 1.4 能力位。

### 1.2 reasoning 回写防 400 + `<think>` 泄漏清洗 ⭐ P0 ✅ 已落地（本分支，清洗为实验开关）
- **来源**：qwen-code `packages/core/src/openaiContentGenerator/converter.ts:817-828`（assistant 消息回写 reasoning 防严格端点 400）、`taggedThinkingParser.ts` 兜底 `<think>` 标签泄漏（有生产事故回放测试）；opencode `provider/transform.ts:303-315` DeepSeek 特判——assistant 必须带 reasoning part，**为空也要补**，interleaved 模型空 reasoning 回传（:329-346）。
- **落点**：`xai-grok-sampler/src/stream/` collect 层 + chat-state 历史回放路径。
- **实现**（2026-09-19）：回写防 400 的核心（Reasoning 折叠进 `reasoning_content`、空文本为 `""` 非 null）上游已具备，本分支补齐方言正确性（见 1.1）。`<think>`/`<thinking>` 泄漏清洗：`sampler/src/thinking_scrub.rs` 流式状态机，**qwen 语义 1:1 移植**（大小写不敏感、binary toggle、跨配对、partial tag 跨 chunk 缓冲、final flush），21 个用例自 qwen 测试套件移植；L2 层清洗使 UI token 与持久化历史同时干净。**【实验特性】`experimental.thinking_tag_scrub`，默认关**——toggle-anywhere 会把正文中字面 `<think>` 吞进推理通道（qwen 生产可接受的取舍，但属可见输出变更）。opencode 的"assistant 必须带空 reasoning part"特判依赖模型能力位，**顺延至 1.4 一并做**（无差别补空字段对严格端点本身就有 400 风险）。

### 1.3 协议边界消息合并 ⭐ P0 ✅ 已落地（本分支）
- **来源**：kimi-code `packages/kosong/src/providers/merge-user-messages.ts`（notes/kimi-code.md B2）——压缩后连续 user 消息在严格 provider 会 400；在协议边界合并连续 user 消息，并保证并行 tool-result 同 turn。
- **为什么**：grok 的 `replace_history` 压缩/回滚路径随时可能产出非法消息序列，这是埋在压缩功能里的雷。
- **落点**：`xai-chat-state` replace_history 出口 + sampler 请求构造入口，双保险。
- **实现**（2026-09-19）：按 kimi 原设计**收敛到协议转换边界单点**（其教训："Keeping the algorithm in one place stops a provider from silently omitting it"；且 chat-state 存储层合并会破坏 `synthetic_reason`/`prompt_index` 等回放依赖的结构标记——原计划的"双保险"改为"边界归一"）：Messages 路径 `merge_consecutive_user_turns`（不对称规则 1:1：tool-result-only 吸收后续、text 不吸收 leading tool-result），ChatCompletions 路径 `merge_consecutive_user_messages`（tool 为独立 role，无需不对称）；两协议合并确定性 ⇒ 前缀字节稳定（有测试锁定）。opencode 的"tool 后必须插 assistant"特判不移植（OpenAI 规范允许 tool→user，属 DeepSeek 专属 quirk）。

### 1.4 thinking 开关按协议编码 + 能力位挂模型条目（用户自填） 🟡 P1
- **来源**：kimi-code `kosong/src/catalog.ts:419-429` thinking off 编码按协议区分；qwen-code ModelSpec 的 `capabilities.reasoning{thinking,toggleOnly,disableField}`（`presets/alibaba-coding-plan.ts:22-35`）。
- **做法**：不做内置目录——用户在配置里写模型条目时允许携带 `protocol/reasoning/context_window` 覆盖字段（参考 kimi `refreshProviderModels.ts` 的自定义 provider 凭据+清单刷新思路），缺省值按协议给安全默认。

### 1.5 流式残缺 tool-call chunk 容错对照 🟡 P1
- **来源**：qwen-code `streamingToolCallParser.ts`（分块 tool-call JSON 残缺 chunk）。
- **做法**：与 `xai-grok-sampler/src/stream/collect.rs` 对照做一轮 gap 分析，缺则补（不重写）。

---

## 2. token 经济学

### 2.1 前缀缓存四件套 ⭐ P0（本报告最高优先级）

**✅ 全部落地（本分支，2026-09-19）**：

1. **字节级前缀一致不变量** ✅ — MiMo-Code `session/llm-request-prefix.ts`（notes/mimo-code.md ②2）——构造收敛为纯函数 + 单测断言。**实现**：三条协议转换（ChatCompletions/Responses/Messages）本就纯函数化，补 `conversation/prefix_invariant_tests.rs`：两次构造 byte-equal（三协议）、跨 turn 消息列表 element-wise 前缀稳定（Messages 剥离滚动的 cache_control 标记）、**mimo fork 前缀不变量移植**（fork 请求保留父前缀至最后一条 user turn，尾部被合并吸收——与合并语义的一致行为有测试锁定）。上游 responses 套件本有 `assert_prefix_stable`，现三协议对齐。
2. **显式断点注入（按协议门控）** ✅ **上游已带**——`Synced from monorepo` 已含 `build_messages_request` 的 `apply_cache_breakpoints`（system 末块 + 消息 tip + 上一 user，注释明确第 4 槽位留给网关自动缓存、5 个即拒）。opencode 设计中的"最后一个 tool 定义"断点**有意不加**：会占掉上游预留的第 4 槽位（`ToolParam` 无 cache_control 字段，保持现状）。auto/手工策略开关留待有网关需求时再做。
3. **断裂检测** ✅ — kimi-code `cache-hint-controller.ts` 的 <95% 环比判定已移植：`xai-chat-state/src/usage.rs` `is_cache_break`（prev≥512 token 才参与判定，阈值/比率常量化）+ `UsageLedger.last_cache_read_by_model`（会话态，不序列化）+ `UsageTotals.cache_break_calls`，经 `PromptUsageModel.cache_break_calls` 上 ACP wire（默认关的 LOCAL 字段，仿 cache_miss_calls）。**闲置过期提醒对话框（4.5）未做**——需 resume/提交入口的 UI 时机，随 P1 做。
4. **cacheReadRatio 上 status line** — 检测数据已就位（cache_break_calls/cache_miss_calls 在账本与 wire 上）；status line 具体展示随 P1 UI 轮做。

### 2.2 压缩升级
- **交接文档式摘要 prompt** ⭐ P0 ✅ 已落地（本分支）：kimi-code `agent/fullCompaction/compaction-instruction.md`（notes/kimi-code.md B5③）——保真最近意图/已运行命令与结果/已决未决/前向计划，跟随会话语言。**实现**（2026-09-19）：`full_replace_summary_prompt.txt` 定向增强——语言跟随 + 命令/结果保真（§4/§8）+ 已决/未决切分（§5）+ handoff-document 定调，全部为纯提示词改动；qwen/kimi 风格差异以最小增量合入，9 段结构与小节名不变（下游测试依赖小节名）。
- **microcompaction** 🟡 P1：qwen-code `services/microcompaction/microcompact.ts`（notes/qwen-code.md B2）——只清老工具结果内容为占位符、不动对话骨架；opencode 同思路（2000 字符+skill 豁免）。落点 `xai-grok-compaction` history 模块，作为 85% 全量压缩之前的轻量档。
- **溢出递进压缩 ≤3 次** 🟡 P2：kimi-code `agent/fullCompaction/strategy.ts:19-27`。

### 2.3 工具输出 spill-to-disk + 指针 ⭐ P0
- **来源**：kimi-code `agent/toolResultTruncation/toolResultTruncationService.ts:46-77`——超限写 spill 文件，消息只留指针+尾部；opencode `tool/truncate.ts:19` 返回 `{truncated, outputPath}` 并在提示里教模型用子代理/Grep 取全文（上下文压力转化为 task 用法）。
- **为什么**：与本仓库 `docs-local/tool-output-compression-plan.md` 已规划的 pull 式 `expand_output(hash)` **完全同构**——外部两个项目独立验证了这条路线，直接按原计划推进即可，一期简化版已有。
- **落点**：`xai-grok-tools` ToolBridge 输出出口 + `xai-compaction-transcript` 落盘。

### 2.4 子代理共享父前缀 🟡 P1
- **来源**：qwen-code `agents/forkedAgent.ts`——带 cacheSafeParams 的 fork 走单轮共享父 prompt（保缓存），否则独立多轮。**落点**：`xai-grok-subagent-resolution` spawn 时标记"共享前缀/独立会话"两种模式。

---

## 3. 稳定性小 trick（协议相关）

| # | trick | 来源（仓库相对路径） | 落点 | 级别 |
|---|---|---|---|---|
| 3.1 | **提交边界重试**：缓冲流事件，出现首个可见 delta 才绑定物理请求；之前失败无痕重试，不重复输出 | minimax `agent-core/src/pi-turn-runner/llm-retry.ts:458-474`（notes/minimax-code.md B1） | sampler stream collect 层加"已 emit"标志 | ⭐ P0 |
| 3.2 | **429 限流 vs 配额型分类**：限流→无限退避；配额型（如 DashScope `Throttling.AllocationQuota`）→有界重试直接失败 | qwen `utils/retry.ts`+`retryPolicy.ts`；kimi `kosong/src/providers/kimi-errors.ts` | `xai-grok-sampler/src/retry.rs:232` 补配额子类 | 🟡 P1 |
| 3.3 | **错误 kind 归一**：16 种 kind（rate_limited/tpm/usage_limit/credits/content_filter/overloaded/empty_response…）+ 对外脱敏 | minimax `shared/src/llm-error-classifier.ts` | 挂到 failed_model_calls 账本 | 🟡 P1 |
| 3.4 | 无限重试开关（长任务挂机场景） | kimi `KIMI_CODE_INFINITE_RETRY` | retry.rs 配置项 | 🟢 P2 |
| 3.5 | stale-compaction-repair：修复历史里失效的压缩标记 | minimax `local-runtime-v2/.../stale-compaction-repair` | chat-state 回放校验 | 🟢 P2 |

---

## 4. TUI 易用性 / 便利性审视

| # | 设计 | 来源 | grok 现状对照 | 级别 |
|---|---|---|---|---|
| 4.1 | **运行中转向 steer()**：消息到达时若 agent 活跃则注入当前 turn 而非排队 | kimi `agent/loop/loop.ts:38,209` `steer/steerIfActive` | `xai-interjection-core` 疑似同域，先对照再定差距 | 🟡 P1 |
| 4.2 | **队列三态面板 + 插队**：queued/paused/failed 可重试/编辑/丢弃；中断时选"插队发送 or 清空队列" | minimax `tui/features/queue/panel.ts` + `paused-send-panel.ts` | `xai-prompt-queue` 有合并规则，缺 UI 态与插队 | 🟡 P1 |
| 4.3 | **工具调用默认折叠 + Ctrl+O 展开**，按工具分渲染器 | kimi `apps/.../messages/tool-call.ts:583,787` | pager 工具卡片对照补 | 🟡 P1 |
| 4.4 | **流式 fence 闭合防闪烁**：流中修剪残缺代码围栏；按渲染行高度整块 commit | kimi `pi-tui/src/components/markdown.ts:252`；qwen `use-llm-stream.ts:1924-1936` splitFencedMarkdown | `xai-grok-markdown/streaming.rs` 已有 checkpoint，对照补 fence 处理 | 🟡 P1 |
| 4.5 | **缓存过期提醒对话框**（token 经济学可感知化，见 2.1-3） | kimi `cache-hint-controller.ts` | 无，随 2.1 一起做 | 🟡 P1 |
| 4.6 | rewind 前 diff 预览面板 | minimax `tui/features/session-mutation/rewind-preview-panel.ts` | `rewind.rs` 有快照，缺预览 UI | 🟢 P2 |
| 4.7 | alt-screen 滚动区全文搜索 | minimax/kimi `alt-screen-search.ts` | pager scrollback 需核对是否已有 | 🟢 P2 |
| 4.8 | paste-burst：无 bracketed paste 的终端里"8 字符+120ms 快打+Enter"降级为换行 | kimi `pi-tui/src/paste-burst.ts` | Windows 老终端有真实场景 | 🟢 P2 |
| 4.9 | 终端主题自动检测 | qwen `detect-terminal-theme.ts` | 已有 embed 颜色适配，可选 | 🟢 P2 |

---

## 5. 不建议引入（负面清单）

- **内置模型目录/厂商 preset**：用户定调，维护不起。兼容性靠 1.1/1.4 的"方言自学习+用户自填覆盖"实现。
- **Agent Teams / 看板多代理**（qwen `agents/team/`）：体量大、单用户 CLI 场景收益低。
- **best-of-N + judge max 模式**（MiMo `session/max-mode.ts`）：成本模型不适配按量付费；机制本身留档备查。
- **Dream/Distill 完整自我改进闭环**（MiMo `session/auto-dream.ts`）：grok memory 已有 dream 机制，不必照搬 SQLite 轨迹库。
- **换渲染栈**（SolidJS/@opentui/Ink）：ratatui 生态已深耕（inline/textarea/markdown/diff 四 crate），不动。

## 6. 落地顺序建议

三批 P0 全部**不动架构、单 crate 落点**，可独立提交：

1. **第一批（防 400 套装，适配性地基）** ✅ 已落地：1.2 reasoning 回写/泄漏清洗（清洗为实验开关默认关）+ 1.3 协议边界消息合并（边界归一单点，见 1.3 实现注记）+ 1.1 方言自学习。
2. **第二批（token 经济学主菜）** ✅ 已落地：2.1-1 前缀不变量测试（含 mimo fork 不变量移植）→ 2.1-2 确认上游已带断点注入（tool 断点有意不加，槽位论证见 2.1-2 注记）→ 2.1-3 断裂检测（检测器+wire 面；闲置过期提醒对话框随 4.5 P1）→ 2.2 交接文档摘要 prompt。
3. **第三批（体感）** ⏳ 未动：3.1 提交边界重试 + 2.3 spill-to-disk（按原 compression-plan 推进）。

P1/P2 按 §3/§4 表内级别随迭代带入；每项引入后在本文勾选并注明落点 PR/commit。

### 6.1 实验特性 vs 正式特性分类（本批引入）

**直接上正式（默认启用，无需开关）**：
- 1.1 方言自学习：入站 `reasoning` 解析是纯增益（此前这些端点的 reasoning 整体丢失）；出站回放仅在端点"说过别的方言"后才生效，默认仍 `reasoning_content`，与 kimi 生产语义一致。
- 1.3 连续 user 合并：只改写本就 400 风险的序列，合并确定性，长端行为等价。
- 2.1-1/2.1-3/2.2：测试、纯检测器、提示词——无用户可见行为风险。
- `cache_break_calls` 等 LOCAL 字段：additive wire 字段，默认 `0`，不参与计费。

**实验特性（`experimental` 配置节，默认全关，按模型开启）**：
- `thinking_tag_scrub`（1.2）：唯一改变可见输出的特性——`<think>` 清洗采用 qwen 的 toggle-anywhere 语义，会把正文字面 `<think>` 吞进推理通道；且 onset 判定在"响应以字面 tag 开头"时误分类。收益（脏输出清洗）与风险（吞正文）都真实存在，交给用户按端点决定。
- 配置形态：`[model.<id>.experimental] thinking_tag_scrub = true`（ModelEntryConfig → ConfigModelOverride → ModelEntry → SamplerConfig → SamplingConfig 全链路 serde 默认关，子代理/模型切换自动继承）。节内可继续加字段，新实验特性不再扩表结构。

---

## 7. 增补评估（2026-10-11：crush / goose / zcode + 边缘仓甄别）

> 背景：父目录 `D:/CODE/ai/` 下三个首批未覆盖的 coding agent（crush / goose / zcode）本轮调研入库，
> 四个边缘仓（DCP 插件 / rpiv-mono / deepseek-harness-codearts / openagents）甄别归档。
> 机制笔记：[notes/crush.md](notes/crush.md) / [notes/goose.md](notes/goose.md) / [notes/zcode.md](notes/zcode.md)。
> 口碑口径（用户拍板）：**opencode 与 MiMo-Code 社区口碑下降**，其设计仅作机制参照、不再作为对齐对象，后续刷新优先级降低。
> 「已有」判定均为本轮 grep/读码实际核实（锚点随条目给出），防止误报。

### 7.1 候选清单（按优先级）

| # | 特性 | 来源 | 现状对照 | 落点 | 级别 |
|---|---|---|---|---|---|
| 7.1.1 | **模型自选压缩工具 + 裁剪策略族**：模型调 `compress` 自选范围；dedup（同工具+同参数只留最近一次输出）、purge-errors（出错工具超 N 轮只删大输入保错误信息）；双阈值 nudge（超上限注入 context-limit、超下限开 reminder，锚点集合防重复） | opencode-dynamic-context-pruning（`lib/strategies/deduplication.ts`、`purge-errors.ts`、`lib/messages/inject/inject.ts`） | fork 已有落点：canonical context edit journal 直记 replace_visible/hide_visible（workflow-pi-port P1 已落地）+ microcompaction P1 待做（§2.2）——DCP 策略族即 microcompaction 的策略层现成参照。注意两点：①其「请求时替换、不动历史」路线与 fork journal 直记路线的取舍（DCP 自曝缓存代价 85% vs 90% hit rate）；②嵌套摘要（新压缩与旧压缩重叠时旧摘要嵌入新摘要） | `xai-grok-compaction` history 模块 + context edit ops | 🟡 P1 |
| 7.1.2 | **egress 外泄检测 inspector**：工具参数出口扫描敏感数据外发（如密钥随 curl/bash 外传）并进审批决策 | goose `src/security/egress_inspector.rs`（统一 ToolInspector 管线 `tool_inspection.rs:11`） | fork 出站脱敏只盖遥测/产品事件面（`xai-grok-secrets/src/sanitizer.rs`）；workspace permission 的 exec_risk 有环境配置扫描但无密钥外发模式库——工具参数出口是真空白 | `xai-grok-tools` ToolBridge 输出侧 + workspace permission 规则库复用 | 🟡 P1 |
| 7.1.3 | **turn-context 回合预算自感知**：每回合注入 `<turn-context>`（时间/cwd/compaction 状态/剩余 turn 预算），模型见预算见底自主收敛 | goose `src/agents/moim.rs:6,37`（≥32k 上下文才启用） | fork `/goal` 有 token_budget + completion classifier，但普通回合无预算自感知；纯 prompt 组装层改动 | prompt 组装层（agent definition / system prompt sections） | 🟡 P1（小件） |
| 7.1.4 | **amend-workflow：主 agent 中途修订运行中的工作流**（description/resolve/retune/source 四面） | zcode `core/src/tool/handlers/amend-workflow*.ts` | fork `xai-workflow` 有 journal 重放/双预算/await_user，运行中脚本无修订通道；amend 可走 await_user 同族 host call（脚本在 await 点收到修订值） | `xai-workflow/src/host.rs` await_user 旁 + 新 host call | 🟡 P1 |
| 7.1.5 | **跨模型评审门（advisor）**：零参工具把**整个当前会话**交给更强 reviewer 模型，返回 plan/correction/stop 结构化裁决 | rpiv-mono `packages/rpiv-advisor/` | fork 子代理按 definition 建新会话收 task prompt，无「全量会话作输入 + 结构化裁决回灌」评审流；BYOK 双钥匙场景价值高（一个账号跑活、强模型把关） | `xai-grok-subagent-resolution`（评审型子代理 + 会话注入模式） | 🟢 P2 |
| 7.1.6 | **跨生态会话历史导入**（Claude 原生会话入库） | zcode `packages/services/src/session/claude-native/` | fork 有外部 agent 会话**元数据**发现（`xai-grok-foreign-sessions`）+ /import-claude 配置面，无会话历史导入 | `xai-grok-foreign-sessions` 扩展 | 🟢 P2 |
| 7.1.7 | **rewind 对照补**：检查点带 diff hunk、策略四态判定（active_chain/file_only/fork_required/unavailable 显式化不可回退态） | zcode `contracts/src/rewind/index.ts` | fork rewind 分支树 undo 已落地（T1/T2a/T3）；picker 面对照补 diff 预览（另见 §4.6 minimax 同款）与不可回退态提示 | `pager/app/dispatch/rewind.rs` | 🟢 P2 |
| 7.1.8 | **权限 alwaysAsk：工具级强制审批不可被模式放行绕过** | zcode `core/src/permission/service.ts` | fork headless denial continue 已有；审批模式与工具级强制审批的优先级语义做一轮对照 | `xai-grok-tools` ToolRequirement 面 | 🟢 P2 |
| 7.1.9 | **Channels：MCP server 反向推送触发 agent 回合** | crush `internal/backend/channels.go:25-45`（`--channels` opt-in，push 永不丢弃） | fork MCP 仅为 client 拉模式；IM/监控→agent 集成场景有价值，依赖用户需求再立项 | `xai-grok-mcp` + 会话入口 | 🟢 P2 |
| 7.1.10 | **workspace hook 信任摘要**：hook 按「工作区身份 + 声明摘要」信任审查，摘要变化即失效 | zcode `core/src/hooks/workspace-hook-*.ts` | fork hooks 七事件 fail-open，无声明变更失效机制；安全硬化小件 | `xai-grok-hooks` | 🟢 P2 |
| 7.1.11 | **sigstore 供应链自更新校验**（trust-root + bundle 验证后才替换二进制） | goose `goose-cli/src/commands/update.rs:19` | fork 自更新默认关（五期）；启用自更新前值得补的底座 | `xai-grok-update` | 🟢 P2/留档 |
| 7.1.12 | **会话导出 HTML/Markdown** | goose `src/session/export_html/`、`export_markdown.rs` | **已有**：`/export`（Markdown 导出文件/剪贴板，`pager/src/slash/commands/export.rs`）+ `/transcript` + `/share`；HTML 仅为格式增量 | — | ✅ 已有 |
| 7.1.13 | **LSP 工具对照补**：call_hierarchy / rename / replace_symbol | crush `internal/agent/tools/lsp_*.go`（8 工具） | fork LSP 模块已全（`xai-grok-tools/src/implementations/lsp/`，hover/symbols/diagnostics/format/restart 等，`features.lsp_tools` 默认关）——只差个别工具；随 LSP 特性开箱评估一并定 | `xai-grok-tools/src/implementations/lsp/` | 🟢 P2 |
| 7.1.14 | **checks / REVIEW.md 约定审查**：`.agents/REVIEW.md` 派生审查项、每项 check 子代理执行 | goose `src/checks/mod.rs` | fork skills + subagents 组合可低成本仿制（一个读 REVIEW.md 派任务的 slash/skill） | skills/slash 层 | 🟢 P2 |
| 7.1.15 | **formal-proof 状态空间枚举**（对 compact/fork/队列行为组合做枚举验证） | zcode `packages/formal-proof/` | 测试基建思想留档；rewind/压缩回归夹具设计可借鉴 | 测试侧 | 🟢 留档 |

### 7.2 不移植（负面清单增补）

- **crushrc = Bash 配置语言**（crush）：TOML 体系已深耕，表达力收益不值得第二配置语言。
- **声明式 provider 一 JSON 一网关编译进二进制**（goose）：§5「内置模型目录/preset」同判，维护不起。
- **SmartApprove LLM 判只读免批**（goose）：fork 已有 tree-sitter 命令静态分析全套（确定性三态 fail-closed），LLM 判定只添不确定性。
- **ACP 反向 provider（把 Claude Code/Codex 当模型用）/ Telegram 网关 / P2P roaming / 桌面语音**（goose）：产品边界外。
- **dynamic-workflow 模型写 TS 工作流**（zcode）：codemode 同判（§5 D1：双运行时破坏 journal 确定性）；其「编译器静态分析（污染不动点+时序走查）」思想留档，Rhai 侧若做工作流校验可参照。
- **model-option-map DSL**（zcode）：TOML per-model 覆盖（`[model.<id>]`）已覆盖同域。
- **闲时任务票据（off-peak）**（zcode）：依赖服务端取号/排队/核销。
- **状态机 op 管线架构重写**（goose）：fork actor 模型已深耕，推倒不值。
- **prompt-trajectory 录制器**（zcode）：unified.jsonl + limit-probe 已覆盖同域取证面。

### 7.3 本轮核实的「fork 已有」防误报清单（外部同款特性已在 fork 落地）

| 外部特性 | fork 现状锚点 |
|---|---|
| 流空闲超时（zcode stream-idle-timeout） | `conversation_collect_with_idle_timeout`（sampler `client.rs:2382-2415`，主链 300s、side call 可短） |
| 空补全重试（zcode compat 层） | `SamplingError::EmptyResponse` 分类 + retry 判定（sampler `retry.rs:267`、`actor/request_task.rs:840`） |
| 工具循环检测（goose tool_monitor / crush loop_detection） | `doom_loop.rs` / `stream_classify.rs` |
| 大工具输出落盘（goose large_response_handler） | 六期工具输出压缩 + §2.3 spill-to-disk 已落地 |
| bash 静态分析族（crush safe.go 白名单 / zcode bash-*.ts） | `xai-grok-workspace/src/permission/` 全套（2026-10-03 勘误后确认） |
| skills 兼容扫描 `~/.claude/skills`（crush） | `/import-claude` + skills watcher（`claude_import.rs:389`、`extensions/skills.rs:236`） |
| 插件市场（zcode 插件商店） | `xai-grok-plugin-marketplace` |
| 会话自动命名（crush/goose LLM 起名） | 未逐项核实，随 TUI 轮对照 |

### 7.4 边缘仓甄别结论

- **opencode-dynamic-context-pruning**：DCP 插件——「模型自选范围压缩 + 双阈值 nudge + 请求时占位符」，7.1.1 主参照；⚠️ 开发已放缓（作者转向 Sleev），机制仍有效。
- **rpiv-mono**：pi 扩展集——值得深挖限两包：advisor（7.1.5）与 rpiv-workflow（每阶段独立会话 + 谓词路由 + failure-memos，workflow-pi-port「编排上下文膨胀」缺口的补充参照）；其余包浅尝即可。
- **deepseek-harness-codearts**：deepseek-harness 的登录/provider 运营插件（11 家国服网关路由 + 积分/账号池/打码链），与 /usage 供应商主题同域，但打法是逆向客户端协议吃套餐额度，无可搬机制——浅尝即可。
- **openagents**：多 agent 网络协作平台（Agent Network / Mods），非单机 coding agent——与本项目无关。
- **only-cc-lite**：Headroom 抽取的上下文压缩库（用户口径：非 coding agent，不立项）。

### 7.5 落地顺序建议（本批）

1. 7.1.1（microcompaction 策略层）与 §2.2 既有 P1 合并推进——DCP 策略族直接充当设计输入。
2. 7.1.2 egress 检测为随手小件（tools 出口 inspector）；~~7.1.3 预算注入~~（已撤回，见 §7.6.2）。
3. 7.1.4 amend-workflow 随 workflow-pi-port P2 后续切片评估。
4. P2 项随各自主题轮（TUI 轮 / rewind 轮 / 更新轮）顺带对照，不单独立项。

### 7.6 逐项终评：移植必要性与收益（2026-10-11 二轮，应用户要求挨个过）

> 判定口径：「必要性」= fork 真实缺口 × 本机使用场景出现频率；「收益」= 受益面与频率；「成本」含
> 编译级联与测试面。结论三档：**做**（排期）/ **缓**（挂条件，等触发信号）/ **不做**（留档或不做）。
> 另登记本轮衍生的 LOCAL 提案 `/lsp`（7.6.1）。

#### 7.6.1 衍生 LOCAL 提案：`/lsp` 斜杠命令（workspace 级 LSP 工具启停）

- **行为**：`/lsp on|off|status` — 启停当前 workspace 的 LSP 工具族注册；仅允许在**新会话或 /clear 后**的会话执行，带历史回合时拒绝并提示。用户 2026-10-11 发起。
- **为什么限会话边界**：工具清单在 agent definition 构建时定格（`agent_ops.rs:4535` 按 `Feature::LspTools` 决定注册）；会话中途改清单 = 后续请求 tool 声明面变化 → 前缀缓存从工具段起失效 + 模型对工具集的假设漂移。与 ④T2 延迟工具发现（search_tools 渐进披露 + 公告流）是两个方向：那里保留声明连续性，这里是整族启停——按拍板走「会话边界切换」，最简单且零声明态包袱。
- **现状缺口**：LSP 工具族已全但由 `[features] lsp_tools` 全局控制（默认关，env `GROK_LSP_TOOLS`，remote settings 可覆盖）——粒度是用户级，没有按 workspace 的开关，也没有运行时交互入口。
- **设计草案**：
  - 持久化推荐 **A：grok-home 按 workspace 记忆的 feature 覆盖**——复用 `xai-grok-config/src/paths.rs` 的 `encode_cwd_dirname`（cwd 编码键）做 `~/.grok/feature-overrides/` JSON（同 active-sessions/limit-probe 家族的锁保护文件模式），agent definition 构建时叠加读取；workspace 粒度天然成立。
  - 备选 B：直写用户级 `[features] lsp_tools`——config 回写面现无先例（`/lang` 等均为会话态），且作用域全局，与「当前工作空间」诉求不符。
  - 优先级注记：workspace 覆盖与 remote/managed settings 的优先级要定（建议 remote > workspace 覆盖 > 用户 config 默认，保持 managed 层优先惯例）。
  - 门控实现：命令执行时检查当前会话回合数（或 /clear 标记），非全新会话拒绝。
  - 落点：pager `slash/commands/lsp.rs`（新）+ shell feature 叠加点（`is_feature_enabled` 旁）+ grok-home 存储；编译级联 = pager + shell。
- **状态**：**已施工（2026-10-12，分支 `feat/local-lsp-workspace-toggle`，PATCHES 三十三期；
  调研+设计+施工正文见 [`../lsp-port/README.md`](../lsp-port/README.md)）**；活体 TUI 验证待做。
  同类调研补齐（2026-10-12）：真有 LSP 的同类只有 crush / opencode / qwen-code 三家
  （goose / kimi-code / zcode / Step-Code / minimax-code 两轮扫描 0 命中）；qwen-code
  已有只读 `/lsp` 状态面板先例，且其热重载设计文档明确「启用旗标不做运行时切换」，
  印证本提案的会话边界拍板。

#### 7.6.2 逐项终评表

| # | 候选 | 必要性 | 收益 | 成本 | 结论 |
|---|---|---|---|---|---|
| 7.1.1 | DCP 策略族（dedup/purge-errors/nudge）→ 并入 microcompaction | **高**——长会话上下文压力是日常主痛点，replace_visible/hide_visible 落点已备 | **大**——所有长会话受益；纯策略层风险低 | 中（compaction crate + 测试；改写点之后的缓存失效需与 byte-equal 不变量测试协调） | **做**（并入 microcompaction 设计，第一顺位） |
| 7.1.2 | egress 外泄检测 | 中——BYOK/多网关场景密钥多，风险真实但触发低频 | 中——低频高价值的安全兜底 | 小中（tools 出口 inspector + 正则模式库，可复用 `xai-grok-secrets`） | **做**（小件随手轮） |
| 7.1.3 | turn-context 预算注入 | 低中——`/goal` token_budget 已覆盖目标场景，普通回合预算自感知是锦上添花 | 小中——长会话收敛改善，但每回合固定 token 开销 | 小（prompt 组装） | **不做**（2026-10-11 用户先准后撤，最终拍板去掉） |
| 7.1.4 | amend-workflow | 中——运行中修订是真实痛点，但 workflow 使用尚在早期、频率未知 | 中——编排体验跃升 | 中高（host call + await 语义 + journal 事件 + 测试） | **缓**——workflow-pi-port P2 T2 之后再排 |
| 7.1.5 | advisor 跨模型评审门 | 中低——BYOK 双钥匙用户是子集；子代理 model override 可近似一半 | 中——强模型把关正确率 | 中（全量会话注入 + 结构化裁决回灌，耦合 spawn 链路） | **缓**——看 ④T2 落地后 subagent 面再定 |
| 7.1.6 | 跨生态会话历史导入 | 低——迁移期一次性需求，元数据发现 + /import-claude 已覆盖主场景 | 小 | 中（Claude 会话格式解析 + 入库映射） | **不做**（真需要时一次性脚本） |
| 7.1.7 | rewind diff 预览 + 不可回退态显式化 | 中——rewind 分支树刚落地，预览是 UX 完善面（§4.6 minimax 同款） | 小中——回退前可预视，减少误操作 | 小（`xai-grok-pager-diff` 可复用，picker 面已有） | **做**（rewind 轮收尾件） |
| 7.1.8 | alwaysAsk 不可被模式绕过 | 低中——已有参数级 ToolRequirement + hooks deny，语义增强属硬化 | 小——防误配置兜底 | 小 | **缓**——先对照语义差距，可能已有等价物 |
| 7.1.9 | Channels MCP 反向推送 | 低——IM/监控触发场景本机未出现 | 小——场景特化 | 中（反向通道 + 会话入口 + 安全面） | **不做**（留档，有真实集成需求再立项） |
| 7.1.10 | workspace hook 信任摘要 | 低中——hooks fail-open 信任模型弱，但威胁模型是本机项目；folder_trust 已有项目信任机制 | 小 | 小中 | **缓**——核对 folder_trust 覆盖面后可能部分等价 |
| 7.1.11 | sigstore 自更新校验 | 低——自更新默认关（五期） | 小 | 中（sigstore Rust 依赖引入成本不小） | **不做**（真启用自更新时 SHA256 先行） |
| 7.1.12 | 会话导出 HTML/MD | — | — | — | ✅ **已有**（`/export` Markdown + `/transcript` + `/share`；HTML 出现需求再说） |
| 7.1.13 | LSP 工具补齐（call_hierarchy/rename/replace_symbol） | 取决于 LSP 工具启用后的使用反馈（features.lsp_tools 默认关、尚无反馈） | 小中——重构场景有用 | 小（lsp 模块已全，三个薄封装） | **缓**——随 `/lsp` 提案落地后看使用反馈 |
| 7.1.14 | checks / REVIEW.md 约定审查 | 低中——skills + subagent 可手工组合 | 小——约定化便利 | 小（一个内置 skill 读 REVIEW.md 派子代理） | **缓**——按 skill 而非机制做，随手可做 |
| 7.1.15 | formal-proof 状态空间枚举 | — | — | — | 🗂 **留档**（测试基建思想，rewind/压缩夹具设计可借鉴） |

#### 7.6.3 二轮结论汇总（2026-10-11 用户逐项拍板后更新）

- **做（3 + 3 提案）**：7.1.1 并入 microcompaction（第一顺位）、7.1.2 egress 检测（小件）、
  7.1.7 rewind 预览（收尾件）；提案 = `/lsp`（7.6.1）+ **`/auth` 供应商配置面板与 `/stats`
  API 成本列（同日新立项，设计文档
  [`../provider-onboarding-api-cost-todo.md`](../provider-onboarding-api-cost-todo.md)，
  参照实现 = 用户 modelq 仓库）**。
- **缓（6）**：7.1.4 / 7.1.5 / 7.1.8 / 7.1.10 / 7.1.13 / 7.1.14（各挂触发信号，见 §7.6.2 表）；
  其余用户表态「不太有感知」，维持缓档不主动推进。
- **不做 / 已有 / 留档（6）**：7.1.3（用户撤回）、7.1.6、7.1.9、7.1.11（不做）；7.1.12（已有）；
  7.1.15（留档）。

---

## 8. zcode 3.16.x 二轮增补（2026-10-21）

> 背景：父目录 zcode 从 v3.14.3（`29628c9`）刷新到 v3.16.2（`3c5b2276`），新增
> ToolSearch/DeferredToolCall、FillWorkflowHole、官方插件/技能包等。机制细节、路径与许可见
> [notes/zcode.md](notes/zcode.md) 的「2026-10-21 刷新」节。本轮不改 §7 既有判定，只追加新面与
> 「已有」防误报。

### 8.1 新候选

| # | 特性 | 来源锚点 | 现状对照 | 落点 | 级别 |
|---|---|---|---|---|---|
| 8.1.1 | **ToolSearch / DeferredToolCall**：四模式（off/auto/native/local）、常驻名单 + `shouldDefer`、MCP 默认延迟 + `alwaysLoad`、select/关键词搜索、公告流、compact 后提升、包装执行与冷恢复 | zcode `core/src/tool/search/`、`core/src/tool/deferred-call.ts`、`docs/design/v2/tool/19-tool-search.md` | fork 的 `ToolSearch` 目前只是 allowlist 映射到 `search_tool`（`xai-grok-agent/src/builder.rs:3116` 的 allowlist 测试），无延迟声明；workflow-pi-port P2 T2 已定稿但未开工 | `xai-grok-agent` 工具面 + `xai-grok-mcp` admission + subagent 会话 | **P1（并入 P2 T2，不另立项）** |
| 8.1.2 | **superpowers 14 技能**：TDD / systematic-debugging / writing-plans / executing-plans / requesting+receiving-code-review / verification-before-completion / subagent-driven-development / dispatching-parallel-agents / using-git-worktrees 等 + SessionStart hook | zcode `packages/superpowers-plugin/skills/`（MIT，Jesse Vincent） | fork 有 skills + hooks + 子 agent，但无这套方法论技能；`using-superpowers` 的强制先读语义需评估 | skills-only 技能包（先不进插件市场） | **P1（先做三件 A/B）** |
| 8.1.3 | **zcode-guide 6 个自诊断技能**：commands / hooks / mcp / plugins / skills / 配置指南 | zcode `packages/zcode-guide-plugin/skills/`（MIT） | fork 有 `/doctor`、`/mcps`、`/plugin`、`/lsp` 面，但无面向模型的诊断技能；文案/命令需改成 grok | 内置 skills（可随插件包） | 🟢 P2 |
| 8.1.4 | **skill-creator 评估闭环**：2–3 个真实测试提示、结果与轨迹一起评审、触发描述写法、渐进披露 | zcode `packages/skill-creator-plugin/skills/skill-creator/SKILL.md`（MIT） | fork 已有 `create-skill`，但重点是脚手架，缺评估循环 | bundled skills / `create-skill` 改写 | 🟢 P2 |
| 8.1.5 | **plugin-creator**：manifest/脚手架/本地测试市场/安装 handoff | zcode `packages/plugin-creator-plugin/`（MIT） | fork 有 `xai-grok-plugin-marketplace` 与 `/plugin`，缺作者向 skill；ZCode 的市场 UI 步骤需改写 | bundled skills | 🟢 P2（改写后） |
| 8.1.6 | **FillWorkflowHole**：运行中 dynamic-workflow 停在留白，模型补函数体后继续，run id/journal/子 agent 不变；诊断写回 fill 文件 | zcode `core/src/tool/handlers/fill-workflow-hole*.ts`、`contracts/src/tools/fill-workflow-hole.ts` | fork `xai-workflow` 有 journal 重放/双预算/await_user，无运行中脚本修订/留白通道 | `xai-workflow` host call + journal 事件 | 🟢 P2（借交互形态，不搬 TS 编译） |
| 8.1.7 | **Bash 图片输出**：stdout data URL 经 magic 校验 + 缩放后作为 image block，失败回退文本 | zcode `core/src/tool/handlers/bash-image-output.ts` | fork 视觉桥覆盖 read_file/PDF/MCP/工具图，Bash 输出图片未接 | `xai-grok-tools` Bash 输出 + 视觉桥 | 🟢 P2 |
| 8.1.8 | **MCP 资源订阅 + `alwaysLoad`**：`(server,uri)` 引用计数、0→1 订阅/1→0 退订、重连重放、`resources/updated`；server/工具级 `alwaysLoad` | zcode `adapters/src/mcp/resource-subscriptions.ts`、`docs/design/v2/tool/19-tool-search.md` | fork 已有 resources list/read + list_changed（`xai-grok-mcp/src/servers.rs:2988`），无 subscribe/updated、无 `alwaysLoad` | `xai-grok-mcp` + deferred exposure | 🟢 P2/P3 |
| 8.1.9 | **LLM memory recall selector**：每次最多 5 条、粘性会话、对 user/project 画像保守 | zcode `core/src/memory/recall/selector.ts` | fork 记忆走 embedding + MMR + dream（`xai-grok-memory`），无 LLM rerank | `xai-grok-memory` 查询链 | 🟢 P2（先测成本/收益） |
| 8.1.10 | **官方插件 seed 体系**：13 个新插件包、`requiredSeedPaths` 完整性校验、内容 hash 缓存、`defaultEnabled`、i18n listing、`userConfig` 占位符 | zcode `bootstrap/src/app/official-plugin-definitions.ts`、`bundled-plugins.ts` | fork 已有 marketplace 与安装账本，缺「随包内置 + 缺件拒装 + 默认启用」 | `xai-grok-plugin-marketplace` + bootstrap | 🟢 P3 |
| 8.1.11 | **`skills-lock.json`**：外部技能 source + computedHash 锁定 | zcode 仓库根 `skills-lock.json` | fork 的 bundled/plugin skills 无锁文件 | 仓库工具链 | 🟢 P3 |
| 8.1.12 | **Session execution residency lease / protocol v4**：多端共享 runtime、输入准入、canonical intent replay、highspeed metrics | zcode `bootstrap/src/session-execution/residency-lease.ts`、`zcode-protocol-v4/` | fork leader 模式已有同域问题，协议为 ACP；无直接移植面 | — | 🗂 留档 |

### 8.2 不移植增补

- **ReplyToChannel / 飞书渠道**（zcode）：服务端票据 + 渠道身份 + 原生 @ 解析，fork 无同构渠道面。
- **MCP Apps / UI 插件 / Gen UI / office 查看面板**（zcode）：依赖桌面托管页面与沙箱 UI，
  终端 TUI 无宿主；技能正文可单独评估（docx/pdf/pptx 已重叠，xlsx 待定）。
- **visualize 技能**（zcode）：依赖对话内联 HTML surface，不适用。
- **CUA / Android / iOS 模拟器 / image-search / restore-legacy-sessions**（zcode）：
  桌面 GUI、平台特化或绑定 zcode 服务端，均不立项。
- **`bundled-skills/dynamic-workflows` 直接移植**（zcode）：TS API 与 fork Rhai 不同；只借章节
  结构（拓扑图册 / 留白 / report salvage / 后台 run），不搬正文。
- **off-peak 票据**：§7.2 已判，维持。

### 8.3 本轮核实的「fork 已有」防误报

| 外部特性 | fork 现状锚点 |
|---|---|
| ApplyPatch 多文件补丁 | ✅ `xai-grok-tools/src/implementations/codex/apply_patch/`；注册 `xai-grok-agent/src/config.rs:345`、`xai-grok-tools/src/registry/types.rs:747` |
| memory dream / 24h 节流 | ✅ `xai-grok-memory/src/dream.rs`、`batch_dream*.rs` + shell `session/acp_session_impl/memory_dream.rs` |
| bash AST 权限分析 | ✅ `xai-grok-workspace/src/permission/`（tree-sitter 三态 fail-closed） |
| MCP resources list/read + list_changed | ✅ `xai-grok-mcp/src/servers.rs:2988` + shell `extensions/mcp.rs`；subscribe/updated 未做 |
| Windows shell 探测（Git Bash/CMD/PowerShell） | ✅ `xai-grok-tools` Bash 实现 + `util/shell_env_policy.rs` |
| 插件市场 / 安装账本 | ✅ `xai-grok-plugin-marketplace` + pager `/plugin` |
| 前缀缓存 / 流空闲超时 / 空补全重试 | ✅ §2.1、§7.3 既有条目，本轮无变化 |

### 8.4 落地顺序建议

1. 8.1.1 只作为 P2 T2 的设计输入，随该专题开工，不单独立项。
2. 8.1.2 先挑 `test-driven-development`、`systematic-debugging`、`verification-before-completion`
   三件做 skills-only A/B（对比现有 `/code-review`、`/verify` 流程），再决定是否整包引入。
3. 8.1.3 / 8.1.4 / 8.1.5 作为技能包在 P2 T2 之后随 TUI 轮评估。
4. 8.1.6 / 8.1.7 / 8.1.8 / 8.1.9 各挂触发信号：workflow 运行中修订需求、Bash 截图场景、
   MCP 资源变更需求、记忆命中率下降反馈。

---

## 9. zcode 3.17.x 三轮增补（2026-11-07）

> 背景：父目录 zcode `git pull --ff-only` 到 v3.17.2（`a9fe401e`，2 个快照提交，
> CLI 工作区 0.17.1），新增 tag v3.17.1 / v3.17.2。机制逐条与源码锚点见
> [notes/zcode.md](notes/zcode.md)「2026-11-07 刷新」节。本轮**不改 §7 / §8 既有判定**，
> 只追加新面、防误报与落地顺位。判定口径仍是§0 的三件事：协议接口兼容性 / token 经济学 /
> TUI 便利性，不碰架构。
>
> 去伪：diff 5,315 文件 / +226k / −613k 行且 rename detection 被跳过，用 `git ls-tree`
> 双版本树核对后确认**本轮唯一真新增插件包是 `zcode-site-plugin`**，其余 16 个插件与全部
> 技能数量（superpowers 14 / zcode-guide 6 / bundled 1）零变化、`skills-lock.json` blob 未变。
> 决策摘要与待办台账另见专题 [`zcode-317-port/README.md`](../zcode-317-port/README.md)，
> 本文 §9 只做引入定级、防误报与负面清单。

### 9.1 新候选

| # | 特性 | 来源锚点 | 现状对照 | 落点 | 级别 |
|---|---|---|---|---|---|
| 9.1.1 | **provider-builtin-tool-compat**：GLM 服务端内置工具下发成 markdown 伪装调用，按结构改写成原生 `mcp_tool_use`/`mcp_tool_result` 并删重，防模型「照着文字假装调用工具」 | zcode `adapters/src/model/provider-builtin-tool-compat/compat.ts:96-162`、`tests/fixtures/provider-builtin-analyze-image.sse` | fork 的 `server_tool_use` 是 headless 里 Grok 原生 web_search 内联块解析，不是这类改写 | `xai-grok-sampler` 流 collect / 协议转换层 | 🟡 **P1（条件性）**：BYOK 网关真出现该形态时按 `[api_dump]` 现场取证再立项 |
| 9.1.2 | **provider-tool-rounds**：服务端内置工具按轮切分回放；`compactGroupKey` 取持久化 assistant 消息 id（不用 tool call id）、有轮次不挂 tokens（服务端 usage 是多轮合计） | zcode `core/src/runtime/provider-tool-rounds/CONTRACT.md:1-37`、`rounds.ts:47-79` | fork 压缩后请求一致性由 chat-state + sampler 保证，无「服务端多轮合成单 assistant」的切分语义 | `xai-chat-state` 回放 + `xai-grok-sampler` usage 归属 | 🟢 **P1 参照**（并入压缩/协议兼容轮） |
| 9.1.3 | **按协议固定请求形态**：仅 anthropic-messages 把 system-reminder 折进 tool result，OpenAI 兼容保持独立 user 消息 | zcode `core/src/runtime/helpers/provider-request-messages.ts:61,85-87`、`adapters/tests/request-capabilities.test.ts` | fork 三协议转换已纯函数化且有 byte-equal 前缀不变量测试，但 reminder 折叠未分协议定型 | 请求构造边界 | 🟢 **P1 参照**（前缀缓存稳定性） |
| 9.1.4 | **post-compact-file-restore**：压缩后按 readFileState 重读磁盘补回文件内容（≤5 文件 / 5k / 50k 上限），跳过其他写入者 | zcode `core/src/runtime/helpers/compact-post-reminders.ts:44-56`、`core/tests/post-compact-file-restore.test.ts` | fork 有压缩 + read 一致性面，无压缩后文件回补 | `xai-grok-compaction` + `xai-grok-tools` read state | 🟢 **P1 参照**（压缩闭环配套） |
| 9.1.5 | **ToolSearch 3.17 修正**：公告以 metadata 为唯一事实源渲染、模式切换只重渲染文案不替换历史、`hiddenNames` 区分本轮隐藏 vs MCP 断连、关键词明确不支持正则 | zcode `core/src/tool/search/CONTRACT.md`、`description.ts` 新增 ~90 行、`exposure.ts`/`history.ts` 重构 | workflow-pi-port P2 T2 **仍是「预研选型完成，未开工」**，原型已四参照定稿（§2.3 为 3.16.2） | `deferred-tool-exposure.md` §2.3 后补第五参照 + 施工约束 | **P1（并入 P2 T2，不另立项）** |
| 9.1.6 | **hook `onError` + interrupt-marker**：`PreToolUse` 新字段 `allow|deny`（缺席 fail-open，仅 hook 自身故障生效，deny 等价 exit 2）；用户停止标记按请求/工具阶段区分 + 取消工具结果统一改写 + 冷恢复还原 | zcode `core/src/hooks/types.ts`、`runner.ts:219,513-526`、`core/src/runtime/methods/interrupt-marker.ts:43-69` | fork hooks 七事件 fail-open、无 per-hook 故障策略；七事件枚举无需加 | `xai-grok-hooks` + shell stop/cancel 路径 | 🟢 **P1（小件随手轮）** |
| 9.1.7 | **CONTRACT.md 契约治理**：四件套（CONTRACT.md / contract.ts / module.ts / contract.example.ts / +contract.test.ts）+ `architecture-policy.yaml` 阈值（800 行/文件、300 行契约、12 公开方法、禁环、禁深导入）+ 13 条规则 + baseline 只压存量 + pre-push 门禁 + `architecture:adopt` 脚手架 + 「先契约后代码」skill | zcode `architecture-policy.yaml`、`scripts/architecture/`、` .agents/skills/architecture-governance/SKILL.md` | fork 有 `clippy.toml`/`rustfmt.toml`/`AGENTS.md` 规约，但无机器可执行的模块边界与 owner/依赖白名单 | 仓库工具链 + 新增 architecture-governance skill | 🟢 **P1/P2（工程资产，成本中等、长期收益最大）** |
| 9.1.8 | **workspace-mcp-trust 内核**：`allows` 连接准入重验 + `guard` 包住整个 lease + 未知/陈旧/损坏默认拒绝 | zcode `bootstrap/src/workspace-mcp-trust/contract.ts:6-15` | §7.1.10 workspace hook 信任摘要同族（`folder_trust` 已有项目信任），当时判「缓」 | `xai-grok-mcp` 准入 + `xai-grok-hooks` | 🟢 **P2**（与 §7.1.10 合并成一个安全小件） |
| 9.1.9 | **官方插件 seed 完整性门禁细化**：`requiredSeedPaths` 差集非空即抛 `ZCODE_PLUGIN_SEED_INCOMPLETE` + 逐文件 SHA-256 + marker + 临时目录 rename 原子替换 + 15s lock + 回退旧缓存 | zcode `bootstrap/src/app/bundled-plugins.ts`、`official-plugin-definitions.ts:431-471`（唯一新增项 zcode-site v0.4.2） | §8.1.10 已列 P3，本轮拿到完整实现 | `xai-grok-plugin-marketplace` bootstrap | 🟢 **P3**（实现参照已备，维持原级别） |
| 9.1.10 | **session-features header**：会话级能力位只增不减、冷恢复从历史推导、出站 header 校验/剔除静态同名头 | zcode `docs/design/v2/model/session-features-header.md:1-217` | fork 的 `[model.<id>]` / 能力位体系已覆盖同域，无官方统计口径 | — | 🗂 **留档**（架构通用词表绑官方） |

### 9.2 本轮核实的「fork 已有 / 尚未做」防误报

| 项 | 核实结论 |
|---|---|
| superpowers 三件 A/B（§8.4 第 2 条） | **仍未落地**：fork 内 `superpowers` / `test-driven-development` / `systematic-debugging` 只出现在 pager `extensions_modal.rs` 与 `cta_e2e.rs` 的**插件市场测试 fixture**（模拟 obra/superpowers 市场源），无 bundled 技能正文 |
| `server_tool_use` | ✅ 已有，但语义不同——`xai-grok-pager/src/headless/reducer/messages/web_search.rs` 是 Grok 后端 web_search 内联块的 headless 输出解析；9.1.1 是入站协议改写，两者不冲突 |
| hooks 七事件 / fail-open | ✅ 已有（`xai-grok-hooks`）；缺的只是 `onError` 的 per-hook 故障策略，九事件/八事件说法均不成立 |
| 插件市场 / 安装账本 | ✅ 已有（§8.3）；缺 `requiredSeedPaths` + SHA-256 完整性门禁 |
| 技能 / 插件资产数 | 与 §8 判定一致：本轮零新增技能、零新增可移植插件，只有 zcode-site 一个服务端绑定新包 |

### 9.3 不移植增补

- **`zcode-site-plugin` 全家**（`site-deploy` 技能 + 7 个 `/site-*` + MCP `sites` + Sites 面板）：绑 zcode-server JWT、Debian 12/Node 24 云运行时、配额与内容审核错误码；可借的只有「stage + start.sh + 本地 check + 上传前显式确认」的交互契约。
- **mcp-node-fallback**（Electron Node shim）、**official-command-endpoint / local-ttft / input-prediction-sidecar / conversation-quote-context**（官方服务端 + 多端 V4）、**node-repl-call-ledger**（Worker broker）、**session-lifecycle V4 五态机**（app-server 协议）、**causality-order-bindings**（TS AST）、桌面/远程/数据同步 101 份新文档中的 96 份：产品边界外，🗂 留档。
- 维持 §7.2 / §8.2 全部负面清单（dynamic-workflow TS 工作流、model-option-map DSL、off-peak 票据、CUA / 移动端 / office viewer / Gen UI 等）。

### 9.4 落地顺序建议（本轮）

1. **9.1.5 先做**：P2 T2 尚未开工，把 3.17 的「公告 metadata 唯一事实源 / hidden vs disconnected / 不替换历史文本」并进 §2.3 之后当第五参照，零成本、避免开工后返工。
2. **9.1.2 / 9.1.3 / 9.1.4** 随协议兼容 / 压缩轮一起对照，重点验三处不变量：分组键用消息 id、reminder 按协议定型、压缩后回补文件内容是否与 §2.1 byte-equal 前缀不变量测试冲突。
3. **9.1.6 小件随手轮**：`onError` 与 interrupt-marker 都不碰架构，可独立提交。
4. **9.1.7 单独立项评估**：CONTRACT.md 是本轮唯一「跨语言、长期复利」的工程资产，但要先定 adopt 范围（建议挑 `xai-grok-mcp` / `xai-grok-compaction` 两个高频改动 crate 试点 + baseline 压存量），别一次性全仓铺开。
5. **条件触发**：9.1.1 等 `[api_dump]` 抓到伪装内置工具现场；9.1.8 与 §7.1.10 合并等 folder_trust 覆盖面核对结果；9.1.9 随插件市场轮。
6. **§8.4 第 2 条维持原议**：superpowers 三件（TDD / systematic-debugging / verification-before-completion）skills-only A/B 仍未做，本轮技能正文零变化，可随时开工。

## 10. qwen-code 1.0 增补（2026-11-13）

> 背景：qwen-code 发布 1.0 Preview（Qoder harness 合并、原生安装包），本地克隆已更新到
> `84b5b53f`（2026-11-13）。机制与源码锚点见
> [notes/qwen-code-1.0-2026-11.md](notes/qwen-code-1.0-2026-11.md)。本轮只追加
> 「上下文成本可观测 / 规则压缩 / 调度省 token / 插件中间件」四面，不改 §1–§9 判定。

| # | 特性 | 来源锚点 | 现状对照 | 落点 | 级别 |
|---|---|---|---|---|---|
| 10.1 | **`/context detail` + idle cost**：分类之外逐项列出每个工具/context 文件/skill 的常驻 token，并用「问一句不调工具」的输入量作为与模型无关的成本指标 | qwen `docs/users/features/context-cost.md`、`packages/cli/src/ui/commands/contextCommand.ts` | fork `/context` 五类汇总，逐项文本只为 telemetry 生成（`session/acp_session_impl/context_snapshot.rs`）；本地估算函数已有（`estimate_tokens`） | `ContextInfo` 加条目列表 + pager detail 视图 | 🟡 **P0** |
| 10.2 | **microcompaction + `/compress-fast`**：强制清老工具结果/内联媒体/thinking，零模型调用；500k 字符默认阈值；NOOP 用同一 estimator 判定；改写后撤销读缓存与记忆体记账 | qwen `core/src/services/microcompaction/microcompact.ts`、`config/clearContextDefaults.ts`、`ui/commands/compressFastCommand.ts` | ADOPTION §2.2 已列 P1，fork 无 history 侧规则清理，只有 85% 的 LLM 压缩 | `xai-grok-compaction` + context edit journal（`xai-workflow` 的 replace_visible/hide_visible） | 🟡 **P1**（规格已备） |
| 10.3 | **定时任务闸门**：到期先跑一条 shell 命令，静默退出 0 则整轮跳过；有输出才作为数据附着到 prompt；失败/超时首错报一次后静默计数 | qwen `docs/users/features/scheduled-tasks.md`、`packages/core/src/services/cron-gate.ts` | ✅ Tier A 已实现：`scheduler_create` 增加 `gate`，到期在模型外执行；quiet 跳过整轮，输出截 16 KiB 附在 prompt 后，失败/60 秒超时首错报一次；gate 状态随任务持久化并在 `scheduler_list` 展示。subagent 拒绝创建/修改 gate，一次性任务不能带 gate | `xai-grok-tools/.../scheduler/gate.rs` + `actor.rs` 到期判断 | ✅ **Tier A 已落地**；Tier B 列入 `scheduled-headless-runner.md` §4.1/§6.3 |
| 10.4 | **`tools.eager`（内置工具 deferred）**：工具仍注册，初始请求只声明白名单，其余经 tool_search→tool_call 桥；阈值默认 0，声明列表保持字节稳定 | qwen `docs/users/features/context-cost.md` §2 | fork 桥只索引 MCP 工具（`search_tool/mod.rs`）；`tools:` 白名单是硬删 | ToolIndex 扩内置 + `use_tool` 执行内置 | 🟢 **P3（待 10.1 数据）** |
| 10.5 | **Mods 插件中间件**（QuickJS 沙箱、`tool.call` 改写、`tool.check` 仅收紧） | qwen `docs/users/extension/mods/`、`packages/core/src/mods/`（13.7k 行） | fork 插件 = manifest + skills/hooks/MCP；hook 已只广告 deny/block（`extensions/hooks.rs`），收紧原则已收敛 | — | 🚫 **不引入运行时**，只记两条经验（见 note §2.1） |

**负面清单增补**：followup suggestions（每轮一次 LLM 调用，净支出）、tool-use summaries
（需 fast model 路由，fork 只有 `compact_model`；挂到便宜模型路由后再评估）、交互卡片 /
Web Shell composer 指标（无 TUI 载体）、Agent Plugins v1 / Qoder 插件生态（生态位竞争）。

**顺序**：10.1（解锁度量）→ 10.2（并入既有 P1）→ 10.3（独立小件）→ 10.4（先量后拍）。

## 11. zcode 4.0.0 四轮增补（2026-11-27）

> 背景：zcode 从 v3.18.0（`b95ebaf`，2026-11-11）走到 v4.0.0（`a4b4445`，2026-11-23），
> 根 `package.json` 4.0.0、CLI 工作区 0.18.0；3.18.0→4.0.0 diff 2,283 文件 /
> +155,247 / −25,117。机制逐条与源码锚点见 [notes/zcode.md](notes/zcode.md)
> 「2026-11-27 刷新」节；决策摘要与待办台账见
> [`zcode-v4-port/README.md`](../zcode-v4-port/README.md)。本轮**不改 §1–§10 既有判定**，
> 只追加 v4 新面、防误报与落地顺位。3.18.0 已定级的 Prompt Snapshot / 停滞提醒 /
> 修复持久化不再重复。

### 11.1 新候选与收敛

| # | 特性 | 来源锚点 | 现状对照 | 落点 | 级别 |
|---|---|---|---|---|---|
| 11.1.1 | **推理回放修复持久化**：OpenAI encrypted reasoning 400（`invalid_encrypted_content` / “could not be verified” / “has expired”）删 reasoning 重试一次；Anthropic signature 同规则；成功后写 `signedReasoningReset` 标记，后续投影删标记前的签名 reasoning。投影卫生：跨模型/跨 provider 丢弃、`itemId` 无 encrypted 丢弃、尾部 reasoning 丢弃 | `docs/openai-responses-tool-continuation-boundary.md:34-59`、`apps/zcode-cli/docs/design/v2/model/anthropic-reasoning-history-replay.md:168-248` | fork 把 encrypted_content 错误当终态（`retry.rs:104`、`sampler_turn.rs:1443-1462`）；reasoning 原样回放（`responses.rs:211-217`）；无标记 | `xai-grok-sampler` 重试 + `xai-grok-sampling-types` 投影 + chat-state 标记 | ⭐ **P1**（§2 一次性修复持久化的 v4 扩展） |
| 11.1.2 | **tool result `is_error` 持久化**：provider-neutral 结果带 `isError`，Anthropic 映射 `is_error`；completed part 持久化 `providerIsError`，冷恢复同字节；Hook 用同一判定选 `PostToolUseFailure`（Bash 非零/超时/取消、MCP `isError`） | `apps/zcode-cli/docs/design/v2/tool/00-tool-change-chain.md:130-137,1465`、`session-persistence.md`「Completed tool metadata」、`hooks.md`「失败的定义」 | `ToolResultItem` 无字段（`conversation.rs:298-310`）；Anthropic `ToolResult` 无 `is_error`（`messages.rs:124-129`）；Hook 只路由 MCP 错误（`tool_calls.rs:40-45,1104`） | `xai-grok-sampling-types` + `tool_calls.rs` + chat-state | ⭐ **P1** |
| 11.1.3 | **压缩后文件正文回补**：summary 后按 read state 取 5 个最近文件重读磁盘，单文件 5k / 总 50k token，超限只放引用提示；不走工具流程，只按读权限 deny 过滤 | `rewind-compact.md:141-148`、`tool/17-read-file-state-resume.md:105-148` | 运行中任务/子代理状态已有（`compaction.rs:1468-1525`）；文件正文不回补；rewind 快照只收写文件（`file_state.rs:197-293`） | `xai-grok-shell/session/compaction.rs` + 新增 read ledger | 🟢 **P1/P2** |
| 11.1.4 | **后台 subagent 停滞提醒**：15 分钟首次，30/60… 上限 4 小时；进展 = 模型请求/回复、工具开始/结束、审批结束；投递前复验 | `tool/07-subagent.md:116-146` | 无停滞计时器；崩溃对账已有（`agent/subagent/mod.rs:2529-2675`），**不要重复实现** | `agent/subagent/` + session 定时器 | 🟢 **P2**（§3 原 P1 的 v4 收敛） |
| 11.1.5 | **MCP 首提示等待收缩 + 状态事实**：交互 session 首请求只读已发布快照；`search_tool` 报 pending/needs-auth/failed；无匹配最多等 5 秒；执行期同一回复共用 10 秒 | `docs/mcp-async-tool-catalog-cache.md:5,167-181,226-241` | 配置热重载、failed/needs-auth 公告、执行期 `ensure_initialized` 已有；首提示仍等 2 秒（`mcp_snapshot.rs:15`、`prompt_build.rs:629`）；`search_tool` 只有 ready/partial（`search_tool/mod.rs:318-341`） | `mcp_snapshot.rs`、`prompt_build.rs`、`tool_index.rs`、`search_tool` | 🟢 **P2**（先量 TTFT） |
| 11.1.6 | **`[skills]` 配置变化触发重载** | `docs/skills-live-catalog.md`（配置变化/插件变化触发全量重读） | `ConfigUpdate::Skills` 只打日志（`agent/app.rs:1319-1324`）；文件 watcher 只覆盖 skill 目录 | `app.rs` → `reload_skills_all_sessions()` | 🟢 **P2 小件** |
| 11.1.7 | **Bash 前台长 sleep 拦截**：顶层 `sleep N`（N≥25 秒）在 hook/权限前拒绝，带 until-loop/background 指引 | `tool/04-bash.md:141-160` | 无校验；`sleep 999` 跑到超时（`bash/mod.rs:3174` 测试） | Bash 输入校验 | 🟢 **P2 小件** |
| 11.1.8 | **压缩后 skill 名单增量补发**：从保留段 `skillsListingDelta.fingerprints` 回放已发行，只补缺失 | `docs/skills-live-catalog.md:82-90`、`rewind-compact.md` skills_listing 段 | `format_compaction_skill_listing` 总是全量（`listing.rs:605-615`） | `listing.rs` + `compaction.rs` | 🟡 **P3**（先量 token） |
| 11.1.9 | **Skill/工具名 `Did you mean`**：编辑距离 ≤2 的建议；Skill 未命中先 flush 一次 | `docs/skills-live-catalog.md:107-113`、`tool/19-tool-search.md` | 只有路径建议（`path_suggestions.rs:36`） | `implementations/skills/`、`use_tool`/`search_tool` | 🟡 **P3** |
| 11.1.10 | **回复语言附件**：不进 system prompt，值变化时追加 `language` 附件，清空时清除公告，compaction 重述 | `docs/i18n/agent-reply-language.md` | 无 | 配置 + 输入附件 + `compaction.rs` | 🟡 **P3**（可选） |
| 11.1.11 | **subagent 默认后台 / 立即发送转后台 / SendMessage 恢复** | `tool/07-subagent.md:13,29,401-420` | 默认前台；`SendMessage` 只收 active（`send_subagent_message.rs:100-124`）；send-now 直接 cancel（`cancel.rs:132`） | subagent/turn steering | 🟢 **P3 独立决策** |

### 11.2 本轮核实的「fork 已有」防误报

| 项 | 核实结论 |
|---|---|
| skills 实时目录 | ✅ 大部分已有：`SkillsFileWatcher`（`config/watcher.rs:674`、`agent/app.rs:164-176`）+ `reload_skills_from_disk`（`session_setup.rs:201`）+ `SkillManager` 增量公告 + 已公告名单持久化（`builder.rs:96,1197`、`announcement_state.rs:20`）。缺 §11.1.6 与 §11.1.9；Skill 未命中 flush 未核 |
| MCP failed/needs-auth 公告 | ✅ 已有 `mcp_failed_reminder.rs` 分集公告 + `McpAnnounced` 去重 + auth 升级重公告；缺的只是 `search_tool` 结果里的 facts |
| 压缩后 `task_status` | ✅ 已有运行中后台任务/子代理/待办/计划循环/工作流（`compaction.rs:1468-1525`、`compaction_context.rs:157-234`）；只差 30 秒内已结束 agent 的细节 |
| subagent 跨进程崩溃对账 | ✅ 已有（`agent/subagent/mod.rs:2529-2675`，含 process-restart 原因、running 孤儿识别、一次性 `SubagentFinished`） |
| MCP 配置热重载 / 执行期等待 | ✅ 已有（`agent/app.rs:1256-1280`；`servers.rs:3645 ensure_initialized`、`mcp.rs:1144`） |
| output-limit 续写提醒缓存稳定 | ✅ 已有（`reminders.rs:569,591-593`、`turn.rs:3800-3803` 写入 chat-state；zcode 的 hidden record 同目的） |
| Prompt Snapshot / total-tokens | Prompt Snapshot 收益已由 resume 保留旧 head 覆盖（§9 / agent-cli-refresh §1）；fork 无 total-tokens 提醒，v4 默认关闭，维持不做 |
| TUI | v4 无 TUI 包改动 |

### 11.3 不移植增补

- **文档/设计插件全家**：`documents-plugin`、`spreadsheets-plugin`、`pdf-plugin`、
  `presentations-plugin`、`design-plugin`；前四者绑 LibreOffice 预装、字体下载、转换器与平台包。
- **`node-repl-host`、browser-state、CUA in-process broker、memory-diagnostics、
  draft model migration、site plugin**：绑桌面/Web/官方服务端或诊断管线；
  `--browser-state/--no-browser-state`、`--total-tokens-reminder`、`--agent-always-background`
  等 flag 同族。
- **provider-regression 夹具、SEA 跨目标打包、i18n 界面语言铺开**：工程/发行侧资产。
- 维持 §7.2 / §8.2 / §9.3 全部负面清单。

### 11.4 落地顺序建议（本轮）

1. **11.1.1 先做投影卫生**（零重试、低风险），再加 400 修复重试与 `reasoning_reset` 标记；
   这是 §2 一次性修复持久化的完整版，直接解决换模型/换网关后的死会话。
2. **11.1.2 紧随其后**：`is_error` 上线、Anthropic wire、Hook 失败路由、冷恢复字节一致，
   作为一个独立提交；不要和 `hook onError`（§9.1.6）混在一起。
3. **11.1.3 / 11.1.4** 按压缩轮与子代理轮排；`task_status` 的主体已覆盖，只补文件正文与
   停滞计时器。
4. **11.1.5 先量测**：采一次 `codebase-memory-mcp` / `ssh-mcp` 握手耗时与首提示 TTFT；
   再决定 2 秒 grace 是否归零，以及 `search_tool` facts 的字段形态。
5. **11.1.6 / 11.1.7 随手轮**：两个独立小件，互不依赖。
6. **11.1.8 / 11.1.9 / 11.1.10 / 11.1.11 等拍板**；11.1.11 是 UX 决策，不随稳定性批次。
