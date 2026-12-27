# 缓存断崖账本分析（2026-12-27 快照）

> **定位：** 用最近的成本账本（`cache-breaks.jsonl` / `model-usage.jsonl` /
> `unified.jsonl`）核实“缓存缺失到底花在哪”，为后续缓存优化项（压缩缓存对齐、
> 账本归因加固、provider miss 定位、item 8 前缀冻结）提供数据依据。
> 本次只做只读分析，不改代码。
>
> **快照口径：** `cache-breaks.jsonl` 共 237 行，最大事件时间
> `2026-12-27 00:41:11 +08:00`（作为本文的 “now”，7/14/30 天窗口均从该时刻倒推）。
> 账本仍在随当前会话增长，复算时以同法重算。配置：`relay/deepseek-flash`
> （`chat_completions`）、`context_window=400000`、
> `auto_compact_threshold_percent=72`、`prune_mode="append"`、
> `[compaction] replay_diet=false`、`[compaction.pruning] enabled=false`。
> `unified.jsonl` 仅覆盖最近约 4 小时 16 分（2026-12-26 20:33 ~ 2026-12-27 00:49 +08，
> 2 个运行中 TUI 共写）。时间均为本地 +08。

## 0. 结论（先读）

1. **当前第一大可归因缓存成本是压缩请求本身，而不是压缩后的历史重写。**
   7 天 `purpose=compaction` 40 次调用、未命中输入 **1.04M** token（占全部未命中
   11.15M 的 9.3%）；其中 17 次低命中调用就吃掉 0.99M（均值 58.2k 未命中/次，
   命中率仅约 14%）。`history_rewrite` 主请求再计 0.27M；两项相加 1.31M，
   约占 7 天未命中输入的 **11.7%**。`[实测]`
2. **原因定位到 two-pass 最终摘要 pass 的请求形状。** 最近 4 小时 9 次
   auto-compact 中，8 次 `two_pass_used=true` 的最终请求 prompt 63.4k–73.0k、
   cached 仅 11.5k–11.8k（命中 16–19%），单次未命中 51.6k–61.5k；唯一一次
   `two_pass_used=false` 的单 pass 请求 prompt 290.1k、cached 287.2k（99.0%），
   只未命中 2.8k。`build_two_pass_pass2_history` 只保留 System 前缀 + NOTE₁ +
   tail（`two_pass.rs:234-255`），从 System+T + NOTE₁ 处就断开了主请求的前缀缓存。
   `[实测][代码]`
3. **`unknown` 真断崖（7 天 11 次 / 1.18M）呈跨会话题发、短间隔特征，指向
   provider/relay 侧缓存未命中，而非客户端前缀改写。** 7 天 11 次真断崖 gap
   中位约 15.5s（最小 3.8s，最大 290s，均低于 5 分钟 TTL 阈值）；12-25
   19:47–20:38 50 分钟内 5 个会话共 8 次 `unknown` 真断崖，12-26 20:26–20:27
   同会话连续 2 次归零。当前配置已关闭 pruning、`replay_diet=false`，
   客户端路径无其他已知中途改写。`[实测][代码]`
4. **账本分类需要加固，否则会高估/低估：** `history_rewrite` 仅表示“prompt
   变小”，并不等于压缩（7 天内混入 1 条 `promptTokens=0` 的异常行，被归为
   `history_rewrite`）；`unknown` 中 7 天有 3 次、30 天有 9 次是缓存反而增长、
   仅命中率被 prompt 增长稀释的误报；`history_rewrite` 只记压缩后的主请求，
   不含压缩请求自身的 1.04M 未命中。`[实测][代码]`

## 1. 账本分类口径（`xai-grok-tools/src/cache_break.rs`）

- `evaluate(prev, curr)`：前一次命中率 ≥ 0.9，且本次 `cached_drop ≥ 20k` 或
  `hit_rate_drop ≥ 0.30` 才记一条断崖。
- 原因优先级：换模型 → `model_switch`；`curr.prompt < prev.prompt` →
  `history_rewrite`；不同回合 → gap ≥ 300s 记 `idle_expiry`，否则
  `new_turn_cold`；同回合其余 → `unknown`。
- `uncached_tokens = prompt_tokens - cached_tokens`。
- 账本只由主回合采样调用 `observe` 写入；压缩摘要请求只进
  `model-usage.jsonl`（`purpose=compaction`），不进 `cache-breaks.jsonl`。

