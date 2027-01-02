# 工具结果源头裁剪（不改已缓存前缀）同类设计调研与对照评估（2027-01-02）

> **状态：只读调研与设计评估；无代码/配置改动，未运行构建/测试**（遵守 AGENTS.md 本地构建禁令）。
> **范围：** 工具结果在进入会话历史前完成的预算、截断、落盘与结构化压缩，以及减少工具结果进入上下文的结构性设计（Code Mode、读去重）。热 context editing、已缓存前缀改写、`replay_diet` 热裁剪只作边界对照。
> **基线：** 本目录 [`README.md`](README.md)（15:18 快照）、[`prototype-absorption-2027-01-02.md`](prototype-absorption-2027-01-02.md) §0.1（17:20 账本、官方低峰价）与当前 v1.0.109 源码；代码锚点见 §3、§6。
> **证据分级：** A=受控多基准回测（本文只有预印本）；B=独立/现场 A/B 或轨迹统计（样本通常较小）；C=生产默认值、源码或官方文档；D=厂商演示、本地合成消融或个案。外部资料均为 2026 年快照，局限见 §5。

## 0. 结论（先读）

1. **可落地的首选主对照：源头准入 + 行感知 1/3 头 / 2/3 尾 + 全文 artifact + 结构化 PARTIAL 标记与续读句柄。** 它组合了三类最可靠的做法：oppi/pi-rich 的轨迹驱动头尾比例与快照（Harness Leaderboard：长输出错误 66% 在尾部、33% 在首部）、OpenHands/Codex 的文件指针与原总量/行数提示、AgentPatterns 的 PARTIAL 契约（前置结构化标记 + continuation handle）。全部作用在新结果进入历史之前，不改已缓存前缀。fork 的 bash 已在 v1.0.109 落地核心部分；**最大缺口是 MCP 仍为 head-only、read/MCP 等标记多为尾部 prose、缺统一的 PARTIAL 契约与可观测性。**
2. **公开回测最强的是 SWE-Pruner Pro（arXiv:2607.18213 v2，2026-11-21，预印本）：** 两个 open-weight backbone、四个多轮基准，prompt+completion tokens 最多省 **39%**，任务质量基本保持（MiMo-V2-Flash SWE-Bench Verified +3.8、Oolong +2.2；Qwen3-Coder-Next SWE-Bench Verified -1.2），回放测试总墙钟时间约 **+15%**。它依赖模型内部 hidden states、只适用于 open-weight 模型，**不能直接移植到 relay 后的 DeepSeek API**；适合作为“逐行选择性裁剪”的收益上界参考。
3. **结构性上限与社区热度最高的是 Cloudflare Code Mode：** 厂商口径 2,500+ 端点的 schema 初始化从 1.17M 降到约 1k tokens（99.9%，条件性基线）；WorkOS 记录的现场 demo 中，单事件任务省 32%、31 事件批处理省 81%（方法学未公开）；社区小样本测试中，普通 tool calling 3 次全算错，Code Mode 3 次全对且输入约 1/7。它最适合**大量重复调用/大 API 面**，fork 已有 codemode 基础（32 KiB 输出 + artifact），可作为结构调整项，覆盖不了简单任务与所有工具输出。
4. **无损/低损压缩适合作为第二层，已有本地消融与社区事故两面证据：** 重复型 JSON 精确去重约省 91%、日志模板折叠约省 93% 且关键行全保留；唯一型 JSON 无损只能省约 23–25%。headroom 社区事故（行号错配、静默删词、无 marker、1886 次请求零检索、重写历史 cache bust 123 vs 14 净省≈0）说明必须按“无损层 → 低损层 → 有损兜底 + CCR marker + 可检索”落地；fork 当前 `output_compression` 默认关闭，生产只接了有损一期，二期 M1–M4 仍只在测试/消融代码中。
5. **量化与优先级：** 工具结果生命周期池全窗口约 **`$8.3`**，每削 10% 约省 **`$0.83`**（全用途 2.5%）；post-109 一天窗口主请求成本 `$3.31`、工具结果占累计 prompt 42.5%，对应池约 `$0.6–1.0`，需更长窗口验证。**P1：** MCP 从 head-only 改为行感知头尾（或 JSON artifact 直给）+ 前置 PARTIAL 标记/续读句柄；补齐 per-tool 结果 token、标记、artifact 取回、重复读/重跑观测。**P2：** 统一每工具双层预算契约、`output_compression` 二期无损层、读去重、read 前置 PARTIAL 标记。**P3：** Code Mode 扩面、grep 标记对齐。
6. **边界反证：** 服务端清除已缓存旧工具结果（Anthropic `clear_tool_uses`）有第三方 A/B 显示读文件任务从 23–25 turns 涨到 57–75 turns、成本最高约 4.4×（答案相同），模块保持默认关闭；账本模拟中不设 `clear_at_least` 时净收益为 -6.8%。这正是本调研坚持“工具结果源头裁剪、不改已缓存前缀”的原因，也意味着验收必须盯住**重读/重跑率**。

