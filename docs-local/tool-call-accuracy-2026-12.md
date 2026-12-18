# 工具调用准确率加固（2026-12-18）

## 取证（最近 14 天约 54 个本机会话）

用 `C:\Users\panda\.grok\sessions\...\chat_history.jsonl` 逐条核对失败 tool_result：

| 现象 | 次数 | 归因 |
|---|---:|---|
| 模型调用 `run_command`，返回 `Tool not found: run_command` | 10 | 模型把 `run_terminal_command` 简写成 `run_command`；均来自 `deepseek/deepseek-v4.1-flash` |
| `run_term penny` 未知工具 | 1 | 工具名拼写/截断 |
| `read_file` 缺 `target_file`，模型传 `file_path`/`path` | 9 | 参数名跨 harness 迁移（Claude/Codex 用 `file_path`，OpenCode 用 `filePath`） |
| `use_tool` 缺 `tool_input`，MCP 参数平铺在顶层 | 5 | 包装器与直调形态混淆 |
| `search_replace` 报 `missing field file_path/old_string` | 3 | 原 arguments JSON 截断/非法，被 `{"raw": ...}` 兜底后误报缺字段，而非 JSON 语法错误 |

## 对照 zcode 的做法

本地 zcode 源码（`D:/CODE/ai/zcode`）：

- `packages/core/src/tool/registry.ts`：`ToolEntry.aliases` 静默解析，canonical 名称优先；注册冲突拒绝 alias；`list()`/`toContracts()` 只暴露 canonical。
- `executor/call-runner.ts` + `runtime/helpers/runtime-tools.ts` + `docs/model-tool-call-validation.md`：
  - 未知工具按顺序追加 MCP 状态、已移除内置工具的替代指引、大小写不敏感唯一匹配提示（`Tool names are case-sensitive: call <name> instead`）；
  - 参数 schema 校验按 missing/unexpected/wrong-type/other 全量分类；
  - 非法 JSON 明确报 `could not be parsed as JSON`，不进行 partial JSON 猜测修复。

## 本次实现

1. **工具名别名的注册表级解析**（`xai-grok-tools/src/registry/types.rs`）
   - `TOOL_NAME_ALIASES`：`run_command -> run_terminal_command`、`run_terminal_cmd -> run_terminal_command`（兼容旧 canonical 名）。
   - `FinalizedToolset::find_tool` 统一 exact-first：先找精确注册的 client name，再查 alias；alias 仅在其 canonical 工具已注册时生效。
   - 别名不写入 `tool_definitions()`/schema，不新增 `ToolConfig` 字段；`try_parse`/`call_raw`/`prepare_dispatch`/`get_tool_metadata`/`tool_identity`/`registered_identity`/`remap_params`/MCP wrapper 解析全部走同一查找。
   - 动态注册同名工具（如 MCP `run_command`）时精确名仍优先，不会被 alias 遮蔽。
2. **shell 层提前归一化**（`xai-grok-shell/src/session/acp_session_impl/tool_calls.rs`）
   - `execute_tool_calls` 入口与 `prepare_tool_call` 入口调用 `canonicalize_tool_call_name`，把 `call.function.name` 归一为 canonical，并记录 requested/canonical 日志。
   - 因此 `ToolStarted`/`ToolCallStarted`、ACP `ToolCall` 标题与 `x.ai/tool` meta、PreToolUse hooks、权限判定、telemetry 与 proxy 派发都看到 canonical 名；对话历史中的 provider 原始 tool call 仍保留原样（与 zcode 一致）。
3. **未知工具提示**（registry `Tool not found`）
   - 大小写敏感提示：若忽略大小写只匹配一个已注册名/active alias，追加 `. Tool names are case-sensitive: call \`<name>\` instead.`。
   - 近似拼写提示：按长度分档 Levenshtein 阈值（≤4 名 1、≤10 名 2、>10 名 3）取最近候选，追加 `. Did you mean \`<name>\`?`。
4. **`read_file` 参数名兼容**（`grok_build/read_file/mod.rs`）
   - `ReadFileInput.path` 保留序列化名 `target_file`，反序列化增加 `file_path`/`filePath`/`path` 别名；schema 仍只广告 `target_file`。
5. **非法 arguments JSON 明确归因**（shell）
   - 已知工具且 arguments 无法解析为 JSON（且不属于可恢复的 concatenated JSON）时，直接返回 `arguments are not valid JSON: ... The tool was not executed; fix the JSON syntax and retry`，不再塞入 `{"raw": ...}` 走字段反序列化而产生误导性的 `missing field ...`。
   - 未知工具仍走 `Tool not found` 路径，保留原工具的发现性错误优先级。

## 测试

- `xai-grok-tools`: alias 解析/exact 优先/canonical 缺失不命中/alias 不广告；未知工具大小写与近似拼写建议；`read_file` 路径别名反序列化与序列化保持 canonical。
- `xai-grok-shell`: `prepare_tool_call` 归一 `run_command` 并验证 `x.ai/tool` meta canonical；`read_file` 接受 `path` 别名；已知工具截断 JSON 报语法错误且不含 `missing field`；未知工具返回大小写建议。
- 本地按规则不执行 cargo；交给 GitHub Actions `build.yml` 验证。

## 暂缓候选（需后续拍板）

- `use_tool` 顶层平铺 MCP 参数自动包成 `tool_input`：需要同步改写 raw_input/raw_arguments、hook 输入与派发参数，改动面较大，单独评估。
- 参数 schema 多问题全量分类（zcode 的 missing/unexpected/wrong-type/other formatter）：当前 serde 错误已含字段名，优先级低于上述高发问题。
- 其他工具/命名空间的参数别名（`search_replace` `path` 等）：先观察本次 `read_file` 兼容后的残余错误。
