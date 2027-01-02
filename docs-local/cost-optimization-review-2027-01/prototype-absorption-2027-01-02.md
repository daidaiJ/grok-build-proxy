# 对照原型吸收评估与推荐优化项设计（2027-01-02）

> **状态：只读评估与设计建议，无代码/配置改动。**
> 基线：本目录 [`README.md`](README.md)（2027-01-02 15:18 快照）；账本复核（`model-usage.jsonl`，2027-01-02 17:20 快照，按 17:20:00 截断去重后 21,761 行；活跃会话仍在写入，绝对数相对 15:18 快照约 +2%，结论方向不变）。
> **定价口径（2027-01-02 17:30 复核）**：DeepSeek V4.1 Flash（`deepseek-flash`，1214）官方低峰为未命中 `$0.15/M`、缓存读 `$0.003/M`、输出 `$0.60/M`；工作日北京时间 09:00–12:00、14:00–18:00 为高峰，全部翻倍为 `$0.30/$0.006/$1.20`（周末/法定节假日全天低峰）；本地 `prices.cache`（`provider_id=deepseek`、openrouter、tencent/volcengine）与官方一致，alibaba/vertex 报 `$0.30/$1.20/$0.006`。此前 ROI 沿用仓库口径缓存读 `$0.03/M`，相对官方低峰高估 **10 倍**；以下 §0.1 已按官方价重算，旧口径仅留作对照。
> 原型快照（只读源码/文档）：
> - MiniMax Code `v0.9.4`（release 2026-12-30，commit `209a50bf5546ee2afa9bf7041a9bf1f324451438`，同步 0.9.0–0.9.4；详见 [`../minimax-code-2026-12/README.md`](../minimax-code-2026-12/README.md) §7）
> - ZCode compact 规格：`docs/superpowers/specs/2026-06-26-compact-disable-thinking-flag.md`、`apps/zcode-cli/docs/design/v2/compact/README.md`
> - OpenCode `v2.7.0`（2026-12-29 release notes）
> - Pi / Pi Roam `earendil-works/pi` main `fb582c9f`（2027-01-01；最新 release `v1.12.0` 2026-12-25；详见 [`../cross-device-protocol-2026-12/README.md`](../cross-device-protocol-2026-12/README.md)）
>
> 关联：[`../minimax-code-2026-12/README.md`](../minimax-code-2026-12/README.md)、
> [`../async-compaction-absorption-2026-12/README.md`](../async-compaction-absorption-2026-12/README.md)、
> [`../minimax-harness-efficiency-2026-12/README.md`](../minimax-harness-efficiency-2026-12/README.md)、
> [`../cross-device-protocol-2026-12/README.md`](../cross-device-protocol-2026-12/README.md)、
> [`../agentic-loop-token-cost-2026-11/README.md`](../agentic-loop-token-cost-2026-11/README.md)、
> [`../cache-strategy-port/ledger-cache-breaks-2026-12-27.md`](../cache-strategy-port/ledger-cache-breaks-2026-12-27.md)、
> [`tool-output-source-pruning-survey-2027-01-02.md`](tool-output-source-pruning-survey-2027-01-02.md)（工具结果源头裁剪同类设计调研与主对照选型）。

## 0. 结论

1. **压缩时思考深度调整可以吸收，优先级排在第二梯队（P2，opt-in）。** 原型有直接机制：ZCode 用
   `ENABLE_COMPACT_SUMMARY_THINKING` 控制 compact summary 是否继承 reasoning/thinking；MiniMax
   `compaction.modelThinking` 给专用压缩模型单独设 effort，并在受管模型不支持该档位时回退模型默认并记日志；
   MiniMax/Pi 都把压缩请求的 thinking level 纳入快照或请求形状。本仓当前压缩请求显式继承主请求
   `reasoning_effort`（`session_compact.rs:536/653/809`，v1.0.108 为缓存对齐而加）。账本复核显示压缩请求的
   reasoning 占压缩输出 31.3%（全窗口 571,344 / 1,826,346 tokens，约 `$0.343`；post-108 32 次中 70,851 / 230,991，约 `$0.043`），即使把压缩思考降到零，占 post-108 官方口径总成本 `$5.37` 约 0.8%（全窗口约 1.0%）。**它的主要价值是压缩延迟（post-108 中位 45.5s）和避免 thinking 耗尽共享输出预算，省钱贡献有限。**
2. **最值得从原型吸收的是面向“结构性新增”的机制**：§5 第 1 项中工具结果累计占主 prompt 47.0%、
   reasoningReplay 占 19.3%，结构性新增首 miss `$6.93`（全用途总成本约 20%），后续缓存读 `$7.54`
   （约 1.09× 首 miss；官方价下生命周期合计约 `$14.47`）；主请求 reasoning 输出 `$7.45`
   （占全用途总成本 22.0%）。对应可吸收：MiniMax v0.9.4 的重建预算 shares（recentTurns 55%、summary 12% 且 15k 封顶）、请求体字节
   预准入与压缩失败码、固定预算 MCP 目录与压缩后携带；dsh/ZCode 的零模型结果裁剪与冷窗口/压力分界；
   Pi Roam 的 handoff 后检索原文；OpenCode v2.7.0 的压缩 checkpoint 保留子代理/运行中 job。
3. **§5 其余项**：Restored Files 应并入统一重建预算并收紧（P2 护栏，官方价下增本约 `+$0.05`）；
   **replay diet 修正为热缓存默认不裁剪（保持 `false`）**：裁剪已缓存旧 reasoning 的一次性断崖为
   `S×$0.147/M`，摊平需 `N≈49×S/R` 次后续调用（200k prompt 裁 20k、后缀 180k 需约 441 次；账本平均
   剩余仅约 54 次），多数场景净亏；仅允许在压缩重写点、确认缓存过期或严格摊平证明后触发。若要从源头
   不回放 reasoning（新思考从未入缓存，前缀自洽、无断崖），需单列质量/协议门禁验证，不能与热裁剪混为一谈。
   冷窗口 microcompact 在官方价下节省约为旧口径的 1/10，且只有确认缓存过期才安全（P3）；`unknown` 的
   P3 定位原型无直接解法，加响应 request-id、前缀指纹与同回合 `gap≥5min` 的 `idle_like` 分类（P2 小改）。
4. **推荐落地顺序（2027-01-02 官方定价复核修正，详见 §0.1）**：D3a（工具结果源头/上下文占用裁剪，
   不改已缓存前缀；全生命周期池约 `$8.3`，每削 10% 约 `$0.83`）→ D4（推理输出降档：reasoning 输出
   `$7.45`，占全用途 22%；20% 降幅约 `$1.5`，若回放同步下降最多约 `$2.1`，须先过质量门禁）→
   D2/D7/D5/D1（护栏、失败码、`unknown` 观测、压缩思考档位）→ D8/D9（条件项）。**D3b 热缓存裁剪旧
   reasoning 撤回原 P0/P1**：官方价下缓存读仅 `$0.003/M`，一次性断崖 `S×$0.147/M`，摊平需
   `N≈49×S/R` 次后续调用，典型场景净亏。

### §5 待优化项逐项评估

