# MiniMax Code 最新源码可吸收特性（v0.8.5+8，83d6ef8；v0.9.4 增量见 §7）

> 快照：`D:/CODE/ai/minimax-code`，HEAD `83d6ef82`（2026-12-18），`package.json` v0.8.5，v0.8.5 后 8 个提交；相对 2026-09-19 的旧基线 `30dd6f27` 共 181 个提交。
> 2027-01-02 增补：v0.9.4（2026-12-30，`209a50bf`，同步 0.9.0–0.9.4）只读源码核对见 §7；§0–§6 为 v0.8.5+8 快照结论，未改动。
> 对照：本仓 v1.0.102（codemode 已随 v1.0.91–99 落地；H1 safe-point 插话已随 v1.0.89 落地；成本评估见 [cost-optimization-review-2027-01](../cost-optimization-review-2027-01/README.md)）。
> 方法：只读源码与提交说明，未在 MiniMax 仓库执行构建或测试。上层技术报告与评测结论见 [minimax-harness-efficiency-2026-12](../minimax-harness-efficiency-2026-12/README.md)；本仓 codemode 现状见 [codemode-port](../codemode-port/README.md)。本文只记录最新代码里值得落到本仓的机制、与本仓现状的差距和落地顺序。

## 0. 结论

第一梯队（机制清晰、与本仓当前短板直接对应）：

1. **流内回复循环守卫**：在单次回复流中按行/句/词窗口识别“Now. Writing. Go.”式重复，提前终止，避免烧到输出上限。本仓现有 `loop_detect` 只做跨步骤整段文本哈希重复。
2. **循环检测补信号并纳入 PTC 子调用**：同错族、进度不变、轮询区分、预期失败豁免，以及把 `codemode` 内嵌套工具调用投影成检测步骤。
3. **codemode 收尾四件套**：压缩后 PTC 提醒 + store 键摘要、返回值结构化缩短与落盘、`save_run_code_script` 保存复用、store 改为按 turn 持久化并在 rewind/fork 时重建。
4. **运行中 LLM 抢占（steer preemption）**：用户新消息到达时中止尚未交付可见输出的在途模型请求，丢弃半成品，带上说明从同一 transcript 重发；已交付时退回 safe-point 插话。

第二梯队（按需开启）：

- **缓存感知压缩模型选择**：主模型缓存还热时继续用主模型走共享前缀，缓存过期/独立请求/换模型时才切到专用压缩模型。
- **技能目录描述优先级**：始终保留全部技能名，描述按 30 天半衰使用度 + 7 天新技能保护 + 内置层分配，再按窗口冻结。
- **search_tool 查询面补齐**：`select:` 精确名、`regex`、`namespace`、分页与 32 KiB 响应上限、`mcp__<server>` 列表；窗口内冻结声明并在压缩后恢复可用性通知。
- **媒体请求上限与拒收记忆**：请求副本只保留最新 N 张图（默认 20，按模型覆盖），记住被拒媒体与数量限制，阶梯重发；Claude 系带签名 thinking 的前缀绑定保护。
- **编辑行号前缀失败重试**：仅在 oldText 未命中且本身带合法行号时剥离 `N→` 前缀，避开 TSV 数字列与 `replace_all`。

## 1. 第一梯队

### 1.1 流内回复循环守卫

**源码：** `packages/agent-core/src/pi-turn-runner/llm-reply-loop-guard.ts`，在 `llm-retry.ts` 中对每个物理尝试的流式事件喂入。

**机制：**

- 读 `thinking_delta` / `text_delta`，边流边切成行与句，维护 256 个单位的窗口；窗口内不同单位不超过 16 个即判定为循环（`LOOP_WINDOW = 256`、`LOOP_DISTINCT = 16`）。
- 不含字母/数字/emoji 的单位（花括号、分隔线、纯十六进制/数字行）不计数，代码、表格、日志因此不易误报。
- 无断点的连续重复（`mcp mcp mcp…`、连续 emoji）走另一条规则：单个单位长到 4096 字符或连续 3 个超长单位且不同词不超过 8 个（`UNIT_MOST`、`RUN_ON_UNITS`）。纯符号串只有在“一小段精确重复”时才算，避开摩斯码/Brainfuck 这类合法输出。
- emoji 按一个词计数，覆盖“卡在同一个表情”的场景。
- 命中后终止本次流，错误消息只引用少量不同单位（最多 6 个，每个截短），提示用户重问；不保存半截回复。

**本仓现状与差距：** `crates/codegen/xai-grok-shell/src/session/acp_session_impl/loop_detect.rs` 的 `TextStreak` 在每个 sampling step 结束后对完整文本做哈希，连续 3 次相同才提醒、5 次硬停，且忽略少于 50 字符的短文本。它抓不到单次回复内部逐字流出的“短句轮播”。BYOK 又没有 xAI 服务端 `doom_loop` SSE，因此这条缺口落在客户端。

**建议：**

- 在 sampler 流消费者处挂一个按物理尝试重置的守卫，先以 record-only 模式接 `/loop-detect`/统计账本，确认无正常代码/表格误报后开启终止。
- 移植时保留原文件里的 MIT 归属说明（THIRD_PARTY_NOTICES）。
- 验收：正常代码、表格、日志、摩斯码/连续符号不触发；`Now.`/`Writing.` 类回复在远早于 max tokens 时停止并给出可读错误；`/stats` 能区分 reasoning 与正文两类命中。

### 1.2 循环检测补信号 + PTC 子调用

