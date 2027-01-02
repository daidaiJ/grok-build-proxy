# 成本优化实测收益与缓存未命中定位（2027-01-02）

> **状态：只读分析，已归档；数据快照 2027-01-02 15:18 +08。** 本文回答两件事：
> ① 近期各项成本优化在生效版本之后的会话里实测省了多少；② 缓存未命中的
> 61M+ 主请求 token 与 8.6M 压缩 token 到底花在哪、能否定位到根因。
> 配置：`relay/deepseek-flash`（`chat_completions`、400k 窗口、72% 自动压缩、
> `reasoning_effort=max`）、`[compaction] replay_diet=false`、
> `[compaction.pruning] enabled=false`。
>
> **原型吸收评估**：[`prototype-absorption-2027-01-02.md`](prototype-absorption-2027-01-02.md)（2027-01-02，只读评估 §5 八项与推荐设计 D1–D9）。
>
> 关联：[`../cache-strategy-port/README.md`](../cache-strategy-port/README.md)、
> [`../cache-strategy-port/ledger-cache-breaks-2026-12-27.md`](../cache-strategy-port/ledger-cache-breaks-2026-12-27.md)、
> [`../token-economy-port/deepseek-harness-cache-2026-11-28.md`](../token-economy-port/deepseek-harness-cache-2026-11-28.md)、
> [`../compaction-handoff-2026-12-13.md`](../compaction-handoff-2026-12-13.md)、
> [`../oppi-pi-rich-adoption-2027-01.md`](../oppi-pi-rich-adoption-2027-01.md)、
> [`../async-compaction-absorption-2026-12/README.md`](../async-compaction-absorption-2026-12/README.md)、
> [`../PATCHES.md`](../PATCHES.md)。

## 0. 结论（先读）

1. **全窗口（去重后 21,216 次调用）估算总成本 $119.74**；未命中输入
   70.53M tokens（按 `$0.15/M` 计 $10.58，约占 8.8%）。构成：主请求
   61.02M（86.5%）、压缩 8.65M（12.3%）、sidecar（title/other/recap）
   0.85M（1.2%）。
2. **主请求未命中的 73.5% 是结构性新增**（每次工具步/回合追加的新内容
   首次发送必然未命中，下一次请求才命中）；剩下的前缀损失里最大的是
   `unknown` 7.44M（12.2%，$1.12）——provider/relay 侧瞬时未命中。
   其次是压缩后历史重写首个主请求 3.17M（5.2%）、未达账本阈值的块对齐
   尾差 2.56M（4.2%）、会话首个请求 1.57M（2.6%）、空闲/新回合/改写
   残留等小项。
3. **压缩链路在 v1.0.108 后已基本清零**：压缩调用未命中
   v1.0.85–105 为 5.36M（192 次，低命中 85 次占 5.20M）→ v1.0.106/107
   为 3.22M（35 次，其中 14 次 `cached≈12,032/12,544` 为 v1.0.106
   单 pass 对齐回归，占 2.56M）→ v1.0.108+ 仅 68,750（26 次，命中
   99.1%）。post-108 单事件成本比 pre-108 降 46%，未命中降 95.7%。
4. **`unknown` 断崖是单个请求的瞬时跌落，不是客户端前缀被改写**：
   跌落请求只剩稳定的 System+tools 前缀命中（12,544；偶见 2,560 或 0），
   前一请求 99%+、后一请求多立即回到 99%+；同回合内 gap 多为 6–20s，
   `attempts=1`、`transient_retry_attempts=0`、`build_request_ms=0`、
   `prompt_delta` 只是正常步进（+810~+1,719）。跨会话簇发（12-25
   五个会话、01-02 同一会话 5 次）指向 relay/provider 的缓存分片、
   路由或驱逐。少数同回合 gap≥5min（9 次 1.42M）可能其实是 TTL 过期，
   被账本归到 `unknown`。