| §5 项 | 可吸收原型 | 本仓现状（锚点） | 量化判断 | 建议 |
|---|---|---|---|---|
| 1 削减结构性新增（最大杠杆） | MiniMax 0.9.4 重建 shares / `toolResultCompaction` 64 KiB、MCP 32 KiB / MCP 披露目录与压缩后携带；ZCode 每工具预算、冷窗口与压力 microcompact；dsh pruner（8 KiB 头 4 KiB/尾 1 KiB）；OpenCode 2.7 Code Mode `fetch`、history 缓存；Pi Roam handoff+历史检索 | 工具结果 47.0%、reasoningReplay 19.3%；主输出 reasoning 61.8% / `$7.45`（全用途 22.0%）；已有 codemode、v1.0.109 输出整形、read ledger 回补（仅识别历史 stub，未生成去重结果）、`pruning`/`replay_diet` 开关（当前都关）；请求构建期 prune 已有但每请求触发会改前缀 | growth 首 miss `$6.93`（全用途 20.4%）、后续缓存读 `$7.54`；reasoning 输出 `$7.45`；压缩思考 `$0.343` | **P0/P1**：D3a 工具结果源头裁剪优先；D4 质量门禁后评估；D3b 热裁剪撤回（断崖 `N≈49×S/R`）；D2 护栏（见 §0.1） |
| 2 `unknown` P3 定位（7.44M，`$1.12`） | 原型无直解；原型价值在观测纪律（MiniMax 失败码/诊断、请求 ID） | `cache_break.rs` 同回合一律 `unknown`；`IDLE_EXPIRY_MS=5min` 只在 `!same_turn` 判 `idle_expiry` | 9 次同回合 `gap≥5min` 占 1.42M，可先重分类 | **P2 小**：D5 加响应头/请求 ID、前缀指纹、`idle_like`；不加重试 |
| 3 Restored Files 收紧（官方价约 +`$0.05`；旧口径 +`$0.322` / +1.42%） | MiniMax 重建 shares 与 summary 封顶；ZCode artifact/reference 按需读取；Pi Roam 上下文按需检索 | `read_ledger.rs`：5 文件 / 单文件 5k / 总 50k / 2000 行；`compaction_utils.rs` 摘要帽 21k–32k 与 relay anchor 各自为政 | 中位 +3k tokens/次、p90 7.7k、max 14k；覆盖 2,905 次主调用 | **P2（护栏）**：D2 纳入统一 `B`（初始 15% ≈ 3.75k tokens）+ 引用降级；直接金额 `<$0.1` |
| 4 replay diet 拍板（配置 `false`） | ZCode `time-based`（60min）与 `pressure-based`（`min(0.9×阈值, 阈值−2k)`）分界；MiniMax 0.9.4 shares 向 recentTurns 倾斜 | `replay_diet=false` 只关热路径 `maybe_apply_replay_diet`；冷窗口 `idle_microcompact`（`[compaction] idle_microcompact` 默认开）独立运行；热路径要求 20 calls / 200k / 回收 ≥64k | 旧 reasoning 毛池 `$2.8`（旧口径 `$20.3`）；热裁剪 200k/20k、S=180k 需 441 次回本，平均剩余约 54 次；历史 A/B 的 -9.3~-27% 按旧 `$0.03` 口径估算 | **保持 `false`（撤回原 P0/P1 上调）**：热缓存默认不裁；仅压缩重写点/确认过期/严格摊平 `N>49×S/R`；源头不回放另做质量门禁 |
| 5 压缩链路仅监控（命中 99.1%） | MiniMax 失败码/`compact_failure_total`、`request_too_large` 合成 413、官方压缩模型回退；OpenCode 2.7 checkpoint 保留子代理/运行中 job | v1.0.108+ 压缩未命中 103,706（约 `$0.016`）；`compaction.rs` 已有 window-squeeze 一次收缩重试；`session_compact.rs` 显式对齐 effort | 压缩全用途 `$2.51/258 次`；post-108 `$0.182/32 次`；reasoning `$0.343` / post-108 `$0.043` | **P2**：D7 失败码/指标 + 字节预准入；D1 可选降档（省钱上限 `$0.343`） |
| 6 冷窗口 microcompact 门控（9 skipped/0 fired） | ZCode 时间/压力分界；fork 已有 `ColdWindowDietPolicy`（60k / 回收 8k / 330s） | 9 次跳过：7 `queued_prompts_during_wait`、1 `below_min_prompt_tokens`、1 `recently_compacted`；代码中 `wait_for_busy`/队列/outstanding tasks 都会跳过 | 单次回收 ~86k–128k；官方价历史净省约 `$0.05/3 次`（旧口径 `$0.47`），且须确认缓存已过期 | **P3**：先验证 provider TTL；确认过期后才延迟触发 |
| 7 低优先/可接受损耗 | — | 块对齐尾差 2.56M、冷启动 1.57M、idle/new turn 1.0M、sidecar 0.85M | 合计约 6M（总未命中 8.5%） | 维持不追；sidecar 可随 D1 模式给 title/recap 降 effort（可选） |
| 8 v1.0.109 验证待续 | — | 1 天数据，toolResult 占比降 9.8pp、单次成本持平 | 数据不足 | 继续观察；与 D3/D4 指标同口径 |

## 0.1 收益（ROI）复核：按官方定价重算，未命中与缓存读成本相当（2027-01-02 17:20 快照）

> 数据：`model-usage.jsonl` 按本目录 README §1 去重、按 17:20:00 截断后 21,761 行（主请求 21,240 次；活跃会话仍在写入）。单价采用 2027-01-02 核对的 DeepSeek V4.1 Flash（`deepseek-flash`，1214）官方低峰价：未命中 `$0.15/M`、缓存读 `$0.003/M`、输出 `$0.60/M`；高峰（工作日北京时间 09:00–12:00、14:00–18:00）全部翻倍为 `$0.30/$0.006/$1.20`，周末/法定节假日全天低峰。本地 `prices.cache` 的 deepseek/openrouter/tencent/volcengine 条目与官方一致，alibaba/vertex 为 `$0.30/$1.20/$0.006`。此前版本沿用仓库口径缓存读 `$0.03/M`，相对官方低峰高估 **10 倍**；以下全部按官方价重算，旧口径仅作对照。
> 时段影响：本窗口 99.3% 的 prompt tokens 落在低峰（高峰仅 0.7%），按峰谷分段计价全用途 `$34.24`，与平坦低峰 `$33.92` 只差 0.9%，下文统一用平坦低峰。若 relay 实际按双倍价（等同 alibaba/vertex 或官方高峰价）计费，金额整体 ×2，比例不变；具体账单仍以 relay 价目为准。

### 1) 成本结构：未命中输入约占三分之一

全用途总成本 **`$33.92`**（主请求 `$31.26`、压缩 `$2.51`、title/other/recap `$0.15`；主请求旧口径 `$119.31`）。构成：

| 项 | tokens | 官方低峰成本 | 占全用途 | 说明 |
|---|---:|---:|---:|---|
| 未命中输入（全部） | 72.29M | `$10.84` | 32.0% | 仅占 prompt 的约 2.1%，但单价为缓存读 50 倍 |
| 缓存读（全部） | 3,299.3M | `$9.90` | 29.2% | 98% 的 token 走缓存读 |
| 输出（全部） | 21.96M | `$13.18` | 38.9% | 其中 reasoning 输出 13.02M / `$7.81`（全用途 22.0%）；主请求 reasoning `$7.45`（占主请求 23.8%） |

主请求内部：未命中 `$9.41`（30.1%）、缓存读 `$9.78`（31.3%）、输出 `$12.06`（38.6%）。**未命中与缓存读的总成本几乎相等**：缓存读承载 98% 的 token，但单价只有 1/50；任何前缀断开/新增未命中的边际成本都远高于同量缓存读。

### 2) 结构性新增的分解与生命周期

主请求结构性新增（`growth = min(max(0, prompt_i − prompt_{i−1}), uncached_i)`）46.20M tokens / 首 miss `$6.93`：