## 2. 断崖账本汇总（7 / 14 / 30 天）

“真断崖” = `cachedAfter < cachedBefore`；“稀释” = `cachedAfter >= cachedBefore`
（命中率下降只由 prompt 快速增长造成）。

| 窗口 | 事件 | `history_rewrite` | `unknown`（真/稀释） | `idle_expiry` | `new_turn_cold` | 断崖未命中合计 |
|---|---:|---:|---:|---:|---:|---:|
| 7d | 35 | 20（0.27M） | 14（11 真 1.18M / 3 稀释 0.08M） | 0 | 1（0.18M） | **1.70M** |
| 14d | 92 | 59（1.29M） | 30（27 真 4.02M / 3 稀释 0.08M） | 2（0.30M） | 1（0.18M） | **5.87M** |
| 30d | 176 | 117（3.05M） | 55（46 真 6.39M / 9 稀释 0.22M） | 3（0.46M） | 1（0.18M） | **10.30M** |

全量 237 条中：`deepseek-flash` 233 条，`grok-4.6` 4 条；`idle_expiry` 为
实际间隔超过 5 分钟 TTL 的预期失效（7d 无）。

## 3. 归因拆解

### 3.1 `history_rewrite` = auto-compact 后的主请求

- 7d 20 条 `history_rewrite` 全部为真断崖（cached 立即跌到压缩后的
  11.5k–19.2k），cached 总跌幅 5.18M；其中 19 条压缩后 prompt 为 20.3k–79.2k，
  未命中总计约 0.27M（单次约 8k–17k）。
- 最近 4h `shell.compaction.completed` 9 条全部 `trigger=auto`，压缩前
  `tokens_before` 283,883–299,604，压缩后 `tokens_after` 12,549–21,831，
  `summary_chars` 6,791–14,170；与账本 `history_rewrite` 行时间/会话一一对应。
- 异常行：12-25 19:06 `01a2acd9` `promptTokens=0, cachedAfter=0` 被归为
  `history_rewrite`（前一次 prompt 136,147）。应过滤 `prompt_tokens=0` 的退化
  采样，避免污染统计。

### 3.2 `unknown` 真断崖 = provider/relay 侧未命中（非客户端改写）

- 7d 11 次真断崖，未命中 1.18M（占 7d 主回合未命中 9.93M 的 11.9%），
  cached 跌幅合计 1.12M。
- 间隔特征：同回合内 gap 3.8s–290s（中位约 15.5s），远低于 5 分钟 TTL；
  不属于空闲过期。
- 簇发特征：12-25 19:47–20:38 有 5 个会话 8 次 `unknown` 真断崖
  （`01a2acf8` 3 次、`01a2ad10` 3 次、`01a2ad18`/`01a2ad15` 各 1 次），
  期间另有 4 次 auto-compact；12-26 20:26:02/20:27:31 `01a2b24e` 连续两次
  `cachedAfter=0`（prompt 32.2k→51.3k，gap 3.8s/12.9s）。跨会话同一时段簇发
  更像网关路由/缓存池切换或上游缓存逐出。
- 存在部分跌落：12-25 20:35 `01a2ad10` 两次分别 259,840→202,368（掉 57k）与
  263,936→185,856（掉 78k），随后 20:38 auto-compact；这类部分丢失也符合
  provider 侧块缓存逐出，而非客户端从某点改写（客户端改写通常全段归零）。
- 稀释误报：7d 3 次 `unknown` 的 `cachedAfter` 反而增加（如 12-26 21:51
  prompt 34.0k→82.9k、cached 30.7k→33.8k，命中率 0.90→0.41），只是增长摊薄，
  不是缓存丢失。

### 3.3 其他

- `new_turn_cold` 1 次（12-25 20:27，gap 252s 接近但低于 300s TTL，新回合
  冷启动 0.18M），属新回合预期冷启动。
- `idle_expiry` 3 次（30d，gap 21–425 分钟），属 TTL 过期预期。

## 4. 与 `model-usage.jsonl` 合并：7 天未命中构成

7 天（2,849 行，覆盖最近活跃采样；`purpose` 汇总）：