## 1. 范围与证据口径

| 类别 | 纳入 | 说明 |
|---|---|---|
| 工具输出源头 | bash/MCP/read/grep/codemode 的执行层预算、头尾/按行截断、全文 artifact、格式感知压缩、读去重 | 在结果进入 provider-visible 历史之前完成；新结果只追加 |
| 工具上下文结构 | Code Mode/脚本化取数、工具结果按需检索、MCP 目录/延迟加载 | 减少 schema 与重复往返占用；fork 已有 `search_tool` 与 codemode |
| 安全边界内 | 压缩后重建/压缩重写点 | 属于另一条缓存安全边界，见 prototype §2 D2/D3 |
| 排除 | 热 context editing、清空旧工具结果、热历史原位改写、`replay_diet` 热裁剪、模型主动压缩 | 会改写已缓存前缀；仅作 §2.7 反证 |

选型标准按“可审计证据 + 与 append-only 约束匹配 + 可恢复性 + 落地成本”排序，不按宣传数字排序。厂商 demo、预印本、本地合成消融均在表中标出证据强度，避免把条件性数字当普适收益。

## 2. 同类设计族与回测/口碑

### 2.1 主流运行时默认：上限、形状与失败模式

来源：LatentEval《Tool output truncation: per-framework limits and what breaks》（2026-08，逐项目读源码/配置），另补 Claude Code Bash 反面案例（wmedia.es，2026-08-29）。

| 运行时 | 默认上限与范围 | 截断形状 | 告知与恢复 |
|---|---|---|---|
| Claude Code（MCP） | 25,000 tokens（>10,000 警告）；`MAX_MCP_OUTPUT_TOKENS` 可调；单工具 `anthropic/maxResultSizeChars` 可到 500,000 字符 | MCP 结果；超过未公开的落盘阈值写磁盘并以文件引用替换 | 模型看到文件引用；无文件时内容被替换 |
| Claude Code（Bash） | 干净退出：约 30,000 字符窗口，超出给全文路径 + 开头预览；失败：从前 30,000 字符窗口取 10,000 字符头尾摘录，挖掉中段 | 中段移除；失败路径没有文件路径 | 有截断 marker；失败摘要常落在窗口外而丢失 |
| Gemini CLI | 40,000 字符（`tools.truncateToolOutputThreshold`，仅 shell 与 MCP 文本）；另有蒸馏路径 10,000 tokens 帽、>20,000 tokens 触发摘要 | 返回缩短文本 + 完整临时文件路径；摘要路径生成改写摘要 | 字符截断有路径；摘要结果不带截断 marker |
| OpenAI Codex | 按模型解析的 bytes/tokens 策略 | exec 与工具输出；移除中段 | 前缀 `original token count` 与总行数 |
| OpenHands SDK | 30,000 字符（`max_message_chars`；命令输出有 `MAX_CMD_OUTPUT_SIZE`） | 每个事件内容进入模型前；保留头尾，中段替换为通知 | 通知可带完整输出文件路径与大致截断行号 |
| smolagents | 20,000 字符（`MAX_LENGTH_TRUNCATE_CONTENT`） | `truncate_content`；保留前/后各半 | 内联通知 |
| OpenAI Agents SDK（sandbox shell） | 默认无上限（`max_output_tokens=None`） | 调用方设置时用 token 预算、头加权 | 设置时前缀行数 |
| LangGraph ToolNode | 默认无截断 | 原样进入 `ToolMessage` | 不适用 |

**从这张表读出的设计结论：**