5. **可优化空间排序**：结构性新增（主 prompt 里工具结果累计占 ~47%、
   reasoningReplay 累计占 ~19%）> `unknown` 的 P3 provider/relay
   定位 > Restored Files 的 +1.42% 成本 > replay_diet 仍关闭的拍板 >
   块对齐/冷启动/小项（属于可接受损耗）。

## 1. 数据源、去重与口径

| 项 | 值 |
|---|---|
| 模型账本 | `C:\Users\panda\.grok\cache\model-usage.jsonl`（快照去重后 21,216 行） |
| 断崖账本 | `C:\Users\panda\.grok\cache\cache-breaks.jsonl`（303 行：`history_rewrite` 225、`unknown` 71、`idle_expiry` 4、`new_turn_cold` 2、`dilution` 1） |
| 统一日志 | `C:\Users\panda\.grok\logs\unified.jsonl`（按 ~5MB 轮转；分析时覆盖 01-02 13:30–15:15） |
| API dump | `C:\Users\panda\.grok\dump\index.ndjson`（只有 transport/http_error 记录，未含 relay chat 成功请求） |
| 时间范围 | 2026-11-28 15:16 → 2027-01-02 15:18（+08） |
| 去重 | 键 `(sessionId, tsUnixMs, purpose, promptTokens, cachedPromptTokens, completionTokens, attempts)`；删掉 12-02~12-09 的 1,808 条完全重复行（未去重会把总成本虚增到 $128.49） |
| 费用口径 | 沿用仓库既有估算：未命中输入 `$0.15/M`、缓存读 `$0.03/M`、输出 `$0.60/M`；仅做相对比较，非真实账单 |

版本生效时间（本地 +08，按部署/首条新版本会话切分）：
v1.0.84 11-21、v1.0.85 11-27、v1.0.86 11-28 15:21、v1.0.91 12-13 10:18、
v1.0.103 12-25 20:57、v1.0.104 12-26 22:07、v1.0.105 12-27 01:04、
v1.0.106 12-27 12:01、v1.0.107 12-27 17:47、v1.0.108 12-28 22:17、
v1.0.109 01-02 12:39。

成本结构（全窗口）：缓存读 80.5%、未命中输入 8.8%、输出 10.6%；输出里
reasoningTokens 12.61M / 21.19M（59.5%），约 $7.56，等于总成本 6.3%。

**单价注意（2027-01-02 17:30 官方价复核）**：DeepSeek V4.1 Flash（`deepseek-flash`，1214）官方
低峰为未命中输入 `$0.15/M`、缓存读 `$0.003/M`、输出 `$0.60/M`；工作日北京时间 09:00–12:00、
14:00–18:00 高峰全部翻倍为 `$0.30/$0.006/$1.20`（周末/法定节假日全天低峰）。本地
`~/.grok/cache/prices.cache` 与官方一致（仓库口径 `$0.03` 缓存读相对低峰高估 10 倍）。本文落盘于
发现该问题之前，金额全部沿用仓库口径 `$0.03`（仅作历史基线，非真实账单）；按官方低峰价重算的
账本分解、断崖公式与优先级修正见 [`prototype-absorption-2027-01-02.md`](prototype-absorption-2027-01-02.md)
§0.1：全用途总成本约 `$33.92`，未命中输入/缓存读/输出约 `32.0% / 29.2% / 38.9%`。token 数量结论不受影响。

**快照漂移**：15:00 首次汇总与 15:18 复算期间活跃会话仍在写入（主请求
+30 次、压缩 +1 次）；下文以 15:18 快照为准，差异 <0.3%。

## 2. 各成本优化项实测收益