| 来源 | 首 miss tokens | 首 miss 成本（占 growth） | 在 prompt 中的累计占比 / 后续缓存读池（估算） | 全生命周期池（首 miss + 后续缓存） | 可动性 |
|---|---:|---:|---:|---:|---|
| 工具结果 `toolResult` | 26.59M | `$3.99`（57.5%） | 47.0% / 后续缓存读约 `$4.34` | **约 `$8.3`** | 高：源头整形/裁剪/codemode（在结果进入历史前处理，不重写已缓存前缀） |
| 旧 reasoning 回放 `reasoningReplay` | 9.01M | `$1.35`（19.5%） | 19.3% / 后续缓存读约 `$1.47` | **约 `$2.8`** | 热缓存下不可动（见 §3）；仅冷/压缩重写点或源头策略可选 |
| 其他（用户/助手/工具调用参数/系统等） | 10.60M | `$1.59`（22.9%） | 33.7% / 后续缓存 `$1.73`（含静态前缀，大多不可动） | 约 `$3.3`（大多不可动） | 低 |
| **结构性新增合计** | **46.20M** | **`$6.93`** | — | **约 `$14.5`** | — |

- **后续缓存读放大只有约 1.09× 首 miss**：按 growth 加权、到下一次 prompt 回落前平均约 54.4 次后续调用；每个新增 token 的生命周期输入成本 `$0.15 + 54.4×$0.003 = $0.313/M`，约首 miss 的 **2.09 倍**（其中后续缓存读约 1.09 倍）。此前“9–10 倍”是 `$0.03` 口径的结论，官方价下不成立。
- **工具结果**：每削 10% 生命周期成本约省 10%×`$8.3` ≈ **`$0.83`**（全用途总成本 2.5%）；其中首 miss 约 `$0.40`、后续缓存读约 `$0.43`。post-109 窗口主请求成本 `$3.31`（旧口径 `$11.70`），工具结果占累计 prompt 42.5%，对应池约 `$0.6–1.0`。
- **旧 reasoning 回放**：毛池 `$2.8`，但裁已经入缓存的旧 reasoning 需要重写前缀，一次性断崖可能大于节省（见 §3）；不能按毛池线性估算。
- 其他金额：压缩链路全用途 `$2.51`/258 次（post-108 `$0.182`/32 次）；Restored Files 增本按官方价折算约 `+$0.05`（原 `$0.322` 是 `$0.03` 口径）；冷窗口 microcompact 历史净省按官方价缩至约 `$0.05`/3 次（原 `$0.47`）；`unknown` 未命中仍为 `$1.12`（全用途 3.3%）。

### 3) 为什么热缓存裁剪旧 reasoning 会亏

设从已缓存前缀中删除 `R` 个旧 reasoning tokens，删除点之后的缓存后缀为 `S` tokens：

- 一次性断崖：`S × (input − cache_read) = S × $0.147/M`（低峰；高峰同比例放大）；
- 后续每次节省：`R × cache_read = R × $0.003/M`；
- 回本所需后续调用数：`N ≈ S×0.147 / (R×0.003) = 49×S/R`。

例：200k prompt 中裁掉 20k 旧 reasoning（删除点后仍有 `S=180k`），需 `49×9=441` 次后续调用才回本；即使裁剪靠近尾部（`S=20k`）也需 49 次。账本按 growth 加权的平均剩余调用仅约 54 次，且多数旧 reasoning 裁剪的 `S` 远大于 `R`，因此**热缓存下裁剪已缓存旧 reasoning 大概率净亏**。因此：

- 保持 `[compaction] replay_diet = false`，不启用任何热路径前缀改写；
- 只有三种情况可能做：① 压缩本身要重写前缀的时点（旧历史自然不进摘要/重建）；② 确认缓存已过期（不能只凭 5 分钟 idle 假设，需核对 provider TTL 或改写后 `cached_prompt_tokens`）；③ 严格证明 `remaining_calls_lower_bound > 49×S/R` 的超长回合；
- 若要“不回放 reasoning”，必须区分**从源头就不写入历史**（新思考从未进入缓存，前缀自洽、无断崖）与**事后从缓存历史中删除**（有断崖）。前者会改变模型可见思考与协议形状，需单独做质量/兼容性门禁，不能当作安全优化直接上。

### 4) 候选动作的 ROI 与优先级修正

| 动作 | 目标池（全窗口/折算） | 现实捕获情景 | 预计节省 | 成本与风险 | 修正后优先级 |
|---|---|---|---:|---|---|
| **D3a 工具结果源头/上下文占用裁剪**（每工具上限、MCP 头尾、codemode 折叠、摘要/指针；在进入历史前处理） | 工具结果生命周期约 `$8.3`；post-109 约 `$0.6–1.0` | 每削 10% 计；先以 5–10% 增量验证 | 每 10% ≈ `$0.83`（全用途 2.5%）；5–10% ≈ `$0.42–0.83` | 中：工具结果过短会诱发重读/重跑，需同时看重复读率与任务成功率 | **P0/P1（第一优先，唯一无断崖的主池）** |
| **D4 推理输出降档/分档**（子代理与机械任务先路由；主回合需质量非劣效） | reasoning 输出 `$7.45`（主请求 23.8%）；若回放同步减少，再影响 reasoningReplay `$2.8` | 降 20% 且质量不变 | 输出省 `$1.49`；回放同步降约再省 `$0.56`；合计 ≤`$2.1`（全用途约 6%） | 高：影响思考质量，可能增加纠正/重试 | **P1/P2 条件**（先量测与子代理路由） |
| **D3b 热缓存裁剪旧 reasoning（启用/扩展 replay_diet）** | 毛池 `$2.8`，但断崖 `S×$0.147/M` | 200k/20k、S=180k 需 441 次回本；平均剩余约 54 次 | 多数为负；仅超长回合 `N>49×S/R` 才正 | 高：直接降缓存命中、推高成本 | **撤回 P0/P1；保持关闭（P3 条件）** |
| **D2 统一重建预算 + Restored Files 收紧** | Restored 增本约 `$0.05` + 压缩后上下文护栏 | 收紧 restored 至 B 的 15% | 直接 `<$0.1` | 低：护栏价值大于省钱 | **P2（护栏）** |
| **D3 压缩后重建确定性 prune + 热窗口摊平检查** | 压缩全用途 `$2.51`（post-108 `$0.182`）；提前裁剪压缩输入会打碎压缩请求自身缓存 | 只有压缩后重建或确认缓存已冷才安全 | 直接约 `$0.1–0.5` 的护栏收益 | 中：不要在压缩请求前热裁剪；摊平检查可复用 | **P2/P3** |
| **D1 压缩思考档位** | 压缩 reasoning 输出全窗口 `$0.343`（全用途 1.0%）；post-108 `$0.043`（0.8%） | 清零也只是此上限 | ≤`$0.34` | 低-中：opt-in，主要买延迟与防输出耗尽 | **P2（体验项）** |
| **D5 `unknown` 观测 + `idle_like`** | `unknown` 未命中 `$1.12`（全用途 3.3%，观测空间） | 无直接保证 | 观测后由 relay 侧决定 | 低：只加日志字段，不改请求 | **P2 小** |
| **D6 冷窗口 microcompact 延迟触发** | 历史净省约 `$0.05`/3 次；仅确认过期才无断崖 | 每次净省 `$0.01–0.02` | 最多约 `$0.1–0.2` | 中：若缓存仍热会引入断崖 | **P3**（先验证 TTL） |
| **D7 失败码/字节预准入/状态保留** | 压缩链路可靠性（无直接节省） | 避免 413/失败重试 | 保险项 | 低：日志与预检 | **P2** |
| **D8 MCP 固定目录 + 压缩后携带** | 2k 目录每次携带，21,240 次 ×2k ≈ 42.5M tokens × `$0.003` ≈ **+`$0.13`** 成本；收益是减少 `search_tool`/工具名错误 | 视 MCP 使用频率（此前约 4.8%） | 需覆盖新增目录成本 | 中：默认关，按 MCP workload 与错误率开启 | **P3** |
| **D9 专用压缩模型** | 压缩全用途 `$2.51`（post-108 `$0.182`），热缓存命中 99.1% | 热缓存切模型会丢前缀命中 | 当前无正收益 | 低：条件项 | **P3 条件** |