- **主流默认的上限单位不统一**（token / 字符 / 字节 / 按模型策略），fork 的现状也类似：bash 20k 字符、MCP 20k 字节、grep 40 KB、read 25k tokens/1,000 行、codemode 32 KiB。**逐工具契约 + 两层上限**比全局单帽更合理（见 §2.3）。
- **失败路径必须保留尾部与全文指针。** Claude Code 干净退出时全文可读，失败时却丢掉末尾的断言/堆栈且没有文件路径，是典型反面案例（wmedia.es 复现：74,344 字符测试输出中，失败摘要完全没进入 10,000 字符摘录）。fork 的 MCP 虽会落盘，但 inline 预览仍是 head-only，尾部错误需要模型主动读文件。
- **头尾截断会让“形状正确、数值错误”更隐蔽。** LatentEval 指出头尾保留会让 JSON 仍可解析但内容缺失；文件指针依赖模型是否发起第二次调用，模型忽略指针时会以“结构完整”的答案结束。
- **尾部 `[PARTIAL]` 一类 prose 容易被忽略。** AgentPatterns《Graceful Tool-Output Truncation: The PARTIAL Signal》（2026-10-12）给出三件套契约：有用前缀、结构上独立的截断信号（前置 banner / 独立 JSON 字段 / schema metadata）、明确 continuation handle；并记录 Claude Code Read 在超 token 上限时改为返回带 `PARTIAL view` 通知的截断首页（v2.1.145），同时指出安全关键文件（规则/策略）应 fail-closed。该文引用的 Claude Code #28783 显示尾部 marker 被当成注释、模型把预览当全文。
- **观测要放在截断层内侧。** LatentEval 提醒：多数 instrumentation 记录工具函数返回值（截断前），trace 看起来完整，而模型实际收到的是片段；验收 fixture 应断言模型收到的字符串包含该运行时的截断 marker，未出现即失败。
- **旁证（摘要压缩的质量代价）：** SWE-bench Verified 四模型消融（HuggingFace `open-athena/swebench-context-compaction-ablation-2026-10-22`）中，启用滚动摘要的臂分数明显更低（如 Qwen 3.6 131k/16k no summary 0.679 vs 65k/16k summary 0.336；Gemma 4 0.496 vs 0.162）。作者注明各臂 sealed 子集不同、差异为描述性而非匹配因果，且摘要臂同时改变了上下文/摘要配置；方向仍支持优先从源头控制工具结果增长，少依赖滚动摘要兜底。

### 2.2 轨迹驱动：oppi/pi-rich 的行感知头尾与快照

来源：[`../oppi-pi-rich-adoption-2027-01.md`](../oppi-pi-rich-adoption-2027-01.md)（oppi `7524422`、pi-rich 0.2.0）。

- **机制：** 1/3 头 + 2/3 尾，向行边界回退（单行超长才允许行内切），中间 marker 带省略行号范围与字节数；截断时复制 `<name>.full.log` 快照，footer 指向快照并按工具集生成 `read_file` offset/limit 或搜索续读提示；无 Unix 工具时不出现 `sed -n`/`grep -n`。
- **轨迹证据：** Harness Leaderboard 轨迹里长输出最后错误位于尾部占 66%、首部占 33%，因此尾重；编辑结果回显 diff 使重读率从 15–27% 降到 9–12%。这是“上游工具结果整形直接减少下游 token”的直接证据。
- **fork 落地：** v1.0.109 已吸收到 bash（`computer/local/terminal.rs:404-436, 547-582`；`implementations/grok_build/bash/mod.rs:431-454, 2753-2783`）：1/3 头 + 2/3 尾、按行回退、省略行号范围 marker、`.full.log` 快照、footer 续读提示；`\r` 折叠、超时与 `[took X]` 同批上线。
- **证据强度：** B（榜单轨迹与社区扩展，非受控基准）；但它是与当前 workload/append-only 约束最匹配的一手证据。

### 2.3 逐工具契约与两层上限：ZCode / MiniMax / dsh / Maka

来源：[`../agentic-loop-token-cost-2026-11/README.md`](../agentic-loop-token-cost-2026-11/README.md) §3.1/§4.2、[`../minimax-code-2026-12/README.md`](../minimax-code-2026-12/README.md)、[`../async-compaction-absorption-2026-12/README.md`](../async-compaction-absorption-2026-12/README.md)。

| 原型 | 机制 | 证据强度与局限 |
|---|---|---|
| ZCode | 工具契约带 `maxInlineBytes`/`maxModelBytes`/`strategy`（inline/truncate/artifact）/`preview.direction`；执行器在进入 provider-visible 上下文前应用；事件带 `truncated/originalBytes/returnedBytes/budgetStrategy/artifactPath`；**两层上限**：工具语义限长 + 执行器兜底。默认 `maxModelBytes`：Bash 30k、Grep 20k、Glob 100k、WebSearch 20k、serializer 100k | C（源码常量）；无公开 A/B |
| MiniMax Code 0.9.4 | `toolResultCompaction` 默认 `maxInlineKiB=64`、`mcpDetailsMaxInlineKiB=32`；搜索工具 32 KiB；请求体字节预准入；超限工具结果落 artifact/缩短 | C（源码/默认值） |
| dsh | compaction 触发后超过 8,192 字符的结果换成 head 4,096 + marker + tail 1,024，零模型调用 | C（源码）；只在压缩边界，属于另一条安全边界 |
| Maka | 工具结果超过 `256 KiB` 水位线归档到本地，原位留回执 | C（源码） |