| 优化项 | 版本 / 生效 | 实测窗口 | 实测收益 | 占对应会话成本 |
|---|---|---|---|---:|
| 压缩单 pass + 缓存对齐 | v1.0.106 引入，v1.0.108 修复兑现（12-28 22:17） | pre-108：12-13 10:18–12-27 12:01，122 次压缩 / 59 个事件，$1.462；post-108：26 次压缩 = 26 事件，$0.348 | 未命中/事件 61.8k → 2.64k（-95.7%）；单事件成本 $0.0248 → $0.0134（-46%）；26 次共省 ≈ **$0.30** | ≈1.9%（post-108 总成本 $15.385、2,577 次调用） |
| 压缩交接卡有界化 | v1.0.91（12-13 10:18） | 12-13 ~ 12-27，窗口成本 $45.81 | summary chars 中位 20,526 → 10,700（-47.9%）；`compacted_history` 中位 55,186 → 48,418（-12.3%）；同会话多次压缩摘要增长比 1.064 → 0.959；16/16 `summary_capped=false`；估算省 **$0.454**（上下文缓存 $0.371 + 摘要输出 $0.082） | ≈1.0% |
| 冷窗口 microcompact | v1.0.86（11-28 15:21） | 全窗口（3 次触发：12-13、12-18、12-27） | 分别回收 107,090 / 128,209 / 85,296，合计 320,595 tokens；扣首次冷读惩罚后净省 ≈ **$0.47**（$0.28/$0.11/$0.08） | ≈0.4% |
| replay diet | v1.0.84 首阶段 / v1.0.85 开关 | v1.0.85 起 | 配置 `replay_diet=false` 自 11-27 至今未改回 → **0 事件、0 收益**；v1.0.84 首阶段（11-22~26）8 次事件释放 880k tokens，长回合输入成本 -9.3%~-27%、总成本 -4.6%~-22% | 0（当前） |
| 推理投影卫生 + 400 一次性重试 | v1.0.106 | v1.0.106 起 | 本负载走 `chat_completions`，未观测到 reasoning 400 重试，**收益 0**；`attempts>1` 共 29 条，27 条集中在 12-28 空响应重试簇（`01a2bd02`/`01a2bd0f`），非本项 | 0 |
| 压缩后文件正文回补 | v1.0.107（12-27 17:47） | v1.0.107 起，会话成本 $22.714 | **负收益（增本）**：38/40 checkpoint 带回补；中位 11,823 chars（≈3.0k tokens）、均值 14,210、p90 30,886、max 56,360；覆盖 2,905 次主调用，+10.2M tokens，估算 **+$0.322** | **+1.42%** |
| v1.0.109 oppi/pi-rich P1 | v1.0.109（01-02 12:39） | 约 1 天 | toolResultTokens/调用 67.0k vs v1.0.108 的 85.2k（-21.4%），占 prompt 41.9% vs 51.7%；但每次调用成本 $0.00602 vs $0.00600 持平 | 数据不足以定量 |
| codemode | v1.0.91+ | 全窗口 | 355 次运行 / 953 个 nested 调用（12-27 单日 257/663），1 次 `return_spill` | 未量化（账本无费用归因） |

补充：

- v1.0.106/107 窗口压缩共 35 次、$0.710、未命中 3.224M；其中 14 次
  `cached=12,032/12,544` 的单 pass 对齐回归占 2.56M（单次约 $0.03 vs
  旧 pass1 约 $0.017）；已在 v1.0.108 修复，属一次性回归。
- post-108 的 26 次压缩里 0 次低命中（<50%），命中 99.1%、未命中仅
  68,750；说明 P1 + 前缀对齐在 v1.0.108 后真实兑现。
- 交接卡、冷窗口、Restored Files 的字节/字符统计来自 checkpoint 扫描与
  session `updates.jsonl` 快照（12-27~01-02 早间），与 15:18 的 token 账本
  口径不同，分别标注。

## 3. 缓存未命中定位

### 3.1 全量未命中构成（15:18 快照）

| purpose | 调用 | prompt | 未命中 | 命中率 | 未命中占比 | 未命中成本（$0.15/M） |
|---|---:|---:|---:|---:|---:|---:|
| main | 20,709 | 3,236.65M | 61.02M | 98.1% | 86.5% | $9.15 |
| compaction | 253 | 45.11M | 8.65M | 80.8% | 12.3% | $1.30 |
| title | 53 | 0.55M | 0.49M | 10.8% | 0.7% | $0.07 |
| other | 188 | 0.36M | 0.33M | 8.8% | 0.5% | $0.05 |
| recap | 13 | 0.04M | 0.04M | 5.7% | 0.1% | $0.01 |
| **合计** | **21,216** | **3,282.72M** | **70.53M** | — | **100%** | **$10.58** |

