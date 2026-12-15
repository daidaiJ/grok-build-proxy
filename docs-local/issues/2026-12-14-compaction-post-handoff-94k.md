# handoff 压缩完成后完成行仍显示 94k：deferred 事件用了 turn-end totalTokens

> **状态**：fixed（v1.0.93；deferred 完成行改用 shell `tokens_after`）
> **严重度**：P2（用户可见数字错误；实际压缩与 handoff 均正常）
> **发现方式**：用户提供的 TUI 原文 + `shell.compaction.completed` / ACP 事件 / pager tracker 代码对照
> **环境**：`main @ 3faaf37e`（工作区有未提交改动）；Grok 1.0.92；会话 `01a274c6-d42b-75b2-8408-b74c616bcd33`；模型 `relay/deepseek-flash`（400k window，72% 自动压缩阈值）
> **归属**：本地 pager 补丁（deferred compaction 展示），不是 handoff 压缩逻辑

## 现象

TUI 显示：

```text
Context compacted: 290.0k → 94.8k tokens (105.9s)
```

用户据此认为 handoff 压缩仍保留全量历史。实际 shell 侧压缩结果是 **289,990 → 15,575 tokens**。

## 证据

2026-12-14 这次自动压缩（本地时间 22:29–22:31 / UTC 14:29–14:31）：

| 事件 | 值 |
|---|---:|
| `auto_compact_started` | 290,007 / 400,000 tokens（73%） |
| `auto_compact_completed`（ACP） | 290,007 → **15,575**，elapsed 105,909 ms |
| `shell.compaction.completed` `tokens_before` | 289,990 |
| `tokens_after` | **15,575** |
| `freed_tokens` | 274,415 |
| `summary_chars` / `summary_budget_tokens` | 8,755 / 32,000 |
| `summary_capped` / `truncated` | false / false |
| `input_overflow_retries` | 0 |

压缩后的 checkpoint 只有 6 条消息，合计 41,334 字符：system 9,854、user_info 6,536、relay_anchor 286、user_query 116、交接卡 10,223、skills reminder 14,319。全量历史 425 items / 991,950 字符外置在 `.handoff/auto-compaction/01a274c6-....jsonl`（约 1 MB），没有注入模型上下文。

压缩后第一个主回合请求的 `prompt_tokens` 是 **20,540**（14:31:22），不是 94.8k。之后 `meta.totalTokens` 随新回合增长：15,715 → 22,219 → … → **94,842**（14:49:30）。TUI 的完成行在 **turn end** 才 flush，于是把 94,842 当成了“压缩后”的 token 数。

## 根因

代码链路：

1. `AutoCompactCompleted` 到达 pager：
   `crates/codegen/xai-grok-pager/src/app/acp_handler/session_notification.rs:1725`
   调用 `session.defer_compaction(tokens_before, tokens_after, elapsed_ms)`（`:1743`）。
2. 之后每条带 `_meta.totalTokens` 的通知都会走
   `crates/codegen/xai-grok-pager/src/app/acp_handler/mod.rs:198-200`
   → `confirm_context_used(agent, tokens)`。
3. `confirm_context_used` 调 `note_context_used`：
   `crates/codegen/xai-grok-pager/src/acp/tracker.rs:641`
   每次都用最新的 `used` 覆盖 `pending.last_used`，没有“只认压缩后第一次确认值”的停止条件。
4. turn 结束 `finish_turn`：
   `crates/codegen/xai-grok-pager/src/acp/tracker.rs:1049-1053`
   `tokens_after: pending.last_used.unwrap_or(pending.estimate_after)`。

这次压缩发生在长回合中，完成事件被 deferred 到回合结束才渲染。期间 `last_used` 被后续上下文增长反复覆盖，最终 94,842 覆盖了压缩时的 15,575/首个确认值 15,715。**压缩本身没有问题，错的是完成行的取值。**