这套设计的价值在治理结构：语义限长由工具自己决定（哪些内容该留），执行器负责兜住不可信外部输入；事件元数据让观测和验收有字段可用。fork 的现状已经有分散的同类常量，缺的是统一契约和 per-tool 观测（见 §3、§4）。

### 2.4 格式感知无损/低损压缩与 CCR

来源：[`../tool-output-compression-plan.md`](../tool-output-compression-plan.md)（本地消融与 headroom/only-cc-lite/DCP 社区事故）。该文档包含本地合成消融测试 `mech_ablation_report`（输出列为 `saved%`）与社区 issue 摘要。

| 机制 | 重复型 JSON | 唯一型 JSON | 日志（错误埋中） | 日志（重复） | 保留情况 |
|---|---:|---:|---:|---:|---|
| 一期基线 head/tail | 92.7% | 93.4% | 78.8% | 72.3% | 重复型 JSON 丢唯一项；search 每文件 3 条上限丢尾部命中 |
| M1 精确去重 | 91.3% | 25.1% | — | — | 逐项全保留（唯一型节省来自空白/摘要头） |
| M2 adaptive-k（膝点） | 87.9% | 23.0% | — | — | 锚点头尾 + 去重序填充，needle 全保留 |
| M3 重要性打分限预算 | — | — | 93.0% | 92.0% | 关键行/needle 全保留 |
| M4 模板折叠 xN | — | — | 93.1% | 92.4% | 可逆重建，needle 全保留 |

- **读数：** 无损收益主要来自重复信息（JSON 去重、日志模板折叠）；唯一型内容的无损上限约 23–25%。因此“保真优先、有损兜底”的顺序有清晰物理边界。
- **社区教训（来自本地规划文档）：** headroom #3545 search 压缩熔接行导致行号↔内容假配对；#3580 代码当 prose 被 ML 压缩静默删词；#3590 小结构输出压缩后像真数据；#3625 截断未写 CCR marker；#3544/#3560 有 marker 但客户端无法 retrieve；#3587 1886 次请求零次检索；brandonbarker 重写历史造成 cache bust 123 vs 14、净省≈0；DCP 出现摘要膨胀、静默丢数据、原地替换破 cache、Windows 路径白名单失效。
- **fork 现状：** `output_compression` 默认关闭，会话启动时快照；只处理新工具结果进入历史前的 `prompt_text`，保留原始 `output` 给 UI/details；一期生产路径是 head/tail 与规则压缩（JSON 数组取前 3 + 后 2、日志保错误/栈/尾、search 每文件最多 3 条且最多 40 文件、diff 前 80 处变更、generic 30 行头 + `keep_tail_lines`），压缩成功才追加 `<<ccr:HASH>>` 与 `expand_output` 提示；M1–M4 只在测试模块，尚未进入生产路径；`max_lossy_ratio` 也在规划中未实现。

### 2.5 Code Mode：结构性占用上限

来源：WorkOS 的 MCP Night 演示记录（2025-12-11）、KanseiLink 对 99.9% 口径的核验（2026-04-21）、Kartikay Dhar 的社区测试（2026-11-23）。

- **口径拆开看：** Cloudflare 官方 99.9% 是 schema 初始化成本（2,500+ 端点传统暴露 1.17M tokens vs 两工具约 1k tokens），且以“全量暴露”为基线，属条件性数字；WorkOS 记录的是真实任务 token（单事件 -32%，31 事件批处理 -81%），但由 Cloudflare 现场演示、方法学未公开；Kartikay Dhar 的小模型测试 3/3 正常调用算错、Code Mode 3/3 算对、输入约 1/7，样本很小。
- **适用边界：** 节省集中在大量重复调用、宽 API 面、多步 pipeline；简单任务收益小，模型要写/调代码也有额外开销与权限边界。KanseiLink 的核验也提醒“哪个成本分量、什么基线”决定数字含义。
- **fork 关联：** codemode 已有 `DEFAULT_MAX_OUTPUT_BYTES=32 KiB`（上限 256 KiB）、超限结构化缩短 + `tool-outputs/codemode-*.json` 落盘；但此前 MCP workload 仅约 4.8%，codemode 覆盖有限。作为“让代码在沙盒内循环、只把汇总 JSON 带回历史”的结构上限，它和源头裁剪互补。

### 2.6 SWE-Pruner Pro：受控回测最强，模型特定

