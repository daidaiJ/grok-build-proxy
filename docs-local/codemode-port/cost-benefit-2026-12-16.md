# Code Mode 成本收益实测（2026-12-16）

数据来源：`~/.grok/logs/unified.jsonl`、`~/.grok/cache/model-usage.jsonl`、会话
`01a27dcd`（v1.0.96）的 `chat_history.json`、`tool_definitions.json` 等。`codemode-usage.jsonl`
在 v1.0.97 会话尚无真实调用，未用于本文。

## 实测（单会话 `01a27dcd`）

| 指标 | 数值 |
|---|---|
| 模型调用 | 97 次；prompt 12,673,175 tokens（缓存 88.7%），completion 119,894；按 deepseek-flash 价约 $0.32 |
| codemode 调用 | 23/175 工具调用（13%），23/23 成功；87 嵌套调用（read_file 43、grep 36、run_terminal_command 8），0 失败，累计 41s |
| 载荷 | 嵌套原始 1,183,307 B（~295.8k tok）→ 返回 353,355 B，实测注入 84,808 tok；节省 211,019 tok（-71%） |
| 固定开销 | 工具定义 7,923 B ≈ 1,981 tok/次；97 次共 192k prompt tokens（1.5%），缓存下增量成本约 $0.003 |
| 步数 | 87 嵌套压进 23 槽；按本会话 1.27 调用/步折算少 ~45 次模型往返，粗估省 $0.12–0.15 + ~15 分钟延迟 |

粗估净收益 $0.15–0.20（约该会话模型成本 $0.32 的 50–60%，扣除要约 $0.003 开销）。

## 采用与限定

- 12-15 至 12-16 暴露 codemode 的 4 个会话中仅 1 个调用（`01a27dcd`）；
  未调用会话仍付固定定义开销（约 $0.0004/14 次调用，缓存价）。
- 该会话是 codemode 实现/CI 会话，工作量偏读代码查证，存在选择偏差。
- 嵌套只覆盖查询侧；`search_replace` 50 次、`write` 1 次均为直接调用，编辑
  侧收益未验证；直接工具并行批处理会压缩步数收益，载荷节省仍成立。
- v1.0.97 账本/`/stats` 已部署但尚无真实数据验证。

## 参考与缺口

- 采用 Codex 的 BM25 检索、schema 字节上限、pi/opencode `// @options` 式首行
  限额 pragma（v1.0.98 落地：`# @codemode: {...}` / `# @options:`）。
- 未采用：按模型默认 `CodeModeOnly` 曝光、延迟声明 + `tool_search` 隐藏声明、
  `yield_time_ms`/`wait` 增量输出、worker 进程隔离。
- 后续实测：`docs-local/codemode-port/recent-session-benefits-2026-12-21.md`（12-21 会话 `01a29787`：65 次运行 / 75 嵌套 / 0 失败）。