### 3.2 主请求 61.02M 归因

按会话内主请求序列逐对拆分：`unc = prompt − cached`；
`growth = max(0, prompt_i − prompt_{i−1})`；`excess = unc − growth`
（前缀丢失的重读）；`prompt_i < prompt_{i−1}` 记为历史改写后首请求；
会话首条记为冷启动。再用 `cache-breaks.jsonl` 同会话 ±180s 最近的记录
给 `excess` 归因。

| 归因 | tokens | 占主请求未命中 | 估算成本 | 说明 |
|---|---:|---:|---:|---|
| 结构性新增 `growth` | 44.87M | 73.5% | $6.73 | 每步新追加的工具结果 / reasoning 回放 / 助手与用户内容；首次发送必然未命中，下一步才可命中 |
| `unknown`（provider/relay 瞬时跌落） | 7.44M | 12.2% | $1.12 | 账本 57 次真跌落合计 `cachedDrop` 7.08M；`excess` 多出的是跌落时前一步新尾部的重读 |
| 历史改写后首请求 `rewrite_shrink` | 3.17M | 5.2% | $0.48 | 152 条主请求 prompt 小于上一条（compaction/摘要重建后的首个请求），均次 ≈ 20.8k |
| 未达账本阈值的小跌落 `unlogged` | 2.56M | 4.2% | $0.39 | 13,405 次调用，中位 106 tokens、p90 234、p95 251、p99 2,966；98.5% ≤512，主要是 64-token 块对齐与尾差 |
| 会话首条 `cold_first` | 1.57M | 2.6% | $0.24 | 99 个会话在数据窗口内的首个请求（系统+工具+初始上下文） |
| `idle_expiry` | 0.51M | 0.8% | $0.08 | 4 条，gap ≥5 分钟的空闲过期（21–425 分钟） |
| `new_turn_cold` | 0.48M | 0.8% | $0.07 | 2 条，新回合短间隔冷启动 |
| `history_rewrite` 残留 excess | 0.42M | 0.7% | $0.06 | 匹配到 `history_rewrite` 但仍增长的尾部/边缘样本 |
| `dilution` | 517 | 0.0% | $0.00 | cached 未下降，仅命中率被增长摊薄 |
| **合计** | **61.02M** | **100%** | **$9.15** | |

关键含义：**72%+ 的“未命中”其实是上下文增长本身**，不是缓存失效；
真正可归因于前缀断裂的（unknown + rewrite + idle/new_turn + 残差）约
12.1M（19.8%），其中又有约一半（7.44M）来自 provider/relay 的
`unknown` 瞬时跌落。

上下文组成（全窗口主请求的逐请求累计字段之和 ÷ prompt 之和）：
`toolResultTokens` 1,523M / 3,237M = **47.0%**；
`reasoningReplayTokens` 629M / 3,237M = **19.4%**。
新增 `growth` 的来源与之同源。

### 3.3 `unknown`：provider/relay 侧瞬时未命中（7.44M，$1.12）

**账本统计（303 行中 71 条 `unknown`）**：
57 条为真跌落（`cachedAfter < cachedBefore`），`cachedDrop` 合计
7,081,216；其余 14 条是命中率被增长摊薄或非跌落（v1.0.106 前旧分类）。
全部 303 条 `unknown` 的 gap 分布（真跌落 57 条）：

| gap | 次数 | 跌落 tokens | 备注 |
|---|---:|---:|---|
| 旧行无 gap 字段 | 18 | 1,509,376 | 11-14 ~ 12-09 的旧格式记录 |
| <1 分钟 | 23 | 2,882,048 | 典型 6–20s，同回合连续步 |
| 1–5 分钟 | 7 | 1,268,864 | 同回合等待/工具较长 |
| 5–15 分钟 | 4 | 475,520 | 同回合长等，可能是 TTL/驱逐 |
| 15–30 分钟 | 3 | 496,384 | 同上 |
| ≥30 分钟 | 2 | 449,024 | 同上（30.3 分钟） |