来源：arXiv:2607.18213（v1 2026-07-20，v2 2026-11-21，预印本）、Developers Digest 摘要（2026-07-21）。

- **方法：** 小 head 读取 coder agent 自身 hidden states，为每条工具输出行打 keep/prune 标签；剪枝在 agent 内部针对新工具输出完成，不依赖外部代理。
- **结果：** 两个 open-weight backbone、四个多轮基准，token 最多省 39%（摘要 39.4%），质量基本保持；MiMo-V2-Flash 的 SWE-Bench Verified +3.8、Oolong +2.2；Qwen3-Coder-Next 的 SWE-Bench Verified -1.2；回放测试总墙钟时间约 +15%；仅适用于 open-weight 模型。
- **对 fork 的含义：** 不能直接吸收（DeepSeek 经 relay 提供 API，拿不到 hidden states）；但它证明“逐行选择性裁剪”有接近 40% 的收益空间，可用作 deterministic 方案的效果上界与验收参考。若未来接入本地 open-weight worker，可再评估小 head 方案。

### 2.7 边界反证：热 context editing / 清除已缓存旧结果

来源：PIsberg/llm-fw PR #412（2026-10-18，第三方模块，默认关闭）、dreaming.press 等缓存成本分析（2026-07）。

- **账本模拟：** 14 天、1,333 个文件、29,908 次调用，按 list price 与真实 cache-write 结构（87.6% 为 1h 写、2×）估算：trigger 100k、keep 10、`clear_at_least=20,000` 时读节省 14.7%、缓存重写 1.6%、净收益上限 13.1%；`clear_at_least=0` 时净收益 -6.8%（丢失）。该上限未计入代理重新取回被清内容的回合。
- **A/B：** Claude Code + Haiku 5.5，三个读密集任务、两轮：清除文件读时，跨 22 文件答题任务从 23–25 turns 涨到 57–75 turns，成本最高约 4.4×，答案相同；默认排除文件读后，三个任务未测出节省，模块保持 off。
- **结论：** 清除已缓存旧结果会把输入成本问题转成重读/重建成本，并引入缓存重写；源头裁剪从第一次写入就减少 token，不产生这类循环。验收必须把“重复读/重跑”与缓存命中纳入同一门禁。

### 2.8 选型对照总表

| 设计族 | 主要证据 | 强度 | 与 fork 约束匹配 | 定位 |
|---|---|---|---|---|
| 行感知头尾 + 全文快照 + PARTIAL 契约（oppi/pi-rich + OpenHands/Codex + AgentPatterns） | Harness Leaderboard；LatentEval；AgentPatterns | B/C | 高（append-only、新结果、已有 bash 基础） | **主对照，优先补齐 MCP** |
| 逐工具契约 + 两层预算（ZCode/MiniMax/dsh/Maka） | 源码/默认值 | C | 高 | 治理框架，P2 |
| 格式感知无损/低损 + CCR（本地规划 + headroom 教训） | 合成消融 + 社区事故 | C/D | 中（默认关、二期未接） | 第二层压缩，P2 |
| Code Mode（Cloudflare/WorkOS + fork codemode） | 现场 demo + 核验 + 小样本测试 | B/D | 中高（重复批处理/宽 MCP） | 结构上限，P3 |
| SWE-Pruner Pro（hidden-state 行剪枝） | 预印本四基准 | A（预印本） | 低（API 模型不可用） | 收益上界参考，不移植 |
| 热 clearing/context editing（Anthropic 等） | 第三方账本模拟 + 小样本 A/B | B（样本小） | 违背不改前缀约束 | 排除，作反证 |

## 3. 与 fork 当前实现对照（2027-01-02，v1.0.109）