| purpose | 调用 | prompt | cached | 命中率 | 未命中 | 未命中占比 |
|---|---:|---:|---:|---:|---:|---:|
| main | 2,748 | 424.80M | 414.87M | 97.7% | 9.93M | 89.1% |
| compaction | 40 | 6.78M | 5.74M | 84.7% | **1.04M** | **9.3%** |
| title | 14 | 0.14M | 0.02M | 16.8% | 0.12M | 1.1% |
| other | 46 | 0.08M | 0.02M | 22.2% | 0.06M | 0.6% |
| recap | 1 | ~0 | ~0 | 0% | ~0 | 0.0% |
| **合计** | 2,849 | 431.80M | 420.65M | 97.4% | **11.15M** | 100% |

（按既有文档 `$0.15/M` 未命中输入估算口径，11.15M ≈ $1.67/7d；本文只比较
token 结构，不代表真实账单。14d 合计 31.42M、30d 合计 64.72M 未命中，其中
compaction 分别占 11.2%（3.52M）与 9.7%（6.27M）。）

### 4.1 compaction 内部：低命中调用占 95% 未命中

7d `purpose=compaction` 40 次：

| 分组 | 调用 | 平均 prompt | 平均 cached | 命中率 | 未命中合计 | 平均未命中/次 |
|---|---:|---:|---:|---:|---:|---:|
| 低命中（<50%，最终摘要 pass） | 17 | 67.7k | 9.5k | 14.1% | **0.99M** | **58.2k** |
| 高命中（≥50%，预取 pass1 / 单 pass） | 23 | 244.7k | 242.6k | 99.2% | 0.05M | ~2.1k |

最近 4h16m 统一日志内 9 次最终压缩（均 `trigger=auto`）：

| 形状 | 次数 | prompt | cached | 命中率 | 单次未命中 |
|---|---:|---:|---:|---:|---:|
| two-pass 最终 pass（`two_pass_used=true`） | 8 | 63,400–73,023 | 11,520–11,776 | 16–19% | 51,624–61,503 |
| 单 pass（`two_pass_used=false`，`01a2b245` 20:58） | 1 | 290,059 | 287,232 | 99.0% | 2,827 |

- 这 9 次最终压缩请求共未命中 **465,360** token，而同一日志窗口
  `shell.turn.inference_done` 1,102 次主推理的总未命中为 2,758,321 token
  （命中率 98.46%）；即仅最终压缩 pass 就额外增加约 **16.9%** 的未命中输入。
- 预取 pass1 的采样（prompt ~236k–249k、命中 99%、未命中 ~1k）在
  `model-usage.jsonl` 里同样记为 `purpose=compaction`，因此高命中组便宜；
  贵的是最终 pass。
- 单会话可高频复现：`01a2b255` 最近 4h 内 6 次 auto-compact（20:50、21:33、
  00:00、00:12、00:24、00:41），每次上下文从 ~284k–294k 压回 12k–22k；
  仅这 6 次 two-pass 最终 pass 的未命中就有 **349,654** token（45 分钟内
  最近 4 次约 234k）。
- 代码原因：`build_two_pass_pass2_history` 只保留 System 条目，再接
  NOTE₁ + tail + 压缩提示（`xai-grok-shell/src/session/two_pass.rs:234-255`）。
  主请求的缓存前缀是 System+T → 历史前缀 → tail，pass2 在 System+T 之后立刻
  插入 NOTE₁，前缀从约 11.5k 处断开，tail（约 50k–60k）全部重新计费。
  单 pass 请求把压缩指令追加在完整对话尾部，保留主请求前缀，因此命中 99%。

## 5. 对后续缓存优化项的优先级建议（数据依据）

1. **P1 · 压缩请求缓存对齐（MiniMax §2.1 由“先量测”升级为有数据支撑）**
   - 目标：消除 two-pass 最终 pass 的低命中。7d 可归因 0.99M 未命中（compaction
     低命中）+ 0.27M（压缩后主请求 `history_rewrite`），合计 1.31M，
     约占 7d 未命中 11.7%；最近 4h 压缩 final pass 单独就占主推理未命中的 16.9%。
   - 候选做法（按改动量）：
     a. **能放下完整历史时优先单 pass + 尾部指令**：本机 400k 窗口、72% 阈值
        （~288k）+ 65k 输出仍有余量；`01a2b245` 单 pass 实测命中 99.0%、
        未命中 2.8k，比 two-pass 最终 pass 的低命中路径便宜一个数量级。
        仅在窗口紧张、完整历史 + 输出预算放不下时才走 two-pass（或保持
        pass1 产出 NOTE₁ 作为兜底）。
     b. 若保留 two-pass：让 pass2 尽量复用主请求缓存前缀（例如把 NOTE₁
        改为追加在尾部、或保留与主请求一致的 System+T+历史前缀到分割点，
        把 tail 放在缓存命中区内）；用 `model-usage` 的 `cachedPromptTokens`
        与 `shell.compaction.completed` 验证命中率回到 >80%。
     c. 记录压缩请求的 `purpose=compaction` 归属已有，后续可将 pass1/pass2
        分开记（或加 `phase` 字段）以便单独核算。