> 说明：上表金额按“假设裁剪比例线性作用于对应累计 token”估算，属于量级判断；实际收益以 A/B 的重复读率、任务成功率与账本 `purpose=main` 成本为准。D3a 减少的是**进入历史前的 token**（首 miss 与后续缓存读同降、无前缀断崖）；D3b 热裁剪会先付断崖，必须做摊平检查。D2/D3 压缩链、D1、D6 的直接金额都很小，价值在质量护栏、延迟与稳定性。

### 5) 对用户前提的回应

- “结构性新增 `$6.73` 是未命中大头”：正确，但机制要更新——官方价下主请求结构性新增首 miss `$6.93`，占全用途 20.4%；未命中输入整体占全用途 32.0%，略高于缓存读的 29.2%。首 miss 后的未来缓存读约 `$7.54`（约 1.09× 首 miss），生命周期合计 `$14.47`（约 2.09×），不是此前 `$0.03` 口径的 9–10 倍。
- “推理输出大部分没法降低”：正确。主请求 reasoning 输出 `$7.45` 占全用途 22.0%，比旧口径下的 6.1% 高很多；D4 的相对 ROI 上升，但仍是质量约束项，只在子代理/机械任务路由与质量非劣效 A/B 通过后考虑主回合降档。
- “裁剪推理会导致缓存命中降低啊，成本反而上升了”：正确。热缓存下删除已缓存旧 reasoning 的一次性断崖是 `S×$0.147/M`，回本需 `N≈49×S/R` 次后续调用；200k prompt 裁 20k、S=180k 需约 441 次，平均剩余仅约 54 次。**撤回上一版把 D3b 上调 P0/P1 的结论**，`replay_diet` 保持关闭。
- 最值得立即做的是：**D3a 工具结果源头裁剪**（测每 10% 回收与重读率）；**D4** 先做量测/子代理路由，质量门禁后再谈主回合降档；压缩链路的 D1/D2/D3/D6 以护栏/体验为主，不与 D3a 争优先级。

## 1. 压缩时思考深度调整（用户示例项）

### 1.1 原型怎么做的

- **ZCode**（`docs/superpowers/specs/2026-06-26-compact-disable-thinking-flag.md`）：
  `ENABLE_COMPACT_SUMMARY_THINKING` 是 compact summary 请求的独立开关，默认 `true` 继承当前
  `modelProviderOptions` 的 reasoning/thinking；设为 `false` 时只禁用 compact summary 的继承
  provider options，普通对话、subagent、标题生成不受影响。Anthropic fixed thinking 与可见输出仍共享
  compact 本次请求的总预算，由 adapter 在请求内限制 oversized thinking，不修改主对话配置。
  compact v2 设计另规定：摘要请求只跑一轮、工具调用不执行、按 `<summary>` 选出并清洗摘要块、
  空摘要按失败归一化；摘要提示词可要求先写内部分析，但进入 post-compact 上下文的只有清洗后的摘要。
- **MiniMax Code**（`compaction-config.ts`、`compaction-model-source.ts`、`checkpoint-provider.ts`）：
  - 配置 `compaction.model` + `modelVariant` / `modelThinking: { effort }`，`modelMode`
    `off | cache_expired | always`，`defaultCacheTtlSeconds` 默认 3600，`requestShape`
    `shared_prefix | isolated`；`modelThinking` 只在配置了专用压缩模型时生效。
  - 缓存感知选择：`cache_expired` 下，只有请求本来就是 isolated、缓存已过期、最近一条 assistant
    来自其他模型、或从未发过请求时才切到专用压缩模型；热缓存继续用 Turn 模型走共享前缀。
  - 0.9.4 加固：官方压缩模型（`minimax/*`、`minimax_api_key/*`）在 `prepare` 前置检查可用性与凭据，
    不可用直接失败为 `COMPACTION_MODEL_UNAVAILABLE`；只有安装器初始写入且用户未改过的官方模型在缺少
    凭据时才会静默退回 Turn 模型（日志 `compaction_official_model_skipped`）；受管模型不支持配置的
    variant/thinking 档位时退回模型默认档并记 `compaction_model_level_fallback`。
  - 请求层面：Turn 模型做压缩时继承 Turn 的 `thinkingLevel`（`reasoning` 仅在
    `model.reasoning && thinkingLevel !== 'off'` 时传给 stream）；checkpoint 返回 `length` 且无
    checkpoint 文本时归一化为 `output_exhausted`（思考耗尽共享输出预算）并沿候选阶梯收缩重试；
    该逻辑在 0.8.5 已有，0.9.4 保留并纳入稳定失败码统计。
- **Pi / OpenCode**：Pi 的异步压缩快照把 `thinkingLevel` 列入快照字段，采用校验要求它仍一致；
  Pi Roam 在 handoff/压缩后通过 context tools 按需检索原文，提示模型找回被移出上下文的细节。
  OpenCode v2.7.0 修复 Anthropic cache-breakpoint/effort、把 prompt-cache warming 限制在显式缓存模型，
  并在 compaction checkpoint 中保留子代理和运行中的 job。

### 1.2 本仓现状与账本量化

- **现状（v1.0.109）**：压缩请求由 `session/compaction.rs` 取会话 sampling config，调用
  `generate_session_compact`；`session/helpers/session_compact.rs` 在 chat_completions（536）、
  responses（653）、messages（809）三处显式 `reasoning_effort = sampling_config.reasoning_effort`，
  与主请求同 effort，以保持请求形状/前缀缓存对齐；单测
  `session_compact_reasoning_effort_tests.rs` 覆盖三种 backend 且覆盖“未设置时省略”。
  压缩没有独立 effort/model 配置；`SummaryClient` 只服务 persistence/title/recap 等辅助路径，
  压缩不走它。已有保护：`compaction.rs` 的 `EmptyResponse` 在 `window_squeeze_shrink_needed`
  成立时把输入收窄一次再试（thinking-only/length 的空摘要归入此路径）；`compaction_utils.rs`
  摘要预算取 `min(max_output, max(21k, 8%×window))`，`cap_compaction_summary` 做头尾硬帽。
- **账本复核（17:20 截断去重 21,761 行；官方低峰价）**：

| 范围 | 调用 | 输出 tokens | reasoning tokens | reasoning 占输出 | reasoning 成本（$0.6/M） |
|---|---:|---:|---:|---:|---:|
| compaction 全窗口 | 258 | 1,826,346 | 571,344 | 31.3% | $0.343 |
| compaction post-108 | 32 | 230,991 | 70,851 | 30.7% | $0.043 |
| main 全窗口 | 21,240 | 20,105,980 | 12,422,805 | 61.8% | $7.454 |
| main post-108 | 3,104 | 3,888,042 | 2,394,423 | 61.6% | $1.437 |

  post-108 压缩未命中输入 103,706（约 `$0.016`），耗时中位 45.5s；压缩链路缓存命中保持 99.1%，压缩全成本 `$0.182`/32 次（全窗口 `$2.51`/258 次）。
  结论：压缩思考降档的**直接费用上限**约为每 32 次 `$0.043`（占 post-108 官方口径总成本 `$5.37` 的约 0.8%），把全窗口压缩思考清零也只省 `$0.343`（全用途 1.0%）。压缩耗时中位数 45.5s
  与“思考占用共享输出预算导致 `length`/空摘要”是更实际的收益点；摘要质量直接影响后续多轮，降档有风险。

### 1.3 推荐设计 D1（P2，opt-in）：`[compaction] reasoning_effort`

**配置**

```toml
[compaction]
reasoning_effort = "inherit"   # inherit | none | minimal | low | medium | high | xhigh | max
```