**源码：** `packages/agent-modules/runaway-guard/src/{contracts,signals,guard,production-tool-policy}.ts`、`packages/agent-extension/src/runaway-guard.ts`。

**机制：**

- 六类信号：`exact_action_repeat`、`exact_result_repeat`、`same_error_family`、`abab_action_cycle`、`polling_repeat`、`unchanged_progress_repeat`（`contracts.ts:3`）。
- 每个工具可声明策略：`detect` / `polling` / `exempt`；`projectActionKey` 去掉 timeout 等传输参数；`isExpectedResult` 把预期失败排除出错误连击；`projectProgress` 提供 `loopKey`、`progressKey`、`newFacts`、`stateChanged`、`artifactChanged`，轮询可带单调游标 `cursor`。
- `projectChildSteps` 从父工具的可信结构化结果里读取子调用（例如 PTC `run_code` 的嵌套调用），按子工具自己的策略计入循环；子调用缺少参数时只按错误码/错误族归类，不伪造动作身份。
- 进度与工具来源经过 HMAC/可信 provenance 区分，模型在正文里自述“task_output 返回成功”不会污染检测。
- 每回合最多注入一次 steer 提醒，失败开放；不拒绝工具、不中止回合。提醒文案声明“仅当前回合、不要写入 Memory/Skills”。

**本仓现状与差距：** `loop_detect.rs` 已有同类工具调用硬停、ABAB 交替、整段文本/思考重复；`turn.rs` 的 `IdenticalToolCallRun` 按工具类型设阈值。缺少：

- 同错族连续失败（不同参数、同类报错）的识别；
- 基于进度键/游标的不变进度与轮询区分；
- 预期失败豁免（例如 `task_output` 轮询、测试断言失败）；
- `codemode` 嵌套调用的可见性：外层只有一次 `codemode` 调用，脚本内部反复调同一工具/同一错误不会进入现有检测。

**建议：**

- 复用本仓循环账本与提醒通道，先补 `same_error_family` 和 PTC 子调用投影两项；这两项直接对应“换个参数重试同一错误”和“codemode 内循环”两类盲区。
- `progressKey` 需要宿主提供确定性事实：先给 `task_output`（游标）、`read_file`（路径+范围哈希）、`search`/`grep`（查询+结果哈希）接入；其余工具保持 `detect` 默认。
- 阈值沿用本仓现有“提醒→硬停”策略或先提醒一次；验收用回放轨迹统计命中与误报。

### 1.3 运行中 LLM 抢占与 steer 中断

**源码：** `packages/agent-core/src/pi-turn-runner/llm-preemption.ts`、`packages/agent-core/src/tools/steer-interruption.ts`。

**机制：**

- Host 持有 `LLMCallPreemption.request()`；在 provider 调用流式进行时触发，返回 `preempted`。未在流式（工具运行中、步骤间隙、已交付输出）返回 `not-streaming`，steering 按原路径等待下一个调用。
- 被抢占的调用以空响应结束并被丢弃：半截文本、写了一半的工具参数都不保存、不执行；runner 从同一 transcript 重发，把待处理的 steering 和一条隐藏说明一起带上。
- 隐藏说明区分三种情况：未交付（用户没看到任何内容）、已交付部分（提醒用户可能只看到片段）、被中断的是后台任务报告/定时任务/提醒等其他唤醒（要求先补上用户仍需要的信息再回答新消息）；可附带最多 2400 字符的丢弃草稿摘要（正文 + thinking 尾部 + 未执行工具调用）。
- 已交付可见文本的调用不抢占，避免回滚用户已经读到的内容。
- `interruptOnSteer` 工具可拿到一个随 steering 待处理而取消的 signal，以 `ToolSteerInterruption` 结束等待而不是结束回合（当前用于 advisor 类等待）。

**本仓现状与差距：** H1 已把 queue-row `Send now` 路由到 safe-point 插话（tool batch / loop top / turn end），`Ctrl+C` 仍是取消。模型正在流式输出长思考/长回答时，插话仍要等到当前步骤结束；没有在途取消、丢弃半成品和带说明重发的路径。

**建议：**

- 先限定在“尚未向用户交付可见文本/工具调用”阶段：此时无需 TUI 回滚，只需中止采样、丢弃该段、把插话与固定说明加入下一次请求。已交付时回退到 safe-point 插话。
- 采样器取消要保留清楚的取消原因，避免被当成用户取消回合记账；账本增加 `preempted`、丢弃字符数、重发间隔。
- 是否值得做先看 H1 后的实测：若插话从入队到被模型看到的等待仍显著，或长思考阶段取消率仍高，再投入；否则维持 safe-point。

### 1.4 codemode 收尾四件套

**源码：**

- `packages/harness/src/agent-host/execution/ptc/compaction-reminder.ts`
- `packages/harness/src/agent-host/execution/ptc/session-store/{contracts,reminder}.ts`
- `packages/harness/src/agent-host/execution/ptc/{return-spill.ts,structured-return.ts}`
- `packages/harness/src/agent-host/execution/ptc/saved-script-record.ts`
- `packages/agent-tools/src/desktop/ptc-script-save.ts`
- `packages/harness/src/agent-host/runner/reminder/ptc-script-catalog-reminder.ts`

**机制与对应差距：**