2. **P2 · 账本归因加固（零编译或小改动，先做）**
   - 过滤/标记 `prompt_tokens=0` 退化行（或单列 `degenerate`），不要算作
     `history_rewrite`。
   - 拆出 `dilution`（`cachedAfter >= cachedBefore` 仅命中率下降）与真断崖，
     或把 `cached_drop_tokens` 写入记录；当前 30d 有 9 条误报（0.22M）。
   - 将 `unknown` 与 `shell.compaction.completed`、请求形状指纹（System+T+
     历史前缀哈希 / 尾部哈希）关联：若前缀指纹不变而 cached 跌落，可直接判
     provider miss；若前缀指纹变化则能指出是哪段被改写。
   - `history_rewrite` 应记录触发来源（auto-compact / manual / 其他），
     避免把 prompt 变小都叫 history_rewrite。
3. **P3 · provider/relay miss 定位**
   - `unknown` 真断崖 7d 1.18M（主回合未命中 11.9%）、14d 4.02M、30d 6.39M；
     跨会话簇发 + 短间隔 + 部分跌落指向路由/缓存池。下一步用同会话连续两次
     请求（同 prompt、gap < 60s）加网关/relay 请求 id 或响应头做对照；
     定位前不建议为它增加客户端重试（会放大成本）。
   - 这也修正 item 8（前缀冻结/工具清单稳定）的排期依据：当前数据未显示
     工具/技能清单在会话内改写是主要断崖源；保持条件项，等 provider 路由
     定位和前缀指纹审计后再决定，不要先做窗口冻结。
4. **P4 · sidecar**：7d `title` 0.12M（1.1%）命中 16.8%，量级小；可在压缩
   缓存对齐之后顺手串行化或共享系统前缀。

> **实施进展（2026-12-27，v1.0.106 已发版并三处部署，待活体验收）**：P1（a）已落地——
> 完整历史 + 32k 输出预留放得下时跳过 prefire 与 pass2，单 pass 尾部指令
> 复用主请求前缀；窗口紧张保留 two-pass fallback（`compaction.rs` 的
> `single_pass_full_history_fits`）。P2 前两项已落地——`prompt_tokens=0`
> 样本跳过且不替换锚点、`cached_drop_tokens` 落盘、`cached_after >=
> cached_before` 记为 `dilution` 且 `/stats` 汇总排除、旧 JSONL 默认兼容。
> 余项（pass2 前缀复用、前缀指纹关联、P3 provider miss 定位）仍待后续。

### 5.1 v1.0.106 单 pass 压缩低命中回归（2026-12-27 逆推与修复；随 v1.0.108 发版部署）

- **现象**：主回合 UI 命中率 97.5% vs 98.9%；压缩请求（`purpose=compaction`）
  13 次中 12 次 `cached_prompt_tokens=12032`（仅 System+tools），旧 two-pass
  pass1 240k 命中 99.4–99.5%；13 次压缩成本 $0.386 vs 旧约 $0.225（单次
  ~$0.030 vs ~$0.017）。13 次中唯一 99.9% 是空响应重试同 payload（attempts=2），
  非稳定对齐。
- **根因**：v1.0.106 `42b400ae feat(cache): prefer cached single-pass compaction
  and harden cache-break ledger` 引入的 `single_pass_full_history_fits` 用 provider
  实测 `tokens_before≈300k` 判定完整历史放得下并跳过 prefire/pass2；但
  `start_verbatim_compact_turns` 仍用保守估算
  `estimate_compaction_conversation_tokens`（tool_result 按 ~1.5 chars/token）
  得约 42 万 > fitted 预算约 35.7 万 → `fit_conversation_to_budget` 丢掉最老轮次
  （`VerbatimFitted`），压缩请求前缀与主请求断裂。prefire 已跳过、two-pass pass2
  不适用，最终在裁剪历史上跑单 pass，只剩 System+tools 的 12,032 命中。