- 默认 `inherit`（保持现状：继承主请求 effort）；`none` 表示压缩请求显式关闭 reasoning
  （映射 `ReasoningEffort::None`）；其余值来自现有 `ReasoningEffort` 枚举（`xai-grok-sampling-types`）。
- 解析放在 `crates/codegen/xai-grok-shell/src/util/config/resolve/compaction.rs`，新增
  `resolve_compaction_reasoning_effort() -> CompactionEffort`（`Inherit` 或
  `ReasoningEffort`），不改变主会话 `sampling_config`。

**落点**

- 只改压缩请求：`session/compaction.rs` 组装压缩配置时构造浅拷贝 `compaction_sampling_config`，把
  `reasoning_effort` 替换为 override 值（`inherit` 时保持原值），传给内联/手动/prefire 的
  所有 `generate_session_compact` 调用，确保同一压缩代次内请求形状一致。
- 三处 backend 仍统一走该配置；不修改 `SummaryClient`、title、recap、主回合采样，避免影响前缀和
  其他请求形状。可选后续：把同一模式扩展到 title/recap（sidecar 0.85M 未命中，`$0.13`）。
- 前缀缓存约束：`chat_completions`（当前 `relay/deepseek-flash`）的 prompt 缓存按 token 前缀，
  改 effort 不改变 messages/tools 前缀；仍保留 `prompt_cache_key`、单 pass 优先和正文历史原样。
  `responses` 携带加密 reasoning、`messages` 带签名 thinking 时，effort/thinking 配置变化可能
  影响验签或请求形状；第一版仅对 `chat_completions` 生效，另外两种 backend 需先加回归验证
  （不出现 `reasoning_reset` 之外的 400、缓存命中不降）再放开，或继续返回 `inherit`。
- 可观测：在 `shell.compaction.completed` / 失败日志补 `reasoning_effort_source`（inherit/override）、
  `effective_reasoning_effort`、`stop_reason`（区分 `length` 空文本）、`empty_response_retries`、
  `window_squeeze_attempted`、`summary_capped`；账本已有 `purpose=compaction` 的 `reasoningTokens`。
- 保护：沿用现有 window-squeeze 重试；参考 MiniMax，把“`length` 且摘要文本为空”显式归一化到
  同一收缩/重试路径并记事件，避免把思考耗尽误报为普通空响应。

**灰度与验收**

1. 先只落配置解析与日志（默认 `inherit`，请求字节零变化），用现有账本回算“若降档可省多少”并观察
   压缩 `reasoningTokens`、耗时、`length`/空摘要重试、`summary_capped`、`compaction_failed`。
2. 在单会话/单模型 opt-in `reasoning_effort = "low"` 或 `"medium"`，与 `inherit` 对比：
   - 压缩请求 `cached_prompt_tokens / prompt_tokens` 维持 ~99.1%，不出现新的低命中；
   - `EmptyResponse`/window-squeeze/压缩失败次数不升，`summary_capped` 不升；
   - 压缩耗时中位数下降；压缩后重复读文件/重复命令、下一轮用户纠正次数不升。
3. 收益按 `$0.043/32 次` 量级评估（全窗口上限 `$0.343`），**不把它计入主要省钱项**；若验证发现摘要质量波动，保持
   `inherit` 或用更高档位而非 `none`。

## 2. 推荐优化项设计

### D2（P2，护栏）：统一 post-compaction 重建预算 + 有界 raw recent tail + Restored Files 收紧

**原型依据**：MiniMax v0.9.4 `provider-budget.ts` 把段重建预算 `B` 的 shares 改为
`recentTurns 55% / summary 12% / ledger 12% / userWords 8% / spaces 8% / status 5%`；
`B ≥ 10k` 时 summary 与 ledger 各保底 `2,500`（缺口从 recentTurns 扣），summary 超 `15,000` 的部分
回补 recentTurns；`B = min(0.2 × softLine, 25_000)`、`softLine = 0.6 × (window - min(maxOutput, window/4))`
不变。与本仓 [`../async-compaction-absorption-2026-12/README.md`](../async-compaction-absorption-2026-12/README.md)
§4.2/§4.3 的方向一致，0.9.4 的新份额提供了“预算更多给近期原始上下文、摘要保持有界”的实证。

**设计**

1. **统一预算 `B`**（400k 窗口、maxOutput 64k 时 `E=336k`，`softLine=201.6k`，`B=25k`；不修改用户
   72% 自动压缩阈值）：
   - `summary/handoff 25%`（≈6.25k tokens，保留现有 `cap_compaction_summary` 作为硬帽，正常 4–8k 字符
     交接卡远低于此）；
   - `raw recent tail 30%`（≈7.5k；未启用时作为余量或给 restored/reminders）；
   - `relay anchor + last query 15%`（现有最多 24 条 / 24k 字符 ≈6k 需纳入并设上限）；
   - `restored files / read ledger 15%`（≈3.75k）；
   - `state reminders（todos、后台任务、MCP、codemode store 等）15%`；
   - `fixed prefix`（system/tools/user_info/AGENTS）单独计量；未用份额可在相邻段回补，但
     `tokens_after ≤ fixed_prefix + B`。
2. **Restored Files 收紧**（§5 第 3 项）：把 `read_ledger.rs` 的 `MAX_RESTORE_TOTAL_TOKENS`（当前 50k）
   接入 `B` 的 15% 份额（初始 ≈3.75k，可按观测调），单文件仍 ≤5k，超出份额的文件改为路径 + 行数/大小
   引用提示（按需再用 `read_file`）；优先恢复最近被 Read/Write/Edit 且仍存在的文件；跳过 unchanged
   stub 与超大文件。验收：restored tokens 中位 ≤3k、max 不超份额；官方价下增本约 `$0.05`（旧口径 +1.42%）明显下降；压缩后重复
   读文件不升。
3. **有界 raw recent tail**（前置条件与压缩后形状）：`CompactionStateContext::for_compaction()` 当前在
   `compaction_utils.rs:943-953` 把 `recent_messages` 置空；按 async 文档 §4.3 增加 `[compaction]
   raw_tail_percent`（默认 0=现状），保留完整最近的 turn（tool call/result 成组、去掉 thinking/图片按
   现有规则、与 relay anchor 去重），最后 turn 超额时退化为“用户消息 + 最后可见文本”，再超用头尾预览 +
   指针；保留 user 消息源字节/身份；继续通过 `sanitize_compacted_history` /
   `validate_compacted_history` 与形状单测。
4. **观测/验收**：`shell.compaction.completed` 输出 `tokens_after`、各段 tokens、`budget_tokens`、
   `budget_over`、`raw_tail_tokens`、`restored_tokens`；连续 5 代压缩 `tokens_after ≤ fixed_prefix + B`；
   正常 `summary_capped=false`；压缩后不立刻再次触发自动压缩；A/B 看重复读/重复命令与用户纠正。

### D3（P2/P3）：事件驱动的确定性裁剪（压缩后重建 / 冷窗口 / 摊平检查）

**原型依据**：dsh `compaction-tool-result-pruner` 只在 compaction 触发后运行，超过 8,192 字符的结果
换成 `head 4,096 + marker + tail 1,024`，零模型调用，压力降到阈值以下就跳过摘要；MiniMax 桌面两级
压缩先把旧的 >256 KiB 工具输出转存本地文件、原位置留路径回执，再对仍超水位线的历史做摘要；
ZCode microcompact 分 time-based（idle 60min，缓存已冷）与 pressure-based（`min(0.9×autoThreshold,
autoThreshold−2,000)`），保留最近 5 个结果、最小节省 256 tokens，原始 transcript/artifact 不删。