即：**<5 分钟的瞬时跌落 30 次、4.15M（59%）**；同回合 ≥5 分钟的
9 次、1.42M（20%）更可能是 provider 缓存过期，只是 `turn_id` 未变
被 `cache_break.rs` 归成 `unknown`（`evaluate` 只在 `!same_turn` 时判
`idle_expiry`）。

**单请求跌落、下一请求恢复的直接证据**：

- 跌落请求的 `cachedAfter` 恰好落到稳定共享前缀：01-02 的 5 次里 4 次
  为 **12,544**（= System+tools），1 次为 **2,560**（仅 system 头部）；
  更早（12-09~12-26）多为 0。
- 前一主请求命中率 0.92–1.00；后一主请求大多立即 ≥0.9。可对照的
  55 条中 **46 条下一调用恢复 ≥90%**，其余下一条已被 compaction/同刻
  重写占据。典型片段（01-02 `01a2d4b6`，13:32）：
  `s236 prompt=72,994 cached=72,704 (99.6%)` →
  `s237 prompt=73,804 cached=12,544 (17.0%, 14.4s)` →
  `s238 prompt=77,559 cached=75,264 (97.0%)`。
- 01-02 同会话 5 次跌落（`01a2d4b6`，13:05–14:50）：

| 时间 | prompt | cachedBefore | cachedAfter | drop | gap |
|---|---:|---:|---:|---:|---:|
| 13:05:53 | 270,748 | 269,312 | 2,560 | 266,752 | 13.5s |
| 13:09:42 | 60,216 | 57,344 | 12,544 | 44,800 | 7.4s |
| 13:32:36 | 73,804 | 72,704 | 12,544 | 60,160 | 15.3s |
| 14:12:38 | 34,601 | 33,280 | 12,544 | 20,736 | 6.3s |
| 14:50:29 | 221,453 | 218,880 | 12,544 | 206,336 | 20.3s |

- 统一日志（覆盖其中 13:32、14:12、14:50 三次）确认：`attempts=1`、
  `transient_retry_attempts=0`、`build_request_ms=0`，`prompt_delta`
  分别 +810 / +1,081 / +1,719（正常步进）；没有 warn/error；耗时变长
  （14.4s / 5.5s / 19.8s，ttft 3.5s / 2.6s / 7.2s）是未命中后 prefill
  变长的结果而非原因。同窗口 `session.cache_break` 与 `model-usage`
  完全对应。
- **跨会话簇发**：12-03/04 晚间多会话各 1–2 次；12-08/09 `01a25594`
  8 次、共 1.13M（单会话）；12-25 19:07–20:38 五个会话（`01a2acd9`
  `01a2acf8` `01a2ad10` `01a2ad15` `01a2ad18`）共 8 次真跌落，其中
  `01a2ad10` 20:35 两次部分跌落（259,840→202,368、263,936→185,856，
  命中仍 76%/68%，像块级部分逐出）；12-26 20:26/20:27 `01a2b24e`
  连续两次归零；01-02 `01a2d4b6` 5 次。单会话 top：`01a25594`
  1.13M、`01a276f3` 0.68M、`01a27f69` 0.64M、`01a2d4b6` 0.60M、
  `01a2acf8` 0.57M。
- 按版本窗口：≤12-13 24 次 2.57M；12-13~12-27 28 次 3.91M；
  v1.0.106/107 0 次；v1.0.108+ 5 次 0.60M（全在 01-02）。**没有版本台阶**，
  呈随机/簇发。
- 客户端排除项：`[compaction.pruning] enabled=false`、
  `replay_diet=false`；跌落请求与前一步 `prompt_delta` 正常、回合未变、
  无重试、`model_switch` 无记录；同期 `history_rewrite` 会单独记账。
  缓存命中按 64-token 块对齐（`cachedPromptTokens % 64 == 0` 占
  99.3%，%128 占 99.1%，%256 占 90.4%），与 provider 块缓存语义一致。
