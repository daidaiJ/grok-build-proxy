# Code Mode Friction Log

记录 `codemode` 使用中违反 agent 直觉、需要调整工具描述/schema/错误文案/目录策略的问题。每条默认 `open`，修掉后改成 `fixed` 并附 commit。

## Index

| ID | Title | Category | Severity | Status |
|---|---|---|---|---|
| CMF-001 | 编辑类内建工具不在 codemode 目录，错误只说 unknown tool | discovery | wasted-attempts | fixed |

## Entries

### CMF-001 — 编辑类内建工具不在 codemode 目录，错误只说 unknown tool

- Date: 2026-12-13
- Harness: grok2 1.0.91 / M3 分支
- Model: deepseek-flash
- Category: discovery
- Severity: wasted-attempts
- Intent: 在 codemode 脚本里调用 `search_replace` 修改文件
- First attempt: `search_replace(file_path=..., old_string="a", new_string="b")`
- Observed: `NameError: unknown tool 'search_replace'`。catalog 按设计只收只读内建和 MCP，编辑类工具被排除。
- Expected: `help()` 或错误文案明确说明编辑类工具不可用，并提示改用直接工具；`unknown tool` 最好附可用的相近工具。
- Minimal repro: 任意会话里 `return search_replace(file_path="/tmp/x", old_string="a", new_string="b")`
- Suggested fix: 在 `help()`/工具描述中列出被排除的类别（edit/workflow/task）；`HostCallError::UnknownTool` 的文案附带“edit tools are not exposed; use the direct tool”。
- Status: fixed in v1.0.95 (commit 93e969f9)：catalog 已纳入 write/edit/delete/move/terminal/LSP/web/MCP；未知名字给出相近工具建议，只能直接调用的工具明确提示 "direct tool ... call it directly instead"。