注意：压缩完成后的第一条 `meta.totalTokens` 可能是压缩前的陈旧值（14:31 的 tool_call_update 仍带 289,990），所以简单改成“只记录第一次”会把 289,990 记进去；修复需要时间戳/事件序号门控，或取压缩后观察到的最小值。

## 修法建议

优先级从高到低：

1. **直接用压缩时的 `tokens_after`** 渲染完成行，不再用 `last_used` 覆盖；`estimate_after` 已经是 shell 给出的权威压缩结果（15,575）。
2. 如果仍想显示“首个真实请求”的确认值：在 `PendingCompaction` 里记录完成时间/事件序号，只接受晚于该时间的第一条 `meta.totalTokens`，然后冻结，不再被后续增长覆盖。
3. 或者不 defer：`AutoCompactCompleted` 到达时立即用 `tokens_after` 渲染，活动条随后由实时 `totalTokens` 单独刷新。
4. 回归测试：`AutoCompactCompleted(tokens_after=15_575)` 后依次 `confirm_context_used(15_715)`、`confirm_context_used(94_842)`，完成行应显示 15,715（或 15,575），不能显示 94,842。现有的
   `deferred_compaction_flushes_confirmed_count_over_estimate_refresh`
   （`session_events.rs:962`）只覆盖单次确认，补多更新用例即可复现。

## 结论

- handoff 压缩正常：289,990 → 15,575，全量历史外置，模型上下文只有有界交接卡。
- 94.8k 是 pager deferred 完成行误用了 turn-end 的实时上下文；不是压缩残留，也不是全量历史回灌。
- 用户可见影响：压缩看起来“没缩多少”，容易诱发重复手动压缩；P2 显示/行为问题，无数据丢失。

## 未证实假设

无。用户提供的 TUI 原文与日志/代码链路一致；`shell.compaction.completed` 与 ACP `auto_compact_completed` 的 `tokens_after` 都是 15,575。

## 复核方法

```bash
grep 'shell.compaction.completed' ~/.grok/logs/unified.jsonl | tail -1
grep 'idle_microcompact.skipped' ~/.grok/logs/unified.jsonl | tail -1
ls -lh .handoff/auto-compaction/01a274c6-d42b-75b2-8408-b74c616bcd33.*
```

代码锚点：

```text
crates/codegen/xai-grok-pager/src/acp/tracker.rs:628   defer_compaction
crates/codegen/xai-grok-pager/src/acp/tracker.rs:641   note_context_used
crates/codegen/xai-grok-pager/src/acp/tracker.rs:1049  finish_turn flush
crates/codegen/xai-grok-pager/src/app/acp_handler/session_notification.rs:1725  AutoCompactCompleted
crates/codegen/xai-grok-pager/src/app/acp_handler/mod.rs:198  confirm_context_used
crates/codegen/xai-grok-pager/src/app/acp_handler/tests/session_events.rs:962  deferred 单次确认测试
```

## 修复（2026-12-15，v1.0.93）

- 采用建议 1：deferred 完成行固定使用 `AutoCompactCompleted.tokens_after`
  （`PendingCompaction.estimate_after`），删除 `last_used` 与 `note_context_used`。
- `confirm_context_used`（`meta.totalTokens` 路径）只刷新实时 context bar，不再
  覆盖压缩完成行的数字。
- 回归测试：`deferred_compaction_uses_shell_tokens_after_across_later_context_updates`
  覆盖 `AutoCompactCompleted(15,575)` → `confirm_context_used(15,715)` →
  `confirm_context_used(94,842)`：完成行保持 `15,575`，context bar 实时值仍更新到
  `94,842`。原 `deferred_compaction_flushes_confirmed_count_over_estimate_refresh`
  已替换。
- 改动文件：`crates/codegen/xai-grok-pager/src/acp/tracker.rs`、
  `app/agent.rs`、`app/acp_handler/session_notification.rs`、
  `app/acp_handler/tests/session_events.rs`；随 v1.0.93 发版，见
  `docs-local/PATCHES.md` 八十九期。