- **归因结论**：证据指向 relay/provider 侧的缓存池未命中（多上游通道
  切换/缓存分片/容量逐出）。本机看不到 relay 内部路由；`api_dump`
  只落 transport/http_error（01-02 只有 grok-4.5 turn summary 的传输
  错误），没有 relay chat 成功请求的请求 ID/上游通道字段，无法再下钻
  到“哪条通道/哪个实例”。这属于 P3 观测缺口，不是本仓前缀改写缺陷。

### 3.4 压缩调用（8.65M，$1.30）与压缩后重写（3.17M）

压缩调用按版本：

| 窗口 | 调用 | 未命中 | 成本 | 低命中（<50%） | 高命中 |
|---|---:|---:|---:|---|---|
| v1.0.85–90（11-27~12-13） | 70 | 1.71M | $0.948 | 29 次 / 1.675M | 41 次 / 0.035M |
| v1.0.91–105（12-13~12-27 12:01） | 122 | 3.65M | $1.462 | 56 次 / 3.526M | 66 次 / 0.120M |
| v1.0.106–107（12-27 12:01~12-28 22:17） | 35 | 3.22M | $0.710 | 24 次 / 3.162M | 11 次 / 0.063M |
| v1.0.108+（12-28 22:17~） | 26 | 0.069M | $0.348 | 0 次 | 26 次 / 0.069M |

- 低命中大头的历史根因是 two-pass 最终 pass 的请求形状（只保留
  System+NOTE₁+tail，从 ~11.5k 处断开主请求前缀），见
  `ledger-cache-breaks-2026-12-27.md` §3/§5。
- v1.0.106/107 的 35 次里 14 次 `cached=12,032/12,544` 合计未命中
  2.56M = v1.0.106 单 pass 裁剪与“放得下”判定不同源回归；v1.0.108
  修复后归零。
- 压缩后首个主请求（`rewrite_shrink`）152 条、3.17M、均次 20.8k：
  摘要重建后的上下文（System+工具+摘要+恢复文件等）必须重新填缓存。
  它与 `Restored Files`（中位 +3k/次）共同构成每次压缩的固定未命中；
  高频压缩会话（如 01-02 `01a2d4b6`/`01a2d4b2` 每 10–20 分钟压一次，
  286k→25–39k；12-27 `01a2b6e5` 6 小时 16 次）会放大这项。

### 3.5 未达账本阈值的尾差（2.56M，$0.39）

- 13,405 次调用触发，合计 2.56M；中位 106、p90 234、p95 251、
  p99 2,966；13,209 次（98.5%）≤512 tokens。
- `cache-break.rs` 阈值是 `cached_drop ≥ 20,000` 或命中率下降 ≥0.30
  才记账，因此这些小块丢失不落账本；其量级与 provider 的 64-token
  缓存块对齐、末块未缓存/回写延迟一致（cached 99.3% 是 64 的倍数）。
- 结论：属于 provider 量化尾差，量级小且分散，不建议在客户端做对策。

### 3.6 其他小项

- 会话首条冷启动 1.57M（99 个会话，均次 ~15.8k）。
- `idle_expiry` 4 条 0.51M（gap 21–425 分钟，真实空闲过期）；
  `new_turn_cold` 2 条 0.48M（12-25 20:27、12-27 23:09）。
- sidecar：title 53 次 487,781（命中 10.8%）、other 188 次 328,071
  （8.8%）、recap 13 次 38,460（5.7%），合计 854,312（$0.13，占总
  未命中 1.2%）。独立小请求，收益小，优先级低（P4 sidecar 串行化）。

## 4. 复算方法（后续复用）

1. **去重是第一步**：按 §1 的键去重，否则 12-02~12-09 的重复写入会
   虚增约 8% 成本。
2. **按版本切窗口**：用部署时间（§1）而不是发布日期；跨版本期间的
   活跃会话按调用时间归属。
3. **主请求逐对归因**（伪代码）：

