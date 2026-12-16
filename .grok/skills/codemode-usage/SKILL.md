---
name: codemode-usage
description: 判断何时用 codemode 脚本批量调用本会话工具（读/写/编辑/搜索/终端/LSP/MCP），给出可运行模板（批量读、批量改、终端/异步并发、持久 cell/store）与失败回退。
when-to-use: A turn needs 2+ tool calls (read/write/edit/search/terminal/MCP), batch cross-file edits and checks, pagination or code-side filtering/aggregation of tool output, parallel async reads via asyncio.gather, or state that should persist across scripts (cells / store). Skip for a single direct tool call and for orchestration tools (task/workflow/plan/ask/monitor/scheduler).
---

# Code Mode 使用引导

`codemode` 在 Monty（Python 子集）里执行脚本，脚本可以调用本会话的全部脚本化工具：读、写、编辑、删除、移动、搜索、终端、LSP、Skill、后台任务、memory、web 和所有 MCP 工具。只有 `return` 值、`print`/`text()` 输出、warnings 和出错/多调用时的短 trace 回到对话；中间结果留在脚本里。

## 何时优先用

满足任一条就优先用 codemode，而不是逐个直接调用：

- 同一轮要完成 **2 个以上** 工具调用：多文件读取、搜索汇总、批量编辑后立刻跑测试/构建；
- 需要对多个 `read_file`/`grep`/`list_dir`/MCP 结果做合并、去重、排序、统计，或只回传筛选后的片段；
- 需要循环/分页调用同一个工具（按页拉取 MCP、按路径列表逐个处理）；
- 多步编码动作有中间状态（先搜再改再验证），脚本变量或持久 cell 串起来比多轮模型调用省 step；
- 单个构建/测试命令超过默认 30 s 限制时，按次传 `timeout_ms` 延长（上限 600000，见限制说明），或在脚本首行写 `# @codemode: {"timeout_ms": 600000}`（`# @options:` 同义）；显式输入字段优先；
- 多个只读调用相互独立，可用 `await asyncio.gather(...)` 并发执行（受 `max_parallel` 限制，默认 4）。

## 何时不要用

- 只需要一次 `read_file`/`search_replace`/`run_terminal_cmd`/MCP 调用：直接调用少一层包装，更快；
- 编排/计划/媒体类工具始终只能直接调用：`task`、`workflow`、`use_tool`、`search_tool`、`enter_plan_mode`、`exit_plan_mode`、`ask_user_question`、`monitor`、`goal_update`/scheduler、图像/视频生成、`feedback`；
- 子代理会话（`codemode_depth_exceeded`：codemode 只在顶层会话可用）；
- 需要用户交互确认的调用：嵌套调用会走同一套权限/plan/hook 门，脚本里被拒绝会抛异常，直接调用通常更清楚。

## 工具契约与静态目录

- 工具签名已静态注入在 `codemode` 工具描述里（pinned 工具优先：`read_file`、`search_replace`、`run_terminal_command`、`grep`、`list_dir`），无需先猜；被预算截断的其余工具名会列在 footer，可用 `help("name")` 看完整参数说明，用 `search("keyword", limit=10)` 做 BM25 排序（名称/参数/描述）的检索（结果含 `signature` 和 `callable`；超大 schema 的签名单条上限 1 KiB 并提示 `help("name")`），`ALL_TOOLS` 列出 wire 名、签名和简述。
- 调用方式与直接工具同名同参数：`read_file(target_file="Cargo.toml", limit=80)`；
- 如果 schema 参数名不是合法 Python 标识符（如 grep 的 `-i`/`-A`），会生成归一化别名并在签名/`help("name")` 中标注（如 `-i` → `_i`）；可以直接用别名调用 `grep(pattern="x", _i=True)`，也可以用 `**{"-i": True}` 传原始 key；
- 每个工具返回 `{"text": "...", "output": ...}`：`["text"]` 是模型可见文本，`["output"]` 是结构化输出；
- 未知名字会报 `NameError` 并给出相近工具名；`search`/`help` 对只能直接调用的工具会标记 `callable: false` 或给出 direct-tool 提示；
- 嵌套调用经过与直接调用相同的 PreToolUse hook、plan-mode、权限审批、dispatch 和 PostToolUse hook；被拒绝或工具失败抛 Python 异常，可 `try/except` 捕获后回退。

## 用法模板

批量读取 + 裁剪输出：

```python
paths = ["Cargo.toml", "README.md", "docs-local/PATCHES.md"]
out = {}
for p in paths:
    r = read_file(target_file=p, limit=80)
    out[p] = r["text"][:1500]
return out
```

批量搜索并汇总：