| 子项 | MiniMax 机制 | 本仓现状 |
| --- | --- | --- |
| 压缩后提醒 | 压缩替换掉带 PTC 提醒的用户消息后，追加一条持久隐藏 marker；同一压缩代次只加一次，容量拒绝后不再反复尝试，避免前缀来回跳。marker 附带 `PTC stored values:`（键、类型、字节数、≤100 字符描述） | 无 PTC/压缩提醒；压缩后模型只看到摘要，store 键与脚本信息丢失 |
| 返回值缩短与落盘 | 外层结果 64 KiB 上限；结构化缩短先保留键和结构，长字符串留头尾，嵌入 JSON 压缩展示；完整返回值以缩进 JSON 落盘为 session tool-output artifact，注记路径并提示用 read 带 offset 续读；写失败只报告不抛错 | `render_result_text` 直接 `[... truncated]`，完整返回值不可恢复，模型只能重跑（子调用可能已有副作用） |
| 保存脚本 | `save_run_code_script` 写 `.minimax/ptc`（project）或 user scope，默认 project、覆盖需显式确认、名称/路径闭包校验；之后 `run_code({path,args,...})` 复用；子代理保存的脚本汇报给父代理；脚本目录作为隐藏消息随窗口冻结，压缩后重建 | 无保存脚本工具与脚本目录 |
| 持久 store | 每 session 追加写磁盘、每条记录带 turnId 与字节偏移；提交失败截断回原长度，字节数异常进入 poisoned 并拒绝后续读；rewind/fork 按会话仍存活的 turnId 重建，fork 排除被切半的 turn | `CodeModeSessionState` 为进程内 `HashMap`：跨调用可用，会话重启/rewind/fork 后丢值，且无键列表提醒 |

**建议：**

- 先做“压缩后提醒 + store 键摘要”和“返回值落盘”：改动小，直接补上 codemode 当前两个缺口，且与已有 `.handoff`/session artifact 目录契合。返回值落盘注意把完整 JSON 写进 session 可读的 tool-output 目录，避免新增审批。
- `save_run_code_script` 作为独立下一步；脚本目录可用 `.grok/ptc` + 用户目录，复用现有权限/写入确认机制。
- store 持久化按 turnId 记录；本仓已有 rewind 分支树，fork/回滚时需要排除被切半的 turn，否则 store 会出现“父会话有、子会话幽灵保留”的值。若只打算会话内使用，可暂缓磁盘化，但应在文档里明确 store 生命周期。

## 2. 第二梯队

### 2.1 缓存感知压缩模型选择

- **源码：** `packages/config/src/compaction-config.ts`、`packages/harness/src/agent-host/compaction/model/compaction-model-selection.ts`、`automatic-compaction-model.ts`、`checkpoint-request-shape.ts`、`thinking-prefix-binding.ts`。
- **机制：** 配置 `compaction.model` + `modelVariant`/`modelThinking`，`modelMode` 取 `off | cache_expired | always`（默认 off），`defaultCacheTtlSeconds` 默认 3600，`requestShape` 取 `shared_prefix | isolated`（默认 `shared_prefix`）。`cache_expired` 下：请求是 isolated、缓存已过期、最近的 assistant 模型与当前路由不同、或从未发过请求时，才用专用模型；缓存仍热时保持主模型，这样共享前缀的检查点请求还能命中主缓存；没配专用模型或与主模型同路由时用主模型。切换前还比较两种请求体字节数取小者。
- **本仓现状：** 压缩直接走主模型（`session_compact.rs` 中 `model: sampling_config.model`、`prompt_cache_key: session_id`），并已对齐 tools/hosted tools/effort；压缩请求缓存命中约 83.5%。没有 BYOK 专用压缩模型配置，也没有缓存 TTL 决策。
- **建议：** 若希望 BYOK 配“便宜模型做压缩”，同时避免主缓存还热时多付一次缓存未命中，可引入 `compaction.model` 与 `off|cache_expired|always` 纯决策表；TTL 优先取 provider/route 已知值，1 小时兜底。`isolated` 请求的兜底只用于工具调用/输入溢出等无法共享前缀的情况。Claude 系带签名 thinking 的 `thinking_prefix_binding` 需要一起处理：要么保持前缀不变，要么在 isolated 请求里丢弃无法验签的 thinking。
- **2026-12-27 数据补充：** 账本复核（`docs-local/cache-strategy-port/ledger-cache-breaks-2026-12-27.md`）显示 7d `purpose=compaction` 未命中 1.04M（占全部未命中 9.3%），其中 two-pass 最终 pass 低命中 17 次占 0.99M（均值 58.2k、命中率 14.1%）；最近 4h 9 次 auto-compact 中 8 次 two-pass 最终 pass 命中 16–19%，唯一单 pass 命中 99.0%。根因是 `build_two_pass_pass2_history` 只保留 System+NOTE₁+tail（`two_pass.rs:234-255`），在约 11.5k 处断开主请求前缀。该项由“先量测”升级为有数据支撑的 P1：优先改压缩请求缓存对齐（详见 ledger 文档 §5）。

### 2.2 技能目录描述优先级

- **源码：** `packages/agent-modules/context-manager/src/skill-catalog.ts`、`packages/agent-tools/src/skill-catalog-window/`。
- **机制：** 预算 `B = min(2% 上下文窗口 token, 5000 token)` 只约束描述，所有技能名始终列出；受保护技能保留完整描述，其他描述封顶 1024 码点。描述保留顺序：衰减使用分 `useCount × 0.5^(days/30)` → 7 天内新技能保护 → 内置层 → 名称；被砍掉描述的技能进入 name-only 提示。目录按压缩窗口冻结；窗口内变化只报偏差指标，压缩后重建。
- **本仓现状：** `skill_discovery_tracker/listing.rs` 已有 3 层预算（完整描述→按比例缩短→仅名称），默认 `skill_budget_percent = 0.5`（按 4 字符/token 约等于 2% token）；但名称超过预算时仍会丢条目，不支持使用度排序，无每描述封顶，目录不随窗口冻结。
- **建议：** 本仓技能量（约 58 个、目录 14.3k 字符）短期内够用，收益有限。可先做低风险的部分：names-only 阶段保证所有名字都出现、加单描述 1024 码点上限、按技能加载记录做使用度排序；窗口冻结等前缀稳定性审计发现技能变更频繁后再上。