**本仓现状**：已有 `[compaction.pruning]`（`keep_last_n_turns=3`、`soft_trim_threshold=4000` 字符、
`head/tail=1500`、`hard_clear_age_turns=10`），在请求构建期 `should_prune`（tokens > 50% window）应用；
支持 `prune_mode = "append"`（非 Messages）以追加失效标记代替就地改写；但当前配置
`[compaction.pruning] enabled = false`，且该实现挂在每请求构建上，热缓存下触发会改前缀。
`[compaction] replay_diet=false` 关掉了热路径 diet，冷窗口 `idle_microcompact` 独立运行（330s 后、
60k prompt、回收 ≥8k）。工具侧已有 read ledger 回补（仅识别历史 stub，未生成去重结果）、bash 1/3–2/3 头尾截断 + `.full.log` 快照
（v1.0.109）、MCP `20KB` 截断（当前 head-only）。

**设计**

1. **压缩后/重建阶段 deterministic prune（优先；不改压缩请求自身前缀）**：在压缩生成摘要、准备
   重建后的历史时（`build_compacted_history`/重建预算阶段，或确认缓存已冷的独立步骤）对旧大工具结果
   做确定裁剪：
   - 复用 `prune_conversation` 语义但采用 dsh 头尾比例（阈值 8 KiB、头 4 KiB、尾 1 KiB、带省略量与
     行范围标记）；旧超大结果整条替换为 artifact 路径回执（沿用会话 `tool-outputs/` 或 bash
     `.full.log`），保持 tool call/result 成对；
   - 重新估算 token：若已低于“阈值 − buffer”（或回收 ≥ 最小节省），跳过对应摘要并记
     `shell.compaction.skipped_after_prune`；否则用裁剪后的重建形状继续。
   - **关键约束**：压缩请求自身仍以主历史为前缀（post-108 命中 99.1%），在请求准备阶段删减输入会让这次
     压缩调用出现 `S×$0.147/M` 断崖；确定性热裁剪不要放在压缩请求之前，除非确认缓存已冷或输入确实
     超窗必须瘦身。`prune_mode="append"` 留给需要就地保留旧字节的会话。
2. **热窗口 replay diet 保持关闭 + 严格摊平检查**（§5 第 4 项）：保留 `replay_diet=false`，不裁剪
   已缓存旧 reasoning；若未来开放，只允许在压缩重写点、确认缓存过期或严格摊平证明后触发。在
   `maybe_apply_replay_diet` 前检查
   `suffix_tokens × (input_price − cache_read_price) < reclaim_tokens × cache_read_price × remaining_calls`
   （即 `remaining_calls > 49×S/R`，按官方价 `$0.15/$0.003` 与保守剩余调用下限），不满足就跳过并记
   `shell.replay_diet.skipped_break_even`；示例 200k prompt 裁 20k 旧 reasoning、S=130k–180k 需
   318–441 次后续调用，而账本平均剩余仅约 54 次。若要评估“源头不回放 reasoning”，另列质量/协议验证，
   不混入热裁剪。
3. **结果整形统一**：MCP 20KB 截断从 head-only 改为 head+tail（至少保留尾部 1–2KB 错误/终态）+ 完整
   输出路径；与 bash v1.0.109 的按行头尾、行号范围、续读提示对齐；可配置每工具上限参考 ZCode
   `maxModelBytes`（Bash 30k、Grep 20k、Glob 100k）与本仓现状（bash 20k chars、grep 40KB、MCP 20KB、codemode 32KiB），不改语义只调预算；同类设计对照见 [`tool-output-source-pruning-survey-2027-01-02.md`](tool-output-source-pruning-survey-2027-01-02.md)。
4. **验收**：压缩调用次数或压缩输入 tokens 下降；`rewrite_shrink` 不升；工具结果占比下降；
   模型不因中段被裁而反复重读；主回合缓存命中保持 98%+；`replay_diet.skipped_break_even` 可观测。

### D4（P1/P2 条件，需质量门禁）：主回合推理与结构性增长治理

**原型依据**：MiniMax 90/10 角色非对称（worker 占 ~90% token，协调器 ~10%；强协调器 + Flash worker
在自家 111 任务上成本 0.28–0.45×、质量点估计 0.688–0.689 vs 0.700）与 subagent `modelThinking` /
`subagent-model-rules`；ZCode/MiniMax 的思考强度分档与缓存感知；OpenCode v2.7.0 的 effort variants、
Code Mode `fetch` 与 prompt-cache warming 收紧；Pi Roam 的 handoff + 历史检索（压缩后按需找回原文）。

**量化**：主请求输出 reasoning 12.42M / 20.11M（61.8%，约 `$7.45`，占主请求成本 23.8%、全用途 22.0%），是输出成本的绝对主体；
主 prompt 中工具结果 47.0%、reasoningReplay 19.3%，结构性新增首 miss `$6.93`；当前主模型
`reasoning_effort = max`。这是约 22 倍于压缩思考（全窗口上限 `$0.343`）的杠杆，但受质量约束。

**设计（先量测，不自动改用户配置）**

1. **按用途/代理分档 effort**：在配置层支持主回合、子代理 worker、压缩/摘要、title/recap 各自
   effort（D1 是压缩项；title/recap 可选 none/low）。利用现有 subagent 模型组/effort 路由，把可委派
   的机械任务路由到低 effort/廉价模型，主线程保留高档；按 MiniMax 质量门禁（配对任务、`ε=5pt`
   非劣效、看成功率/纠正率，而非只看 token）做固定任务集 A/B。先在 shadow/统计上量化“若主回合 max→high
   节省多少 reasoning 输出、任务质量是否变化”，再决定是否 opt-in。
2. **削减 reasoningReplay**：不做热缓存裁剪（§0.1 §3 的断崖约束）；只在压缩重写点、确认冷缓存，或质量/协议门禁后的“源头不回放”方案中评估；观察 v1.0.109 后占比变化。
3. **削减工具结果增长**：D3 头尾裁剪与 artifact 回执 + 现有 codemode 投影；用 `toolResultTokens`
   与重复读比例验收。
4. **验收**：同一任务集单任务成本与成功率/重试率/用户纠正一起看；`reasoningTokens` 占比下降且
   `attempts`/压缩失败不升；不因省 token 引入质量回退。该线属于“成本—质量权衡”，需用户拍板后再改配置。

### D5（P2，小）：`unknown` 定位与 `idle_like` 重分类

**原型依据**：无直接解法（MiniMax 0.9.4 的压缩失败码/尺寸诊断、请求生命周期日志是可借的观测纪律）。
**设计**（对应 §5 第 2 项）：

- `cache_break.rs`：保留现有阈值（`MIN_PREV_HIT_RATE=0.9`、`MIN_CACHED_DROP_TOKENS=20_000`、
  `MIN_HIT_RATE_DROP=0.30`、`IDLE_EXPIRY_MS=5min`）；同回合 `unknown` 若 `gap_ms ≥ 5min` 单列为
  `idle_like`（或至少写 `gap_bucket` 字段），与瞬时 miss 分开统计；旧行可离线按 gap 重分桶。
- 先在 `cache-break`/`unified` 日志补响应头请求 ID（`x-request-id`/`cf-ray`/relay 透传字段）与请求
  前缀指纹（system+tools+历史前缀哈希），不改请求体；若 relay 不返回请求 ID，只能记录本地 `x-grok-req-id`
  与时间、前缀哈希用于和 relay 侧对账。
- 不加重试；不改请求构造。验收：9 次同回合 `gap≥5min`（1.42M）不再混入 `unknown`；新行带 gap 与
  请求指纹；与 relay 运维对账可定位通道/分片后再决定 sticky。

### D6（P3，条件）：冷窗口 microcompact 门控调优