| 通道 | 当前实现与锚点 | 标记/可恢复性 | 缺口与风险 | 优先级 |
|---|---|---|---|---|
| bash / terminal | 默认 20k 字符；1/3 头 + 2/3 尾按行回退；`computer/local/terminal.rs:404-436`；截断时复制 `<call>.full.log`，footer 给路径与续读提示（`bash/mod.rs:431-454, 2753-2783`） | 首行 `exit: N [truncated: showing first/last X of Y - full output at: …]`；中间 marker 带 `lines A-B of N omitted (K bytes)`；hint 按工具集生成，无 Unix 工具不出现 `sed`/`grep` | 已覆盖主路径；快照复制失败会回落任务日志；中断/超时输出尾部是否始终完整需活体验收 | P3（维持并观察） |
| MCP | 默认 20,000 字节，可按工具/环境覆盖（`util/mcp_truncate.rs:34,75,235`）；完整输出写 session `mcp/<call_id>.<json\|txt>`；按 JSON/长行/文本分类给查询 steer（`mcp_truncate.rs:113-150, 191-245`） | **head-only**（`truncate_str`）；footer 为尾部 prose：`[MCP output truncated: showing first X of Y. Full output written to: path. …]`；落盘失败则无路径 | 丢尾部错误；无行号/省略范围；JSON 内联片段可能“看似可解析”；无前置 PARTIAL；落盘失败时恢复性归零 | **P1** |
| read_file | 25,000 tokens、1,000 行（`READ_FILE_MAX_TOKENS`/`MAX_LINES_READ`）；offset/limit 原参数名回显；SKILL/AGENTS/CLAUDE 全读例外 | 尾部 marker：`... [N characters truncated; file has T total lines; showing lines A-B; rerun with offset=C] ...`（`read_file/mod.rs:242-256`） | marker 在尾部 prose；安全关键文件/规则文件缺 fail-closed 策略；整文件读取超限时需明确 PARTIAL 通知 | P2 |
| grep | 内容默认 200 行、硬帽 2,000 行；files/count 默认 500、硬帽 10,000；每行 1,000 字符；默认输出字节帽 40 KB；达到 `head_limit` 提前停 `rg` | 有截断提示与 read-next footer（卡片格式层） | head 排序截断符合搜索语义；marker 结构与“哪些结果被省略”可进一步纳入统一 PARTIAL 契约 | P3 |
| codemode | 默认 32 KiB、上限 256 KiB；超限结构化缩短 + 完整 JSON 落盘 `tool-outputs/codemode-*.json`（v1.0.104） | 落盘路径 + 续读提示；新结果进入历史，缓存安全 | workload 覆盖有限（此前 MCP 约 4.8%）；未作为宽 MCP 的默认路径 | P2/P3 |
| output_compression | 默认关闭、会话启动快照；仅新工具结果的 `prompt_text`；scope 默认 bash/mcp、`min_input_tokens=500`、`keep_tail_lines=20`、protect `exit_code/stderr`；CCR 默认随开关启用 | 压缩成功追加 `<<ccr:HASH>>` + `expand_output` 提示；原始 output 留给 UI/details；一期为有损规则压缩 | 二期无损 M1/M4 未接生产；CCR marker 仍是尾部 prose；检索使用率未观测；`max_lossy_ratio` 未实现；search 每文件 3 条上限会丢尾部命中 | P2 |
| read 去重 | read ledger 记录成功 Read/Write/Edit 并在压缩后回补（`read_ledger.rs`）；**仅识别 `UNCHANGED_READ_STUB` 用于排除恢复，未发现生成该 stub 的生产路径** | 无重复读 stub | 重复读正文仍全量进入历史；ZCode 式 `file_unchanged` 仍待做 | P2 |
| 通用 helper / 任务输出 | `truncate_front_and_back`（50/50）仅剩定义与测试调用；`truncate_with_preview` 用于 task_output/任务完成提醒 | head 预览 + footer | 任务完成提醒可能只保留头部；影响面小，随统一契约对齐 | P3 |
| 横切观测 | 账本只按 `toolResult` 聚合；无 per-tool result tokens/标记/artifact 取回/重复读统计 | — | 无法算 MCP vs bash vs codemode 的具体节省；无 A/B 门禁，容易只看 token 忽略重读 | **P1（随 MCP 改动一起补）** |

## 4. 推荐设计（不实施，待授权）

### 4.1 设计原则

1. **只在新结果进入历史前处理。** 结果一旦写入会话字节保持不变；不在每请求构建期改写旧历史；工具描述/schema 只在会话启动时确定，避免中途改变前缀。
2. **两层上限。** 工具语义层决定保留什么（行号、错误、尾栈、JSON 结构），执行器兜底层约束不可信外部输入；每工具独立预算，不用单一全局帽。
3. **每次截断可恢复。** 结构上独立的前置 PARTIAL 标记 + 省略范围（头/中/尾、行范围或字节数）+ continuation handle（`offset/next_offset`、文件路径、hash 或 cursor）+ 稳定快照。论文/社区教训指向同一结论：marker 与检索能力必须同生共死。
4. **保真优先。** 结构化 JSON/搜索结果先考虑格式原生无损折叠或全文 artifact + 查询 steer；head/tail 只用于文本/日志或作为兜底；guardrail/规则文件 fail-closed 或整文件返回。
5. **可观测先行。** 先记录，再调阈值；避免“省了 10% token、重读多了 2 倍”。

### 4.2 具体落点