### 2.3 search_tool 查询面与可用性窗口

- **源码：** `packages/agent-tools/src/mcp-disclosure/bounded-tool-search.ts`、`window.ts`、`turn-facts.ts`。
- **机制：**
  - 查询语法：`select:name[,name...]` 精确加载（≤64 名）、`mcp__<server>` 列出某 server 工具、BM25 关键词（支持中文）、`regex`（≤256，忽略大小写，跨名称/描述/schema）、`namespace`（≤128，精确或前缀）、`top_k` ≤20、`offset`/`next_offset` 分页；空命中时列出可用 server；单条响应上限 32 KiB，超大定义标 `oversized` 而不硬塞。
  - 窗口冻结：会话开始或一次压缩提交到下次压缩为一个窗口，窗口内 inline 集合、延迟目录、`run_code` SDK 字节一致。新增工具只进延迟目录并可搜索/调用；移除的工具保留声明，调用时报“当前不可用”；延迟工具定义变化提示先加载新定义；inline 工具定义变化才结束窗口（接受一次缓存未命中）。偏差通过用户消息里的 `<tool-availability-update>` 追加说明，完整状态替换旧说明；压缩后由请求 hook 补回。
- **本仓现状：** `search_tool` 只有 BM25 `query` + `limit`，按 server 分组；有工具集合指纹用于变化提醒；无精确名/正则/namespace/分页/结果字节帽/`mcp__<server>` 列表；没有窗口冻结与压缩后恢复可用性说明。
- **建议：** 先补 `select:` 精确名（BM25 命中不到时仍可精确加载）与 `regex`/`namespace`/`offset`，再加 32 KiB 响应帽；这些是独立小改动。窗口冻结结合本仓前缀审计与现有指纹提醒决定，若做，直接照搬“声明保持 + 新增走尾部通知 + 压缩后补回”的规则。

**状态（2026-12-27，v1.0.107）**：查询面部分已实现（与 ZCode R5 同批）——`search_tool` 支持 `select:name[,name...]`（≤64 精确名）、`mcp__<server>` 列出 server 工具、中文 BM25、`regex`（≤256，忽略大小写，跨名称/描述/schema）、`namespace`（≤128，精确/前缀）、`top_k`（默认 5、≤20）与 `offset`/`next_offset` 分页，单响应 ≤32 KiB 且超大定义标 `oversized`；空命中列 `available_servers`，响应附 per-server `pending`/`needsAuth`/`failed` 状态事实。窗口冻结与压缩后可用性通知未做，仍随前缀稳定性审计（见 `zcode-v4-port/README.md` §3.5/§7 与 `cache-strategy-port/ledger-cache-breaks-2026-12-27.md` §5）。

### 2.4 媒体请求上限与拒收记忆

- **源码：** `packages/agent-core/src/pi-turn-runner/request-image-limit.ts`、`rejected-media-retry.ts`、`thinking-prefix-binding.ts`。
- **机制：**
  - 每个 provider 请求默认最多保留 20 张最新图（`DEFAULT_MAX_IMAGES_PER_REQUEST`），可用模型 `capabilities.max_images_per_request` 覆盖，已知 Mistral 主机为 8；只改发往 provider 的请求副本，历史不重写，旧图替换为带原文件名的占位；提高上限或换模型后图会回来。
  - 记住了每个模型被拒媒体的指纹与学到的数量上限，下次请求直接前置省略；拒收后按阶梯重发（先去掉最新未被接受的媒体，最多若干次）；重发只改请求副本，历史保留；全部失败时返回最初错误。
  - `thinking_prefix_binding`：Claude 系带签名 thinking 绑定精确前缀，请求层要么保持前缀（不插入请求级图片占位、不因请求字节触发压缩），要么在 isolated 压缩请求里丢弃无法验签的 thinking。
- **本仓现状：** 客户端有图片字节/尺寸归一化，服务端按 body 字节预算逐图淘汰；遇到媒体错误走 `RetryWithImageStrip` 并把 strip 结果写回会话（`pending_image_strip`）。没有按请求的图片数量帽与模型覆盖，也没有跨请求拒收记忆；Claude 前缀绑定未见等价保护。
- **建议：** 若经常通过第三方视觉网关跑长会话，值得加“请求副本最新 N 张图 + 模型上限 + 被拒指纹记忆”，避免整段会话被图片数量错误卡死。图片需求低时可排在后面。

### 2.5 编辑行号前缀失败重试

- **源码：** `packages/agent-tools/src/shared/edit-line-number-retry.ts`（提交 `83d6ef8`，修 #712）。
- **机制：** 仅当 oldText 未命中时尝试；oldText 必须整体匹配 read 输出的行号格式（6 宽右对齐 `N→`、从 1 开始的连续整数、允许末尾换行）；只有 oldText 带合法行号时才规范 newText；`replace_all`、重复匹配、写失败等其他错误不重试。此前的宽松实现会把 `42\tAlice` 这类 TSV 数字列误当行号剥掉。
- **本仓现状：** `read_file` 输出 `N→`（无 6 宽补位），`search_replace` 提示词要求模型不要带缩进前缀，没有失败后剥离重试。可做一个适配本仓 `N→` 格式的失败重试：连续 1-based 行号才剥、仅未命中时、`replace_all` 跳过；顺带避免 TSV 数字列被误剥。工作量很小。