**原型依据**：ZCode time-based microcompact 在缓存过期后清理旧结果，无断崖；fork 的
`run_cold_window_microcompact` 已有同等设计（330s、60k prompt、回收 ≥8k、零模型调用）。
**问题**：近期 9 次 skipped 中 7 次是 `queued_prompts_during_wait`（等待 330s 期间用户又发了消息，
`wait_for_busy` 提前返回），另有 `below_min_prompt_tokens`、`recently_compacted` 各 1。
**设计**：

- 在 `idle_compact.rs` 为 `queued_prompts_during_wait` / `session_busy_during_wait` 记录一次
  “deferred” 标记：**仅在确认缓存已过期后**（provider TTL 证明，或改写后用 `cached_prompt_tokens`
  验证；本地 330s 只是假设，不能当作真实过期），在队列排空/回合结束后的下一个请求安全边界执行一次
  冷窗口 diet（零模型重写；此时缓存已冷，无新增断崖），记 `shell.idle_microcompact.deferred` / `fired`；
  若期间已发生压缩或会话长度变化则放弃。
- 新增开关如 `[compaction] idle_microcompact_on_drain = true`（默认跟随 `idle_microcompact`），
  `microcompact_min_prompt_tokens=60k`、`min_reclaim=8k` 暂不调。
- 验收：`queued_prompts_during_wait` 不再直接丢失机会；`fired` 增加；下一次请求
  `cached_prompt_tokens` 不因 diet 出现“热缓存断崖”；回收量与净省可对账（官方价量级 `$0.01–0.02/次`，历史 3 次合计约 `$0.05`）。

### D7（P2）：压缩失败可观测性与请求体字节预准入

**原型依据**：MiniMax 0.9.4 `compaction-failure.ts` / `compaction-failure-metrics.ts`（稳定错误码
`INVALID_HISTORY`、`INVALID_CHECKPOINT`、`CHECKPOINT_PROVIDER_FAILED`、`COMPACTION_INPUT_TOO_LARGE`、
`COMPACTION_MODEL_UNAVAILABLE`、`POST_ADMISSION_FAILED`、`COMPACTION_ABORTED`、`UNKNOWN_ERROR`；
`compact_failure_total{trigger,outcome,error_code}`；无内容尺寸诊断）；`request-body-byte-admission.ts`
在 fetch 边界量 UTF-8 序列化字节，超过模型 `max_request_body_bytes`（MiniMax 默认 64 MiB）时在任何
网络 I/O 前合成 413 `request_too_large`/`REQUEST_BODY_TOO_LARGE`，checkpoint 把
`request_too_large` 列入 `EXPLICIT_INPUT_TOO_LARGE_CODES` 触发候选收缩；OpenCode v2.7.0 compaction
checkpoint 保留子代理与运行中 job。

**设计**：

- 在 `compaction.rs` 失败分支归一并记录稳定错误码/尺寸字段（`error_code`、`trigger`、`phase`、
  `stop_reason`、`output_tokens`、`summary_capped`、`window_squeeze_attempted`，以及
  `tokens_before/after`、`summary_input_tokens`）；`/stats` 或统一日志可汇总
  `compaction_failed{code}`。重点覆盖 `EmptyResponse`/`length` 空文本、输入超窗、provider 4xx/5xx、
  抑制后失败，便于看压缩链路是否仍保持 99.1% 命中。
- 请求体字节预检：沿用模型能力 `max_request_body_bytes`/现有 `max_request_bytes`，在请求序列化后
  （至少压缩与临近窗口阈值的主请求）检查 UTF-8 字节数；超限返回合成 413 类别错误，让压缩触发/
  候选收缩识别为“输入过大”而不是通用 provider 错误；失败时只报告不发送。验收：大输入场景不出现
  不可恢复的 provider 413/400；合成 413 走压缩或收缩重试；普通请求无额外可观测延迟。
- 状态保留：采用压缩结果时保留后台任务/子代理状态清单（fork 已有 state reminders；对照 OpenCode
  2.7.0 在 checkpoint 中显式保留 subagents/running job，补验收用例确保压缩不丢任务表引用）。

### D8（P3）：MCP 披露目录固定预算与压缩后携带

**原型依据**：MiniMax 0.9.4 `mcp-disclosure/options.ts` 默认值：`enabled=true`、`thresholdPct=0.15`、
`minDeferCount=1`、`topKDefault=5/topKMax=20`、`maxSchemaTextLen=4096`、`catalog=true`
（`DEFAULT_CATALOG_BUDGET_TOKENS=2_000`）、`exactSelect=false`、`directCall=false`、
`carryAcrossCompaction=false`、`deferBudgetTokens=27_500`（未显式配比例时生效）；`catalog.ts`
每组固定一行头且工具行整组全有或全无、内置组优先、Skill 绑定 namespace 合并说明；目录文本在每个
请求中固定在“最近一次压缩 summary 之后”插入（无 summary 时在历史开头），请求副本不改持久历史；
`request-context.ts` 以窗口冻结的目录/压缩代次/Turn 计算文本，窗口间前缀一致；`canAppend` 标记避免
容量边界反复插入造成前缀抖动；压缩后补回已发现工具定义（`carryAcrossCompaction`）及可用性通知
`<tool-availability-update>`（替换旧通知）。`directCall` 让非 PTC Turn 可直接按工具名调用延迟工具。

**本仓现状与取舍**：v1.0.107 已有 `search_tool` 查询面（`select:`/`regex`/`namespace`/中文 BM25/
分页/32 KiB 帽/`oversized`/MCP 状态事实），缺固定目录预算、`carryAcrossCompaction`、`directCall`、
窗口冻结与可用性通知。当前 workload MCP 占比低（此前约 4.8%），目录每次增加 ~2k 固定 token（高命中下
缓存读成本低），优先级 P3；若日志显示压缩后重复 `search_tool` 或模型猜错工具名，再补：
`[mcp] disclosure_catalog = true`（≤2k tokens）、`carry_after_compaction = true`（只插请求副本、
不写持久历史、放在最近 summary 后）、窗口冻结与通知；`directCall` 视工具调用错误率再开。

### D9（P3，条件项）：专用压缩模型（缓存感知）

**原型依据**：MiniMax `compaction.model` / `modelMode off|cache_expired|always` / `requestShape
shared_prefix|isolated`；0.9.4 官方压缩模型可用性检查与回退。**取舍**：本仓主模型是廉价
`deepseek-flash`（post-108 压缩共 32 次 `$0.182`、全窗口 258 次 `$2.51`；热缓存命中 99.1%），
热缓存下切专用模型会丢掉 99.1% 的主前缀命中，当前无收益；仅当主模型变贵、需要独立额度或专用压缩
模型更便宜时再引入，且严格照 `cache_expired` 语义（先判断请求是否 isolated/缓存过期/最近模型变化，
热缓存保持主模型；不可用时回退 Turn 模型并记日志）。

## 3. 优先级与验收汇总

> 初版（15:18 基线）汇总；**2027-01-02 官方定价复核后的顺序见 §0.1**：D3a（工具结果源头裁剪）第一；D4 质量门禁后评估；D3b 热缓存裁剪撤回（保持 `replay_diet=false`）；D2/D7/D5/D1 以护栏、观测与体验为主；D6 降为 P3。