| 项 | 内容 | 优先级 |
|---|---|---|
| **F1 MCP 源头整形** | 保持 20 KB 默认预算先不变；文本/日志改为行感知 1/3 头 + 2/3 尾，marker 带省略行号范围与字节数；完整输出路径继续写 session `mcp/`；footer 提供 read_file/grep/shell 续读句柄（按工具集生成）。JSON/长行：避免内联“看似完整”的截断 JSON；改为摘要（键/数组长度）+ 完整 artifact 路径 + 查询 steer，或无损 minify/去重后仅在放得下时内联。落盘失败时至少保留尾部并明确标注不可恢复。 | **P1** |
| **F2 PARTIAL 契约统一** | 在 MCP/read/grep（以及已有 bash 首行）统一 `[PARTIAL ...]` 前置 banner 或结构化字段：类型、原总量/行数、省略范围、continuation handle。read_file 继续保留 `rerun with offset=C` 并改为前置信号；工具描述在会话开始时声明如何续读；安全关键文件超限时 fail-closed。验收 fixture 必须断言模型收到的字符串带 marker，缺失即失败。 | **P1（MCP）/ P2（read/grep）** |
| **F3 观测与 A/B 门禁** | 为每次工具结果记录 `tool_name`、估算/实测 tokens、是否截断、marker 类型、artifact 大小/路径、后续是否取回 artifact、是否紧跟同文件重读/同命令重跑；主回合记录缓存命中与成本。以后按会话/时间窗做 A/B，先定样本再跑，禁止只看单次成本。验收门槛：工具结果 token -5–10%，重复读/重跑率不升，任务成功率非劣，缓存命中与主成本同向。 | **P1** |
| **F4 每工具预算契约** | 把现有分散常量收敛为会话快照的 per-tool 预算表：bash 20k 字符、MCP 20k 字节、read 25k tokens/1,000 行、grep 40 KB/200 行默认、codemode 32 KiB；先保持不变，仅补语义层/执行器层与事件字段（`truncated/originalBytes/returnedBytes/strategy/artifactPath`）。用数据决定是否上调，避免为省 token 增加重读。 | P2 |
| **F5 output_compression 二期** | 只压新结果、默认关；先接无损层（M1 JSON 精确去重、M4 日志模板折叠、search 保留全部命中/格式原生折叠、ANSI 剥离），每个变换做往返自检，失败 fail-open 原文；仍超预算再用 M3/adaptive-k，最后才有损兜底并引入 `max_lossy_ratio=0.25`；marker 前置、`expand_output` 与 marker 同生共死；统计中记录检索使用率与无收益回灌。 | P2 |
| **F6 读去重** | 追加式 `file_unchanged` stub：路径 + 范围 + `mtime`/size/内容哈希未变时只回 stub（不重发正文、不改旧历史）；内容变化/范围不同/首次读返回全文；Windows 路径大小写规范化。先统计重复读比例，再决定是否默认开。 | P2 |
| **F7 Code Mode 扩面** | 为宽 MCP/大量重复写操作提供“脚本内循环、只回汇总 JSON”的结构路径；沿用 32 KiB 输出帽与 artifact 落盘；按任务形状选择，简单单步任务保持直接工具调用。 | P3 |

**明确不做：** 热清空/改写旧工具结果、热缓存 `replay_diet`、模型主动摘要/压缩工具结果（会丢失确定性且常无 marker）、ML/prose 压缩、无 marker 的截断、直接移植 SWE-Pruner Pro（需 hidden states）、仅靠抬高/降低全局帽。

### 4.3 收益与验收估算

- 全窗口工具结果生命周期池约 `$8.3`；5% 缩减约 `$0.42`，10% 约 `$0.83`（按 21,761 行、官方低峰价）。post-109 一天窗口池约 `$0.6–1.0`，10% 对应约 `$0.06–0.10`，样本尚短。
- 账本按 `toolResult` 聚合，**无法拆分 MCP/bash/codemode 各自金额**；MCP 旧 workload 约 4.8%，所以 F1 的短期金额贡献有限，主要价值是失败尾部可恢复、消除“看似完整”的 JSON 片段与统一契约。真正金额大头更可能在 bash/通用工具结果和 Code Mode 批处理。
- 验收建议（实施时）：先做 fixture 回归（超长文本、错误在尾部、合法/非法 JSON、artifact 写失败、规则文件、marker 缺失即失败），再做真实会话 A/B；若重复读/重跑率上升超过收益，按 PR #412 的教训回退。

## 5. 局限