## 3. 条件项与不搬

- **前缀/窗口冻结**：完整 `FrozenTurnPrefixes` 只用于 Bunny coordinator 会话；通用运行里实际冻结的是技能目录窗口（见 2.2）与 MCP 披露窗口（见 2.3）。本仓缓存命中 97%–99%，先按上层报告做前缀稳定性审计；若审计发现中途 MCP/技能变更造成断崖，再摘取这两个窗口机制。
- **工具参数无损修复**：`packages/agent-core/src/tools/input-validation.ts` 是约 1300 行的 JSON Schema（TypeBox）校验/修复器，覆盖 JSON 文本与 `{"item": X}` 拆包、联合类型分支偏好、递归/超大 schema 成本上限、hook 改写后复验。当前模型工具参数错误率已很低，不值得整搬；若本仓 `use_tool` 参数错误抬头，先加 JSON 字符串对象解包与单参数 `item` 拆包两个小规则。
- **Plugin V1 格式**：`docs/plugins/package-format-v1.md` 定义了 portable path、schema、静态校验与 digest；适合做第三方插件市场时参考，与本仓现有插件/钩子模型差异较大，暂不进入。
- **MCP OAuth `--no-browser` 粘贴回调**：`packages/tui/src/cli/mcp-command.ts` 支持打印授权地址并粘贴 redirect URL。本仓已有 OAuth，远程 SSH 场景多的话可补这一交互。
- **Bunny 协调器/空间/账本、Memory V2 抽取整理、lightweight 模式、`compactionTriggerAt` 阈值**：属于 MiniMax 产品架构或本仓已冻结的产品决策，不搬。
- **不需要再补的已有能力**：`--rules`/`--append-system-prompt`/`--system-prompt-override`、终端 OSC 9/99/777 通知与标题/进度条、ACP `session/set_model`、输出上限 auto-continue（`length_continue_reminder`）、压缩重试与退化摘要重试、后台任务自动转后台 + `task_output` 超时等待 + 完成提醒。后台任务与 MiniMax 的差异（本仓前台 15s 软转后台、显式 timeout 转后台后不再追杀，MiniMax 前台 60s 且保留共享截止时间、24h 帽）属于行为取舍，后续按上层报告的 15s vs 45–60s A/B 决定，不随本轮吸收。

## 4. 建议落地顺序

1. **流内回复循环守卫**（小）：与现有 `/loop-detect` 打通的改动最小、直接覆盖 BYOK 服务端 `doom_loop` 缺失；先 record-only 观察误报。
2. **codemode 压缩后提醒 + store 键摘要 + 返回值落盘**（小到中）：贴合正在推进的 codemode 线，优先解决摘要后失忆和重跑副作用。
3. **循环检测补 `same_error_family` 与 PTC 子调用投影**（中）：与第 1 项同属循环治理，一起验收。
4. **LLM 抢占**（中到大）：先看 H1 后插话等待/取消数据；若做，限定未交付阶段，避免 TUI 回滚复杂度。
5. **按条件排期**：压缩模型缓存决策（2.1）、search_tool 查询面（2.3）、编辑行号重试（2.5）、媒体请求帽（2.4）、技能目录优先级（2.2）、store 按 turn 持久化（1.4）、保存脚本（1.4）。

## 5. 快照与来源

- 本地克隆：`D:/CODE/ai/minimax-code`。旧笔记记录的原克隆路径彼时已不存在（仅剩 `codex-src`/`qwen-code`/`zcode`），本轮重新克隆到该路径并补齐完整历史。
- `git describe`：`v0.8.5-8-g83d6ef8`；旧源码笔记基线：`30dd6f27`（2026-09-19）。
- 2027-01-02 增量：`v0.9.4`（2026-12-30，`209a50bf5546ee2afa9bf7041a9bf1f324451438`，同步 0.9.0–0.9.4）；只读对比 0.8.5 与 0.9.4 源码，未构建/测试，见 §7。
- 旧笔记：[agent-cli-tracking/notes/minimax-code.md](../agent-cli-tracking/notes/minimax-code.md)。
- 上层评测与机制报告：[minimax-harness-efficiency-2026-12/README.md](../minimax-harness-efficiency-2026-12/README.md)。
- 本仓现状核对：`docs-local/codemode-port/`、`docs-local/harness-efficiency-special-2026-12/README.md`、`crates/codegen/xai-grok-shell/src/session/acp_session_impl/{loop_detect,turn}.rs`、`crates/codegen/xai-grok-tools/src/implementations/{search_tool,use_tool}/`、`crates/codegen/xai-grok-shell/src/session/codemode/service.rs`。

## 6. 落地记录

### 2026-12-25：第 1 项流内回复循环守卫（record-only）

- 新模块 `crates/codegen/xai-grok-sampler/src/reply_loop_guard.rs`：从
  MiniMax `llm-reply-loop-guard.ts` 移植（MIT，见根 `THIRD-PARTY-NOTICES`），
  保留 `LOOP_WINDOW=256`、`LOOP_DISTINCT=16`、`UNIT_MOST=4096`、
  `RUN_ON_UNITS=3`、`RUN_ON_DISTINCT=8` 与「词/emoji 才计数、纯符号只认短片段精确重复」规则；
  emoji 范围表取自 Unicode 17 `Extended_Pictographic`。
