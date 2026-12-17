# Code Mode Friction Log

记录 `codemode` 使用中违反 agent 直觉、需要调整工具描述/schema/错误文案/目录策略的问题。每条默认 `open`，修掉后改成 `fixed` 并附 commit。

## Index

| ID | Title | Category | Severity | Status |
|---|---|---|---|---|
| CMF-001 | 编辑类内建工具不在 codemode 目录，错误只说 unknown tool | discovery | wasted-attempts | fixed |
| CMF-002 | codemode 禁用 OS/subprocess 访问，工具描述未提示 | description | wasted-attempts | open |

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

### CMF-002 — codemode 禁用 OS/subprocess 访问，工具描述未提示

- Date: 2026-12-17
- Harness: grok2 1.0.98 (39da6f0171a1)
- Model: grok-build
- Category: description
- Severity: wasted-attempts
- Intent: 在 codemode 脚本里用 `subprocess.run(["bash", "-lc", ...])` 批量跑命令行检查
- First attempt: `import subprocess; subprocess.run(["bash", "-lc", "wc -l ..."], ...)`
- Observed: `code_mode: error (script) in 1 ms; 0 tool calls` / `error: script: PermissionError: OS access is disabled in Code Mode (line 1)`
- Expected: codemode 工具描述或目录说明提前说明脚本处于无 OS/文件/进程能力沙箱，只能用嵌套工具；或错误文案直接建议改用直接终端工具。
- Minimal repro: `import subprocess` 后任意调用（或 `import os` 访问 OS）。
- Suggested fix: 在 codemode 工具描述/catalog prompt 中明确 "no OS/subprocess access"；`PermissionError` 文案附 "use the direct run_terminal_command tool"。
- Status: open