| 优先级（2027-01-02 官方定价修正） | 项 | 默认/开关 | 主要收益 | 验收指标 |
|---|---|---|---|---|
| P0/P1 | D3a 工具结果源头裁剪（见 §0.1；D3 的结果整形部分） | 每工具预算/头尾/codemode 投影 | 工具结果池约 `$8.3`；每 10% ≈ `$0.83`；不重写前缀 | 10% 缩减下重复读/重跑不升；主成本与 `toolResultTokens` 同降 |
| P1/P2 条件 | D4 主回合推理/结构性增长治理 | 先量测；子代理/机械任务分档；主回合降档需质量门禁 | reasoning 输出 `$7.45` + 回放 `$2.8`；20% 且质量不变约 `$1.5`（含回放最多 `$2.1`） | 配对任务 5pt 非劣效；否则保持 max |
| P2 | D2 统一重建预算 + raw tail + Restored Files 收紧 | `raw_tail_percent=0` 起步；预算/份额 | 直接金额 `<$0.1`，护栏防尾部膨胀 | `tokens_after ≤ fixed+B` 连续 5 代；restored ≤3–4k；`summary_capped=false` |
| P2 | D1 压缩思考档位 | `reasoning_effort="inherit"` 默认 | 上限 `$0.343`；主要买延迟 | 缓存 99.1% 保持；无空摘要/失败率上升；耗时降 |
| P2 小 | D5 unknown 观测 + `idle_like` | 只增字段/分类 | 观测空间 `$1.12`（全用途 3.3%） | 9 次 idle-like 单列；新行带请求指纹 |
| P2 | D7 压缩失败码 + 字节预准入 | 先日志/指标；字节帽 opt-in | 可靠性保险项 | `compaction_failed{code}` 可汇总；合成 413 走重试 |
| P2/P3 | D3 压缩后重建 / 冷窗口 / 摊平检查（不做压缩请求前热裁剪） | 复用 `pruning`；热路径只做断崖检查 | 护栏；压缩全用途 `$2.51` | 压缩频次/输入降；`skipped_break_even` 可观测；无新增缓存断崖 |
| P3 条件 | D3b 热缓存旧 reasoning 裁剪（保持 `replay_diet=false`） | 仅压缩重写点/确认过期/严格摊平 `N>49×S/R` | 毛池 `$2.8`，典型为负 | 不降缓存命中；严格净收益为正才允许 |
| P3 | D6 冷窗口 microcompact 延迟触发 | 先验证 TTL；`idle_microcompact_on_drain` 默认关或条件开 | 历史净省约 `$0.05`/3 次 | `fired` 增加；仅缓存已过期；无新增断崖 |
| P3 | D8 MCP 目录/压缩后携带 | catalog/carry 默认关 | 约 +`$0.13` 成本，换回搜索/错误率节省 | 压缩后 `search_tool` 次数降；前缀稳定 |
| P3 条件 | D9 专用压缩模型 | 不默认 | 当前无正收益 | 热缓存保持主模型；回退有日志 |

**建议拍板点（官方定价修正）**：先做 D3a 工具结果源头裁剪（以 10% 为观察目标，配重复读/成功率护栏）；D4 只做量测与子代理/机械任务路由，质量非劣效后再谈主回合降档；`replay_diet` 保持关闭，不做热缓存旧 reasoning 裁剪；D2/D7 作为护栏随行；D1/D5/D6/D8/D9 放体验、观测或条件批次。所有设计遵循本机构建禁令，实施前先由用户授权再进入构建/发版流程。

## 4. 原型文档同步（2027-01-02）

本轮只读评估同时更新了以下原型文档（详见各文档日期标注）：

- [`../minimax-code-2026-12/README.md`](../minimax-code-2026-12/README.md)：快照更新到 v0.9.4
  （`209a50bf`，0.9.0–0.9.4），新增 §7（重建 shares、压缩模型回退/失败码、请求体字节准入、MCP 披露
  0.9.4 默认与冻结/携带、其他 0.9.4 变更）。
- [`../async-compaction-absorption-2026-12/README.md`](../async-compaction-absorption-2026-12/README.md)：
  快照行更新到 v0.9.4；补 0.9.4 shares/预算实证、OpenCode v2.7.0 checkpoint 保留子代理/运行 job 与
  校验清单增补。
- [`../cross-device-protocol-2026-12/README.md`](../cross-device-protocol-2026-12/README.md)：Pi Roam
  从 2026-12-27 文档级（B）升级为 2027-01-01 main `fb582c9f` 源码/CHANGELOG 级（A），补插件契约
  版本化与 `requiresFrom`、七组 per-place 工具集与“Agents in here can change this”、端口转发
  Settings、PWA/主屏应用/插件 UI 扩展点、handoff+历史检索+code mode 默认、安全/性能修复等。
- [`../minimax-harness-efficiency-2026-12/README.md`](../minimax-harness-efficiency-2026-12/README.md)：
  增补 v0.9.4 源码核对（§3.1 冻结、§3.2 Tool Search 默认值、§3.4 压缩、§7.1 对照）。
- [`../agentic-loop-token-cost-2026-11/README.md`](../agentic-loop-token-cost-2026-11/README.md)：
  增补 OpenCode v2.7.0（Code Mode `fetch`、webfetch 迁入、checkpoint 保留子代理/job、history 缓存、
  cache warming 收紧）。

## 5. 来源与快照

- 账本：`C:\Users\panda\.grok\cache\model-usage.jsonl`（2027-01-02 17:20:00 截断、去重键同 README §1，
  21,761 行）、`C:\Users\panda\.grok\cache\cache-breaks.jsonl`；用户配置 `C:\Users\panda\.grok\config.toml`
  （`[compaction] replay_diet = false`、`[compaction.pruning] enabled = false`、`default_reasoning_effort = "max"`）。
- 定价：本地 `C:\Users\panda\.grok\cache\prices.cache`（fetched_at 2027-01-01 21:06；`deepseek-flash`，provider_id=deepseek，DeepSeek V4.1 Flash 1214：输入 `$0.15` / 输出 `$0.60` / 缓存读 `$0.003`；openrouter/tencent/volcengine 同量级；alibaba/vertex `$0.30/$1.20/$0.006`）；2027-01-02 17:30 联网复核官方价与峰谷时段（低峰 `$0.15/$0.60/$0.003`、高峰翻倍 `$0.30/$1.20/$0.006`；高峰为工作日 UTC 01:00–04:00、06:00–10:00 即北京时间 09:00–12:00、14:00–18:00，周末/中国法定节假日低峰）。`relay/deepseek-flash` 的实际通道账单口径未核对，以 relay 价目为准。
- 本仓代码锚点：`crates/codegen/xai-grok-shell/src/session/helpers/session_compact.rs`（536/653/809
  与 `session_compact_reasoning_effort_tests.rs`）、`session/compaction.rs`（`EmptyResponse`/
  `window_squeeze_shrink_needed`）、`session/compaction_config.rs`、`session/acp_session_impl/{idle_compact,run_loop,turn}.rs`、
  `session/read_ledger.rs`（5/5k/50k/2000 行）、`crates/codegen/xai-chat-state/src/compaction_utils.rs`
  （summary budget/`cap_compaction_summary`/`build_compacted_history`）、`actor/{replay_diet,request_builder,mutations}.rs`
  （`pruning`/`prune_mode=append`、`should_prune`）、`crates/codegen/xai-grok-tools/src/cache_break.rs`、
  `util/config/resolve/compaction.rs`（`idle_microcompact`、`replay_diet`）。
- 原型源码/文档：MiniMax Code `v0.9.4` `209a50bf`（`compaction-config.ts`、`compaction-model-source.ts`、
  `checkpoint-provider.ts`、`provider-budget.ts`、`request-body-byte-admission.ts`、
  `mcp-disclosure/{options,catalog,request-context}.ts`、`compaction-failure.ts`、`compaction-failure-metrics.ts`）；
  ZCode 两篇 compact spec；OpenCode `v2.7.0` release notes；Pi `earendil-works/pi` main `fb582c9f` +
  `apps/roam/{CHANGELOG.md,docs/pi-roam.md,docs/harness.md,docs/performance.md}`；Amp/Maka/pi-async-compaction
  见 `../async-compaction-absorption-2026-12/README.md` 引用。临时导出目录 `D:/tmp/minimax-094` 等已在收口清理。