- **修复**：`72ab1dd8 fix(compaction): keep single-pass input cache-aligned when
  measured history fits` 把 `single_pass_full_history_fits(tokens_before,
  context_window)` 的结果作为 `measured_full_history_fits` 传入
  `start_verbatim_compact_turns`：实测放得下时保留完整 `Verbatim` 历史（与主请求
  同前缀），真实溢出仍走既有 overflow 阶梯与窗口挤压重试；单测
  `measured_full_history_fit_keeps_cache_aligned_turns_verbatim`。
- **教训（同源口径不变量）**：判定“完整历史放得下”（是否跳过 two-pass、是否
  裁剪）必须与真正裁剪输入的函数共享同一口径；实测已放得下时不得再用保守估算
  裁掉前缀。

### 5.2 同类缓存前缀缺陷审计（随 v1.0.108 修复）

1. **in-history 系统提示对齐缺失**：主请求经 `BuildConversationRequest` 应用
   `apply_in_history_system_placement`（冻结 `messages[0]` + 追加快照），而
   compaction/prefire/pass2/overflow、`/btw`、title 刷新此前直接读原始
   `get_conversation()`；系统提示中途变更（`/memory` 开关、client override、
   harness rebuild）后这些请求从 `[0]` 与主请求断前缀。新增只读
   `GetWireConversation` / `get_wire_conversation()`（克隆 wire 并应用放置、不推进
   wire 态），上述请求全部改用；`replace_conversation` 全量替换（compaction、
   rewind、rebuild）重置 `in_history_wire`，`replace_system_head` 保留（头部变更
   继续走冻结头 + 快照）。
2. **in-history wire 跨轮重建缺陷**：原 `apply_in_history_placement` 在
   `last_snapshot == current` 时直接不处理，而 journal 只保留当前头，导致系统提示
   变更后的下一轮请求丢掉冻结头和已追加快照（首轮 `[P1,…,P2]`，次轮 `[P2,…]`）。
   改为按历史长度锚定快照并从 journal 确定性重建 wire
   （`InHistoryWireState.snapshots: Vec<(usize, Arc<str>)>`）：后续轮次把新消息
   追加在锚定快照之后，前一轮 wire 字节始终是下一轮前缀；单测覆盖从 journal 克隆
   重建、多轮增长与二次变更。
3. **压缩/辅助请求工具清单不一致**：compaction 单 pass/two-pass 与 `/btw` 直接
   用 `turn_base_tool_specs`，未走主回合的 forked override / 子代理
   `child_safe_tool_specs` 投影。抽出 `SessionActor::effective_turn_tool_specs`
   统一主回合、单 pass、two-pass、`/btw`，压缩工具 token 预算改按实际 ToolSpec
   估算。
4. **已核对一致项**：model/reasoning_effort、`prompt_cache_key`（Responses 主请求
   与压缩同 `session_id`）、hosted_tools、backend web_search 过滤、verbatim 首轮
   图片预算与 prune、reasoning 保留、Messages 后端 in-history 双侧统一拒绝。
5. **剩余低概率/未做项**：非原生结构化输出模式主请求尾部追加 `structured_output`
   工具（compaction 无当前 schema，无法复现）；图片预算第二轮工具预留比主请求严格
   （仅在 3 MiB headroom 边界内可能多裁图）；P2 前缀指纹关联与 P3 provider miss
   定位仍属观测项；sidecar 串行化（P4）。

## 6. 口径限制

- `cache-breaks.jsonl` 只有主回合采样；压缩请求与 sidecar 需与
  `model-usage.jsonl` 合并看。`model-usage.jsonl` 的 `purpose=compaction`
  同时含 prefire pass1 与最终 pass，需靠 prompt/cached 形状区分。
- `unified.jsonl` 覆盖约 4h（轮转/重启）；更早的 `shell.compaction.completed`
  已不在日志里，7d `history_rewrite` 的压缩身份靠最近 9 条对齐 + 账本形状
  （prompt 变小、cachedAfter 落到 11.5k–19.2k）推断。
- 账本窗口以最大事件时间为 now；当前会话仍在写账本，重算会略有变化。
- `unknown` 无法单靠 token 数区分 provider miss 与隐藏的客户端前缀改写；
  需要请求形状指纹或请求 dump 后才能下最终结论。
