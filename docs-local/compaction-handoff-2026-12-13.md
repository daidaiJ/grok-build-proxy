# 压缩衰减修复：有界交接卡 + `.handoff` 全量历史（2026-12-13）

## 症状

长程任务多次自动压缩后，压缩结果越来越大；到后期压缩前后的上下文差距很小，甚至刚压完
又接近阈值。用户观察：“越压越衰减，最后基本上不会让上下文窗口变小”。

## 证据

本机长会话 `01a26a97-3a03-70d1-923a-3568d78075b9` 的压缩检查点：

| 代次 | 摘要字符数 | 压缩后 tokens |
|---|---:|---:|
| generation 1 | 14,976 | 15,571 |
| generation 2 | 21,638 | 18,044 |

第二代新增内容只有一个 77 字符的用户问题，摘要却增长 44%。压缩历史固定项（system
9,040 + user_info 9,443 + skills reminder 14,319 字符）约 33k 字符，不会随压缩变小。

## 根因

1. **提示词要求累加**：旧提示词明确写
   “treat it as authoritative … carry its still-relevant information forward … so nothing
   important is lost across successive compactions”。
2. **逐文件全文 + 全部用户消息**：第 3 节要求每个文件附完整代码片段，第 6 节要求列出
   全部用户消息。旧摘要因此成为新一轮摘要的“下限”，每轮只增不减。
3. **只有最小长度校验**：代码侧 `MIN_SUMMARY_SEED_CHARS = 500` 只拒绝过短摘要，
   没有上限；模型输出多长就保留多长。

结果：N 轮压缩后的上下文 ≈ 固定前缀 + 单调增长的摘要。摘要足够大时，压缩释放的
token 越来越少，最后进入“压完仍接近阈值”的空转。

## 修复设计

按 handoff 思路，把压缩结果从“历史摘要”改成**有界交接卡**：

- **交接卡只保留继续工作所需**：原始目标、背景 spec/约束、关键步骤（每步一行，带
  commit/CI/命令证据）、当前状态、活跃文件、待办与下一步、恢复指针。
- **旧摘要只作被覆盖的草稿**：明确“rewrite, not extend”；旧摘要长度是上限而非目标；
  已完成、过时、可从工作区/记忆/记录恢复的细节一律丢弃。
- **强制预算**：提示词目标 4,000–8,000 字符，硬上限 12,000 字符；代码侧
  `cap_compaction_summary` 仍然兜底，保留头（目标/状态）与尾（当前工作/下一步），
  中段用省略标记 + 恢复指针替代。
- **全量历史外置**：每次压缩把上一代摘要之后的新增会话项追加写入
  `<workspace>/.handoff/auto-compaction/<session>.jsonl`；每个块有稳定 marker 头
  （`grok_compaction_handoff`）、代次与绝对索引。多个块拼接即全量历史，避免每轮
  复制整段历史。交接卡追加该文件指针。
- **元信息索引**：同目录 `<session>.index.jsonl` 每块一行，记录代次、触发方式、
  `line_start`/`line_end`、`byte_start`/`bytes`、工具名、人类用户消息 preview
  （含精确行号）与条目计数。agent 先 grep/过滤索引，再只读命中块的
  `line_start..line_end`，避免为了召回把整段历史读进新上下文。
- **运行时引导**：内置 `templates/prompt.md` 增加 `<context_recovery>` 段，明确
  “先查索引、只取行区间、只读、不要整文件读入”；用户文档同步更新。用户 handoff
  skill 增加只读旁路 `references/compaction-recovery.md`，即使 agent 误入 skill
  也不会把自动记录当用户交接去改写/归档。
- **恢复路径**：`.handoff` 写入失败时退回 session transcript / segment store 指针；
  `.handoff` 目录内自动写 `.gitignore`（`*`），不进入仓库。
- **开关**：`GROK_COMPACTION_HANDOFF=0` 关闭自动 `.handoff` 记录；默认开启。
- **提示词单一来源**：shell 的 `detailed_compaction_prompt` 改为调用
  `xai-grok-compaction::build_summary_prompt`，不再维护第二份内联模板。

## 代码改动