- `drive_l2` 按物理尝试创建守卫，喂 `ChannelToken` 的 `Text`/`Reasoning`
  （`Narration` 不重复喂）；命中发 `SamplingEvent::ReplyLoopDetected`，
  当前不中断流（record-only）。
- shell `handle_sampling_event` 收到后写现有 `loop-detect.jsonl`，
  kind 为 `stream_reply_loop_text` / `stream_reply_loop_reasoning`，
  `phase: stop`、`aborted: false`；`/stats` 汇总行增加
  `stream text N · stream reasoning M` 两类计数。
- 未做：命中即终止（待 record-only 观察无代码/表格/日志/Morse 误报后接入
  `SamplingError` 语义与 `/loop-detect` 开关）。
- 验证与发布：本机未编译；首轮 build `51786737535` 修正 3 条单测对单位展示原文的期望后，
  build `51788560220` 双绿；release run `51794700344` 随 v1.0.103 发版并三处部署
  （详见 `docs-local/PATCHES.md` v1.0.103 节）。
- 代码落点：`crates/codegen/xai-grok-sampler/src/{reply_loop_guard.rs,events.rs,actor/request_task.rs}`、
  `crates/codegen/xai-grok-shell/src/session/acp_session_impl/{loop_detect.rs,sampling_events.rs}`、
  `crates/codegen/xai-grok-tools/src/loop_detect_ledger.rs`、
  `crates/codegen/xai-grok-pager/src/{views/stats_modal.rs,slash/i18n.rs}`。

### 2026-12-26：第 2 项 codemode 收尾（压缩后 store 摘要 + 超限返回值落盘）

- 对应 §1.4 的前两件：压缩后 store 键摘要提醒、超限返回值结构化缩短与落盘；
  未做 `save_run_code_script` 与 store 磁盘持久化。
- `xai-grok-codemode/src/store.rs`：`StoreIndexEntry`/`StoreValueType`、写入 desc
  1024 字符上限、压缩提醒段 `## Code Mode Store` / `PTC stored values:`（key、
  JSON 类型、B/KiB/MiB 大小、≤100 字符去控制字符描述）。
- `xai-grok-codemode/src/result.rs`：`render_result_text_with_spill` 按字符串长度
  → 容器子项 → 嵌套深度逐级缩短（≤256 B 无空白原子 token 不切），标记
  `…[N chars cut]…`、`…[N items omitted]…`、`"N keys omitted"`；附截断 notice
  （含 spill 路径/失败原因）；头尾保留替代整段 `[... truncated]`。
- `runtime/monty.rs`：`store(key, value, desc=None)` 可选第三参/kwarg；`None`
  保留旧 desc，非字符串报 TypeError。`mock.rs` 记录 desc 供测试。
- shell `codemode/service.rs`：`CodeModeStoreIndex` resource 每次成功写入刷新按
  key 排序快照；`finish_result` 截断且有值时把完整值以缩进 JSON 落盘会话
  `tool-outputs/codemode-<sanitized-call_id>.json`（owner-only、0600、原子写、
  spawn_blocking），失败只报告不抛错，记 `shell.codemode.return_spill`。
- 压缩注入：`session/compaction.rs`（`codemode-monty` feature 内）读取索引并
  通过 `helpers/compaction_context.rs::splice_reminder_section` 插入隐藏 reminder；
  `spawn.rs`/`model_switch.rs` 注册并搬运该 resource。
- 验证与发布：本机未编译；三轮 CI（修 3 处 E0382、修原子 token 单测输入）后
  Linux subagent wake 既有偶发重跑通过，build `51958878909` 双绿；release
  `51967627083` 随 v1.0.104 发版并三处部署（详见 `docs-local/PATCHES.md`
  v1.0.104 节与 `docs-local/codemode-port/adoption-2026-12-15.md` §9）。
- 代码落点：`crates/codegen/xai-grok-codemode/src/{store.rs,result.rs,lib.rs,runtime/{mod.rs,monty.rs,mock.rs}}`、
  `crates/codegen/xai-grok-shell/src/{session/codemode/{mod.rs,service.rs},session/acp_session_impl/{spawn.rs,model_switch.rs},session/{compaction.rs,helpers/compaction_context.rs}}`、
  `crates/codegen/xai-grok-tools/src/implementations/grok_build/codemode/mod.rs`。

### 2026-12-27：第 5 项循环检测补同错族 + PTC 子调用投影（v1.0.105 批次）

- 对应 §1.2：`loop_detect.rs` 新增步骤级观察 `StepObservation`（全局
  `STEP_OBSERVATIONS`，每会话 256、会话数 128，支持 clear/drain），失败/成功
  统一规范错误文本并归入 `ERROR_CATEGORIES`；同族同工具且参数变化连续计数
  （4 次提醒、8 次硬停；成功/换族重置；无参数投影的子调用按错误族计数），
  提醒声明仅当前回合且不写 Memory/Skills。
- `tool_calls.rs` 加 `observe_direct_tool_result`，解析失败也记账（跳过
  codemode 外层与 `Cancelled`）；`codemode/nested.rs` 加
  `NestedResult.error_family` 并在 `execute` wrapper 投影；`turn.rs` 回合开始
  clear、工具后 drain、loop 顶 stop/nudge 并 `record_crossing`
  （`SAME_ERROR_FAMILY_KIND = "same_error_family"`）。