```python
prev = None
for r in sorted(main_of_session, key=lambda x: x['tsUnixMs']):
    unc = max(0, r.promptTokens - r.cachedPromptTokens)
    if prev is None:
        bucket['cold_first'] += unc
    elif r.promptTokens < prev.promptTokens:
        bucket['rewrite_shrink'] += unc
    else:
        growth = r.promptTokens - prev.promptTokens
        bucket['growth'] += min(unc, growth)
        excess = unc - min(unc, growth)
        if excess > 0:
            b = nearest_cache_break(session, r.tsUnixMs, window_ms=180_000)
            bucket['excess_' + (b.reason if b else 'unlogged')] += excess
    prev = r
```

   注意 `excess = unc − growth = prev_prompt − cached_after`，它包含
   `(cached_before − cached_after)` 的真实跌落，也包含前一步新尾部
   （本来下一步该命中）的重读，所以 `excess_unknown`（7.44M）比账本
   `cachedDrop` 总计（7.08M）略大。
4. **账本与账本对齐**：`cache-breaks.jsonl` 的行时间是 `observe` 写入
   时刻，模型账本 `tsUnixMs` 与它差约 180–200ms；用同会话 ±180s 最近
   匹配（303 行匹配 219 行，旧行缺 `gapMs` 等字段）。`unknown` 中
   `cachedAfter < cachedBefore` 才算真跌落；`dilution` 不计。
5. **日志轮转**：`unified.jsonl` ~5MB 轮转（本次分析中丢失了
   v1.0.108 早段明细，只剩 1.0.109 的约 2 小时）；长窗口统计只用
   `model-usage.jsonl` / `cache-breaks.jsonl`，`unified.jsonl` 只用于
   短窗口交叉验证（`session.cache_break`、`shell.turn.inference_done`、
   `shell.compaction.completed`）。
6. **成本口径**：token 结论优先；金额在仓库口径下计算，若换
   `prices.cache` 的 cache_read=0.003 需整体重算百分比。
7. **别做的事**：`unknown` 是 provider/relay 侧瞬时 miss，客户端加
   重试只会放大成本；在拿到 relay 请求 ID/前缀指纹前，不把
   `unknown` 当客户端改写去改请求构造。

## 5. 待优化与后续输入

> 逐项原型吸收评估、量化与推荐设计（D1–D9）见 [`prototype-absorption-2027-01-02.md`](prototype-absorption-2027-01-02.md) §0/§2/§3。

1. **削减结构性新增（最大杠杆）**：主 prompt 里工具结果累计 ~47%、
   reasoningReplay ~19%。抓手：工具结果裁切/摘要、codemode 投影、
   `reasoning_effort` 从 `max` 降档或按任务分档（reasoning 占输出
   59.5%，$7.56，总成本 6.3%）、v1.0.109 编辑 diff/输出整形继续观察。
   聚焦“工具结果源头裁剪、不改已缓存前缀”的同类设计调研与主对照选型见
   [`tool-output-source-pruning-survey-2027-01-02.md`](tool-output-source-pruning-survey-2027-01-02.md)。
2. **`unknown` 的 P3 定位**：需要 relay 侧请求 ID/上游通道日志，或在
   客户端日志记录响应头/请求指纹（前缀哈希）；账本可把同回合
   gap≥5 分钟的 `unknown` 单列 `idle_like`，避免和瞬时 miss 混在一起
   （9 次 1.42M 可能因此重分类）。先与 relay 运维/通道配置对照，再
   决定是否要会话粘性（sticky）或换通道。
3. **Restored Files 收紧**：中位 +3k tokens/次、p90 7.7k、max 14k，
   覆盖 2,905 次主调用，净增本 +1.42%；可收紧 50k 总帽/文件取舍，
   或改为路径引用按需读取。
4. **replay_diet 拍板**：配置仍 `false`，v1.0.85+ 实测 0 事件；打开
   后用新会话做 A/B（首阶段数据：长回合输入 -9~-27%）。考虑到增长项
   占主未命中 73.5%，它是直接削减 `growth` 的候选。