| 文件 | 改动 |
|---|---|
| `crates/common/xai-grok-compaction/src/code_compaction/templates/full_replace_summary_prompt.txt` | 重写为有界交接卡模板 |
| `crates/common/xai-grok-compaction/src/code_compaction/prompt.rs` | 更新提示词语义测试 |
| `crates/codegen/xai-grok-shell/src/session/helpers/session_compact.rs` | 内联模板改为调用共享 `build_summary_prompt` |
| `crates/codegen/xai-chat-state/src/compaction_utils.rs` | `MAX_COMPACTION_SUMMARY_CHARS = 12_000`、`cap_compaction_summary` |
| `crates/codegen/xai-chat-state/src/compaction_utils_tests.rs` | 上限、头尾保留、多字节、0 预算测试 |
| `crates/codegen/xai-grok-shell/src/session/helpers/compaction_handoff.rs` | `.handoff` 追加记录、marker、索引文件、指针、测试 |
| `crates/codegen/xai-grok-shell/src/session/compaction.rs` | 应用预算；写 `.handoff`；把指针拼进压缩卡；`summary_capped` / `handoff_path` 遥测 |
| `crates/codegen/xai-grok-agent/templates/prompt.md` | 新增 `<context_recovery>`：先查索引、只读行区间、记录只读 |
| `crates/codegen/xai-grok-agent/src/prompt/prompt_encrypted.rs` | 由 `scripts/encrypt_templates.py` 重新生成 |
| `crates/codegen/xai-grok-pager/docs/user-guide/17-sessions.md`、`29-local-enhancements.md` | 用户可见的 handoff/index 说明与查询示例 |
| `~/.grok/skills/handoff/`（仓库外） | 增加 `references/compaction-recovery.md`，并在 SKILL/writing/recovery 顶部加只读旁路警告 |

## 同类实现对照（2026-12-13 调研）

- **Codex**：摘要替换上下文，完整 rollout/session JSONL 留在磁盘；摘要内部不带指针，
  恢复依赖会话文件与 resume。属于“分离全量、指针隐式”。
- **Kimi Code**：最强恢复设计——agent 的 `wire.jsonl` 追加式 journal，压缩后自动
  附加 `## Context Recovery` footer，给出每个压缩窗口的精确行号范围与阅读指南。
- **本项目**：采用 Kimi 的“全量外置 + 行号索引”骨架，并把指针显式写进压缩卡；
  额外提供 `.index.jsonl` 元信息行（工具名、用户消息 preview、byte range），
  让 agent 先过滤索引再按行区间取块。

## 验收

- 单测：`xai-chat-state` 的 cap 测试、shell 的 handoff/index 测试、共享 prompt 测试。
- 索引：每个块在 `.index.jsonl` 恰有一行；`line_start/line_end` 与历史文件行号一致；
  `tools`、`user_messages[].line/preview`、`counts`、`byte_start` 可用于筛选与定位；
  索引缺失时块头仍可定位。
- 运行时引导：压缩卡指针包含索引路径与查询命令；内置 agent prompt 含
  `<context_recovery>`；handoff skill 误入时走只读旁路。
- 事件：`shell.compaction.completed` 新增 `summary_raw_chars`、`summary_capped`、
  `handoff_path`；span 新增对应字段。
- 长程观察：连续压缩后 `tokens_after` 应稳定在固定前缀 + ≤12k 字符交接卡附近；
  `summary_capped` 只在模型超预算时为 true；`.handoff` 文件按代次追加、无整段重复。
- 回归：压缩失败不写 `.handoff`、不影响原有失败/重试路径；`GROK_COMPACTION_HANDOFF=0`
  时行为退回旧恢复路径。

## 风险

- `.handoff` 记录包含完整会话内容（可能有密钥/隐私），只写在本机工作区并自动
  `.gitignore`；需要跨设备同步时由用户显式管理。
- 12k 字符上限会丢失旧细节，恢复依赖 `.handoff`/segment/transcript 指针；这是有意的
  上下文经济性取舍。
- 旧会话恢复/分支回放仍使用既有 checkpoint；新逻辑只影响后续压缩。