- 验证与发布：build `51979779305` 双绿；release `51984929892` 4 资产；随 v1.0.105
  （tag → `b1db6a20`）发版并三处部署（exe sha256 `6e9cb5b8…`）；详见
  `docs-local/PATCHES.md` v1.0.105 节。

### 2026-12-27：§2.5 编辑行号前缀失败重试（v1.0.105 批次）

- `search_replace`：仅精确未命中且 `!replace_all` 时回退；`old` 需整体匹配
  read 输出的行号格式（`N→` 连续 1-based；接受全编号块或 read 的稀疏布局：
  首可见行 + 每个绝对 10 的倍数行有锚点；允许末尾换行），剥离后
  `match_indices` 恰好 1 个才接受；仅在 `old` 成功时用同一规则剥离 `new`
  （失败保留原串）；剥离后 `old==new` 返回 `InvalidInput("Old string and new
  string are the same")`；替换/详情/输出用 effective old/new；0/多匹配、TSV
  数字列、非连续编号、缺 10 倍数锚点保留原 `NoMatchesFound`。
- `helpers.rs` +6 单测、`mod.rs` +5 端到端单测。
- 验证与发布：build `51979779305` 双绿；release `51984929892` 4 资产；随 v1.0.105
  （tag → `b1db6a20`）发版并三处部署（exe sha256 `6e9cb5b8…`）；详见
  `docs-local/PATCHES.md` v1.0.105 节。

### 2026-12-27：第 10 项 search_tool 查询面与 MCP 状态事实（v1.0.107 批次）

- `xai-grok-tools/src/types/tool_index.rs`：`ToolSearchRequest{query,regex,namespace,limit,offset}`、
  `McpServerStatusFacts{pending,needs_auth,failed}`（failed 带单行 error）、`parse_select_query`、
  上限常量（64 select 名 / 20 结果 / 32 KiB 响应 / 256 regex / 128 namespace）；`SearchSnapshot`
  增加 `mcp_status`/`total_matches`/`next_offset`；trait 增加默认 `search_request` 兼容旧实现。
- `implementations/search_tool/{types,mod}.rs`：输入加 `regex`/`namespace`/`top_k`/`offset`
  （`query` 可省），校验空值与长度、regex 编译、select 列表 ≤64；响应按 schema 序列化大小
  循环降级（先标 `oversized` 去 `input_schema`，仍超则从尾部丢结果并回算 `next_offset`），
  输出 `pending`/`needsAuth`/`failed`、空命中 `available_servers` 与说明文字；+4 单测。
- `xai-grok-shell/src/session/tool_index.rs`：`Bm25ToolSearchIndex` 实现 `search_request`
  （`select:` 精确名与剥 `mcp__`、`mcp__<server>` 列表、英文 BM25 + 中文 Han 单字/双字 BM25、
  `regex` 跨名称/描述/schema、`namespace` 硬过滤、分页）；`mcp_snapshot.rs`/`mcp.rs` 写入
  `mcp_status` 并把 `snapshot.mcp_status` 同步到 catalog；`wait_for_mcp_startup_grace` 仅在
  有 MCP server 且未初始化时等待并记 `shell.mcp_startup_grace.done`；+7 shell 单测。
- 验证与发布：本机未编译；build `52075499972` 双绿（head `7b5876a1`）；release `52079957691`
  4 资产，随 v1.0.107 发版并三处部署（详见 `docs-local/PATCHES.md` v1.0.107 节）。
- 代码落点：`crates/codegen/xai-grok-tools/src/{types/{tool_index.rs,mod.rs},implementations/search_tool/{mod.rs,types.rs}}`、
  `crates/codegen/xai-grok-shell/src/session/{tool_index.rs,tool_index_tests.rs,acp_session_impl/{mcp.rs,mcp_snapshot.rs}}`。

## 7. v0.9.4 增量（2026-12-30，209a50bf；2027-01-02 只读源码）

> 快照：`D:/CODE/ai/minimax-code` tag `v0.9.4`，commit `209a50bf5546ee2afa9bf7041a9bf1f324451438`（2026-12-30），同步 0.9.0–0.9.4。
> 方法：只读源码与提交说明，未构建/测试。先核对 0.8.5→0.9.4 diff：`compaction-config.ts` 与 0.8.5 完全相同；Turn 模型压缩继承 `thinkingLevel`、`length` 且无文本归一化 `output_exhausted` 在 0.8.5 已存在，不是 0.9.4 新增。

### 7.1 压缩模型来源、失败码与重建预算

- **压缩模型来源与回退（`compaction-model-source.ts`）**：
  - 官方压缩模型（`minimax/*`、`minimax_api_key/*`）在 `prepare` 阶段前置检查可用性与凭据，失败直接以 `COMPACTION_MODEL_UNAVAILABLE` 结束，不再拖到请求期才报错。
  - 只有安装器初始写入且用户未修改的官方模型，在缺少凭据时才静默退回 Turn 模型，记日志 `compaction_official_model_skipped`。
  - 受管模型不支持配置的 `modelVariant`/`modelThinking` 档位时，退回模型默认档并记 `compaction_model_level_fallback`。
  - 配置项仍为 `model` / `modelVariant` / `modelThinking` / `modelMode`（`off | cache_expired | always`）/ `defaultCacheTtlSeconds`（默认 3600）/ `requestShape`（`shared_prefix | isolated`）；`modelThinking` 只在配置专用压缩模型时生效。
