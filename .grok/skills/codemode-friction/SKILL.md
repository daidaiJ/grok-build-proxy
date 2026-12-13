---
name: codemode-friction
description: Record Code Mode (codemode tool) usability friction in its attached log. Use when a codemode script fails or feels unintuitive because of tool discovery, help()/ALL_TOOLS, tool descriptions, JSON schema, argument or return shapes, truncation, nested permission/hook/plan gates, or unhelpful error text. Triggers include codemode, Code Mode, 脚本工具, 工具 schema, 工具描述, 违反直觉, unknown tool.
when-to-use: Using the codemode tool; a codemode script hits unknown tool, schema validation, or confusing argument/return shapes; help() or ALL_TOOLS does not match the real catalog; nested gates behave differently from direct calls.
---

# Code Mode Friction Log

## 用途

把使用 `codemode` 时暴露的 harness 设计问题记录下来，供后续批量修复：工具描述、`help()`/`ALL_TOOLS`、JSON schema、参数与返回形状、错误文案、目录策略、嵌套门行为。这个 skill 只负责收集证据，不在当次任务里改 harness。

## 什么时候记录

- 脚本因工具不存在、参数名/类型不符、返回形状意外而失败。
- `help()` 或 `ALL_TOOLS` 与真实目录不一致，agent 只能靠猜。
- 工具描述或 schema 让第一次调用就选错工具、传错参数。
- 嵌套调用的权限/hook/plan 门行为与直接调用不一致。
- 错误信息无法指导恢复，例如只报 `unknown tool` 或笼统的 validation error。
- 目录排除了某类工具，但可发现的地方没有说明。

不要记录：用户脚本自身的逻辑错误、上游 5xx/限流、预期内的权限拒绝、密钥或完整文件内容。瞬时故障先重试一次，确认可复现再记。

## 流程

1. 先调用 `help()` 或查看 `ALL_TOOLS`，确认实际目录和参数；仍不清楚再记录。
2. 不要卡住：换直接工具或调整脚本完成任务，把摩擦留到任务收尾。
3. 在 `references/friction-log.md` 里搜索同类条目，避免重复：
   `rg -n "<tool_name>|<error phrase>" .grok/skills/codemode-friction/references/friction-log.md`
4. 追加一条新条目，ID 递增；只追加，不改旧条目的结论。
5. 在最终回复里说明“记录了 N 条 codemode friction”，并列出条目 ID。

## 条目模板

```markdown
### CMF-000 — 一句话标题

- Date: YYYY-MM-DD
- Harness: grok2 <version> (<hash>)
- Model:
- Category: discovery | description | schema | args | return-shape | error | gate | truncation | other
- Severity: blocks-task | wasted-attempts | papercut
- Intent: 想完成什么
- First attempt: 实际写下的脚本或调用
- Observed: 精确错误文本；必要时附 trace 行
- Expected: 一个符合 agent 直觉的行为
- Minimal repro: 最小脚本或参数
- Suggested fix: 描述、schema、错误文案或目录策略的调整建议
- Status: open
```

## 规则

- 一条只记一个问题；同类问题合并到已有条目并补充证据。
- `Observed` 用原文，保留错误类型和关键字段名。
- 路径可以保留，密钥、token、完整文件内容必须删掉。
- 条目默认 `Status: open`；只有确实随某个提交修掉时才改成 `fixed` 并附 commit。
- 批量修复完成后，把已修条目归档，不删除历史。