- 外部资料为 2026 年 8–11 月快照；框架默认值会变，LatentEval 提醒应把它们当“指到常量的指针”。
- SWE-Pruner Pro 为预印本，只有两个 open-weight backbone 与四个多轮基准；+3.8/-1.2 是模型相关结果，且 +15% 墙钟时间不适合直接作为成本结论。
- WorkOS 的 32%/81% 是现场 demo，方法学未公开；Cloudflare 99.9% 是条件性 schema 基线；社区测试样本很小。Code Mode 数字不能直接外推到 fork。
- 本地消融是合成样本，百分比不能外推金额；`output_compression` 一期默认关闭，当前没有生产节省数据；CCR 检索使用率尚无 fork 观测。
- PR #412 为第三方模块与 3 个任务的小样本 A/B；其账本模拟依赖 Claude Code 的 1h cache 写价格，不能直接套到 DeepSeek relay。
- relay 的实际账单通道价目仍未核对；官方低峰价下工具结果池约 `$8.3`，若 relay 按双倍计费，金额整体放大而比例不变。
- v1.0.109 后只有 1 天数据；MCP/codemode/bash 的工具结果占比与重复读率需要 F3 观测补齐后才能分配具体预算。

## 6. 来源与快照

- 本地账本与基线：[`README.md`](README.md)、[`prototype-absorption-2027-01-02.md`](prototype-absorption-2027-01-02.md) §0.1；账本 `model-usage.jsonl`（17:20 快照）、`cache-breaks.jsonl`、`prices.cache`（官方低峰 `$0.15/$0.003/$0.60`，高峰翻倍；relay 通道价目未核对）。
- 本地原型/规划：[`../tool-output-compression-plan.md`](../tool-output-compression-plan.md)（一期/二期、消融、headroom/DCP 社区证据）、[`../oppi-pi-rich-adoption-2027-01.md`](../oppi-pi-rich-adoption-2027-01.md)、[`../agentic-loop-token-cost-2026-11/README.md`](../agentic-loop-token-cost-2026-11/README.md) §3/§4、[`../minimax-code-2026-12/README.md`](../minimax-code-2026-12/README.md)、[`../async-compaction-absorption-2026-12/README.md`](../async-compaction-absorption-2026-12/README.md)。
- fork 代码锚点（2027-01-02，v1.0.109）：`crates/codegen/xai-grok-tools/src/util/mcp_truncate.rs`、`util/truncate.rs`、`computer/local/terminal.rs`、`implementations/grok_build/bash/mod.rs`、`implementations/grok_build/read_file/mod.rs`、`implementations/grok_build/grep/mod.rs`、`implementations/grok_build/codemode/mod.rs`、`crates/codegen/xai-grok-codemode/src/types.rs`、`implementations/output_compression/{compress,runtime,store,expand}.rs`、`crates/codegen/xai-grok-shell/src/session/read_ledger.rs`。
- 外部来源：
  - LatentEval, *Tool output truncation: per-framework limits and what breaks*（2026-08-03）: https://latenteval.ai/research/tool-output-truncation
  - wmedia.es, *Truncated output in Claude Code: the test failure that never makes it back*（2026-08-29）: https://wmedia.es/en/tips/claude-code-truncated-output-tests
  - AgentPatterns.ai, *Graceful Tool-Output Truncation: The PARTIAL Signal*（2026-10-12）: https://agentpatterns.ai/tool-engineering/graceful-tool-output-truncation
  - WorkOS, *Cloudflare: Code Mode Cuts Token Usage by 81%*（2025-12-11 活动记录）: https://workos.com/blog/cloudflare-code-mode-cuts-token-usage-by-81
  - KanseiLink, *Is Cloudflare Code Mode's "99.9% Token Reduction" Real?*（2026-04-21）: https://kansei-link.com/en/insights/cloudflare-code-mode-token-verification-2026
  - Kartikay Dhar, *Cloudflare Code Mode tested: fewer tokens, right answers*（2026-11-23）: https://www.kartikaydhar.com/blog/cloudflare-code-mode-mcp-tested
  - Wang et al., *SWE-Pruner Pro: The Coder LLM Already Knows What to Prune*（arXiv:2607.18213，v2 2026-11-21）: https://arxiv.org/abs/2607.18213
  - *SWE-bench Verified context and compaction ablation*（2026-10-22）: https://huggingface.co/datasets/open-athena/swebench-context-compaction-ablation-2026-10-22
  - PIsberg/llm-fw PR #412, *feat(modules): server-side tool result clearing via Anthropic context editing*（2026-10-18）: https://github.com/PIsberg/llm-fw/pull/412
  - Gemini CLI PR #6240（2025-08-14，**大输出保存到临时文件** 的早期实现）: https://github.com/google-gemini/gemini-cli/pull/6240