5. **压缩链路**：v1.0.108 后压缩调用命中 99.1%，继续监控即可；
   `rewrite_shrink` 3.17M 随压缩频次线性增长，减少上下文增长/降低
   压缩频率会同步降低该项。
6. **冷窗口 microcompact 门控**：近期 9 skipped / 0 fired（7 次
   `queued_prompts_during_wait`、1 次 `below_min_prompt_tokens`、1 次
   `recently_compacted`），若确认过严可放宽，收益量级 ~$0.1–0.2/次。
7. **低优先/可接受损耗**：块对齐尾差 2.56M、冷启动 1.57M、idle/new
   turn 1.0M、sidecar 0.85M；合计约 6M（总未命中的 8.5%），不追。
8. **v1.0.109 验证待续**：仅 1 天数据，toolResult 占比降了 9.8pp 但
   单次成本未降，需要更长时间窗口和不同任务混合验证。

## 6. 局限

- 金额是按仓库单价口径的估算，非 provider 真实账单；不同 cache_read
  单价会改变占比。
- `cache-breaks.jsonl` 只采样主回合；压缩请求、sidecar 需用
  `model-usage.jsonl` 合并看。
- `unknown` 无法完全区分 provider miss、relay 路由与隐藏的客户端
  前缀差异（缺请求形状指纹/响应头）；本结论靠时间形状（单请求跌落、
  下一请求恢复、同回合短 gap、无重试、正常 delta）+ 排除客户端已知
  改写路径得出。
- `unified.jsonl` 轮转导致 01-02 13:05 的跌落缺少统一日志佐证（其余
  4 次中 13:09 也在覆盖前；13:32/14:12/14:50 有）。
- 快照仍在变化（活跃会话持续写入），复算数值会有 <0.3% 漂移。

## 7. 数据位置与关联文档

- 数据：`C:\Users\panda\.grok\cache\model-usage.jsonl`、
  `C:\Users\panda\.grok\cache\cache-breaks.jsonl`、
  `C:\Users\panda\.grok\logs\unified.jsonl`、
  `C:\Users\panda\.grok\dump\index.ndjson`、
  `C:\Users\panda\.grok\config.toml`。
- 代码锚点：`crates/codegen/xai-grok-tools/src/cache_break.rs`
  （`evaluate` 分类：换模型 → `model_switch`；prompt 变小 →
  `history_rewrite`；不同回合按 gap 分 `idle_expiry` /
  `new_turn_cold`；同回合其余 → `unknown`；cached 未降 →
  `dilution`；阈值 `MIN_PREV_HIT_RATE=0.9`、`MIN_CACHED_DROP_TOKENS=20_000`、
  `MIN_HIT_RATE_DROP=0.30`、`IDLE_EXPIRY_MS=5min`）。
- 关联文档：
  [`prototype-absorption-2027-01-02.md`](prototype-absorption-2027-01-02.md)（§5 八项评估 + D1–D9 设计）、
  [`tool-output-source-pruning-survey-2027-01-02.md`](tool-output-source-pruning-survey-2027-01-02.md)（工具结果源头裁剪同类设计调研与对照）、
  [`../cache-strategy-port/README.md`](../cache-strategy-port/README.md)、
  [`../cache-strategy-port/ledger-cache-breaks-2026-12-27.md`](../cache-strategy-port/ledger-cache-breaks-2026-12-27.md)（§5.1–§5.2 修复审计）、
  [`../compaction-handoff-2026-12-13.md`](../compaction-handoff-2026-12-13.md)、
  [`../token-economy-port/p1-observation-2026-11-26.md`](../token-economy-port/p1-observation-2026-11-26.md)、
  [`../token-economy-port/replay-diet-2026-11-21.md`](../token-economy-port/replay-diet-2026-11-21.md)、
  [`../oppi-pi-rich-adoption-2027-01.md`](../oppi-pi-rich-adoption-2027-01.md)、
  [`../async-compaction-absorption-2026-12/README.md`](../async-compaction-absorption-2026-12/README.md)、
  [`../minimax-code-2026-12/README.md`](../minimax-code-2026-12/README.md)。