- **稳定失败码与指标（`compaction-failure.ts`、`compaction-failure-metrics.ts`）**：错误归一为 `INVALID_HISTORY`、`INVALID_CHECKPOINT`、`CHECKPOINT_PROVIDER_FAILED`、`COMPACTION_INPUT_TOO_LARGE`、`COMPACTION_MODEL_UNAVAILABLE`、`POST_ADMISSION_FAILED`、`COMPACTION_ABORTED`、`UNKNOWN_ERROR`；计数 `compact_failure_total{trigger,outcome,error_code}`；诊断字段只含尺寸/阶段等元数据，不带对话内容。
- **重建预算 shares 修订（`provider-budget.ts`）**：`B = min(0.2 × softLine, 25_000)`、`softLine = 0.6 × (window - min(maxOutput, window/4))` 公式不变；shares 从 0.8.5 的 summary 30 / recentTurns 22 / userWords 20 / ledger 10 / spaces 10 / status 8 改为 **recentTurns 55 / summary 12 / ledger 12 / userWords 8 / spaces 8 / status 5**。`B ≥ 10k` 时 summary 与 ledger 各保底 2,500 tokens（缺口从 recentTurns 扣）；summary 超过 15,000 tokens 的部分回补 recentTurns。方向是“更多近期原始上下文、摘要保持有界”。
- **其他压缩相关**：`checkpoint-prompt.ts` 不再读取 promptSnapshots；新增 `footprint-serialization-cache.ts` 与外置媒体 stub（压缩足迹序列化缓存与媒体占位）。

### 7.2 请求体字节预准入（`request-body-byte-admission.ts`）

- 在 fetch 边界量取序列化后的 UTF-8 字节数，超过模型 `max_request_body_bytes`（MiniMax 默认 64 MiB）时，在任何网络 I/O 之前合成 413 `request_too_large` / `REQUEST_BODY_TOO_LARGE`。
- checkpoint 把 `request_too_large` 列入 `EXPLICIT_INPUT_TOO_LARGE_CODES`，会走候选收缩/压缩重试，而不是被当成通用 provider 错误。
- 对应本仓成本评估 D7；本仓当前无请求体字节预准入。

### 7.3 MCP 披露默认值与窗口冻结

- **默认值（`mcp-disclosure/options.ts`）**：`enabled = true`、`thresholdPct = 0.15`、`minDeferCount = 1`、`topKDefault = 5` / `topKMax = 20`、`maxSchemaTextLen = 4096`、`catalog = true`（`DEFAULT_CATALOG_BUDGET_TOKENS = 2_000`）、`exactSelect = false`、`directCall = false`、`carryAcrossCompaction = false`、`deferBudgetTokens = 27_500`（未显式配置比例时生效；对应 0.8.x 报告里的 27.5k schema 阈值）。
- **目录渲染（`catalog.ts`）**：每组固定一行表头，工具行按整组全有或全无；内置组优先；Skill 绑定 namespace 合并说明，控制目录字节稳定与预算。
- **请求上下文（`request-context.ts`）**：延迟目录、已携带（carried）定义与 `<tool-availability-update>` 可用性通知都只写请求副本，插在最近一次压缩 summary 之后（无 summary 时在历史开头），不改持久历史；窗口之间前缀一致；`canAppend` 标记避免容量边界反复插入造成前缀抖动。压缩后补回已发现工具定义对应 `carryAcrossCompaction`（默认关）；`directCall` 让非 PTC Turn 可直接按工具名调用延迟工具，默认关。
- 其他阈值：`toolResultCompaction` 默认 `maxInlineKiB = 64`、`mcpDetailsMaxInlineKiB = 32`；`requestMedia.image` 默认 2000×2000、base64 3.5 MiB（硬帽 5 MiB）。

### 7.4 其他 0.9.4 变更（非成本主项）

- 配置默认：`quotaAutoResume.enabled = true`；`subagent.maxConcurrentPerSession = 4`。
- advisor：新增 `reviewSchedule`（steps/time）、`reviewIntervalMs`、`timeoutMs` 与 `question` 参数。
- 存储：新增 storageRetention runner 与 sqlite backup expiry。
- 提交正文另含 plugin marketplaces、Bunny 改进、ACP `--config`、plan review、`ask_user` 多选、批量 `task_output(task_ids)`、PTC 顶层拦截、Node 版本管理器修复、bracketed paste 1 MiB、安全加固；依赖升级 undici 8.14.1、cross-spawn 7.1.2。

### 7.5 吸收取舍（对照本仓成本评估）

- **建议吸收**：7.1 失败码/指标 + 7.2 字节预准入对应 D7；7.1 shares 修订支撑 D2（统一重建预算 + 有界 raw tail + Restored Files 收紧）；7.3 固定 2k 目录预算、`carryAcrossCompaction`、窗口冻结/可用性通知对应 D8（P3 条件项）；7.1 官方压缩模型预检与回退对应 D9（P3 条件项，不默认）。
- **保持观察**：7.3 的 `directCall` 视工具调用错误率再评估；7.4 多为产品面/配置项，与成本主线无直接关系，不搬。
- **与本仓差异**：本仓 `search_tool` 已在 v1.0.107 落地查询面（`select:`/`regex`/`namespace`/分页/32 KiB 帽/MCP 状态事实），缺固定目录预算、压缩后携带、窗口冻结与通知；压缩链路 v1.0.108+ 缓存命中 99.1%，优先做预算/裁剪而非专用压缩模型。
- 详细设计与量化见 [cost-optimization-review-2027-01/prototype-absorption-2027-01-02.md](../cost-optimization-review-2027-01/prototype-absorption-2027-01-02.md)。