```python
roots = ["crates/codegen/xai-grok-shell/src", "crates/codegen/xai-grok-tools/src"]
hits = {}
for root in roots:
    r = grep(pattern="scheduler", path=root)
    hits[root] = r["text"][:2000]
return hits
```

编辑后验证（写/终端工具同样在目录里）：

```python
edit = search_replace(file_path="src/lib.rs", old_string="old", new_string="new")
check = run_terminal_cmd(command="cargo check -p my-crate", is_background=False)
return {"edited": edit["text"][:400], "check": check["text"][-1500:]}
```

异步并发只读调用（每个调用都要 `await`，否则会返回未解析的 future）：

```python
import asyncio
files = ["a.rs", "b.rs", "c.rs"]
results = await asyncio.gather(*[read_file(target_file=p, limit=60) for p in files])
return {p: r["text"][:800] for p, r in zip(files, results)}
```

持久 cell（变量跨调用保留）与 session store：

```python
# 第一次：cell="work"
files = list_dir(target_directory="src")["text"].splitlines()
store("last_count", len(files))
return len(files)

# 下一次（同一会话）：cell="work"
return {"files": len(files), "last": load("last_count")}
```

`yield_control(value)` 在 cell 内暂停，之后用 `codemode(cell="work", action="wait")` 继续，`action="terminate"` 删除 cell。`store(key, value)` / `load(key)` 是会话级持久存储（默认 200 项 / 1 MiB 上限），one-shot 脚本与 cell 共享。

## 辅助函数（不计工具调用次数）

- `help("name")` 返回完整参数文档；`help(topic)` 返回 BM25 排序后的匹配项；`search(query, limit=10)` 按 BM25（名称/参数/描述，精确名与前缀加权）检索并返回 `signature`、`callable`；`ALL_TOOLS` 列出 wire 名、签名与简述；
- `text(value)`：把文本追加到 `output` 并返回字符串；
- `image(data_uri)`：登记 base64 图片 data URI（每次最多 5 张，追加在结果文本末尾）；
- `exit(value)`：提前结束脚本并返回 value；
- `store(key, value)` / `load(key)`：会话持久存储；
- `yield_control(value)`：仅在 `cell` 内暂停，等待 `wait`。

## 结果形状与限制

- 结果头：`code_mode: ok|error (<kind>) in N ms; N tool call(s)`；成功且只有单次嵌套调用时不打印 trace，多调用或失败时附简短调用 trace（最多 20 行）；
- `result:` 为 `return` 值（字符串直接原样输出），`output:` 为 `print`/`text()`，有截断/暂停时显示 `warnings:`；
- 默认限制：30 s 墙钟、50 次嵌套调用、32 KiB 返回文本、64 KiB 代码、4 并发；可在 `[codemode]` 配置。长任务按次传 `timeout_ms`（clamp 到配置上限，默认 600000），需要更多输出按次传 `max_output_bytes`（默认 32768，clamp 到上限 262144）；也可在脚本首行写 `# @codemode: {"timeout_ms": ..., "max_output_bytes": ...}`（`# @options:` 同义，显式字段优先，非法 JSON、未知字段或 0 会报 `codemode_invalid_input`）；配置项为 `timeout_ms` / `max_timeout_ms` / `max_output_bytes` / `max_output_bytes_cap`；
- 持久 cell：每会话默认最多 16 个活跃 cell（`max_cells`），空闲超过 30 分钟（`cell_idle_timeout_ms`）会在后续调用前回收；超限返回 `codemode_cell_limit`。用完及时 `action="terminate"` 释放；
- 嵌套调用为进度会发合成 ACP tool-call 更新（id `codemode:<parent>:<seq>`，meta 带 `codemode: true`），不写入会话历史；
- 观测日志：`shell.codemode.started` / `completed` / `failed` / `nested_call`；`/stats` 与 `~/.grok/cache/codemode-usage.jsonl` 提供近 30 天 codemode 汇总（runs/failed/nested calls/avg duration/tool 分布）。

## 失败回退

1. 单次调用或编排/计划类工具：立即改用直接工具；
2. 名字不确定：看工具描述里的静态签名，或 `search("keyword", limit=10)` / `help("name")`；
3. 写/编辑/终端被权限、plan-mode 或 hook 拒绝：把原因带回，改直接工具或向用户确认；
4. 输出超 32 KiB：缩小返回值（只回传字段/计数/前 N 行），确需更多时按次传 `max_output_bytes`（受上限 clamp）；
5. 异步脚本报 awaitable 类型错误：检查是否漏了 `await`，或脚本里混用了同步与异步调用（不确定就改回同步逐次调用）；
6. 遇到违反直觉的 schema、错误文案或目录限制：按 `codemode-friction` skill 记录到 friction log，不要卡住任务。
