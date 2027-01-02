# Grok Build 社区增强版（`grok2`）

[Grok Build](https://x.ai/cli)（`grok`）的社区 fork。本 README 的主线是**相对上游 grok build 改了什么**：功能矩阵、开箱默认值、配置入口和验证方式。上游同步基线记录在 [`SOURCE_REV`](SOURCE_REV)，每一笔本地改动登记在 [`docs-local/PATCHES.md`](docs-local/PATCHES.md)。

二进制发行名是 **`grok2`**，与官方 `grok` 并存互不干扰；自动更新默认关闭，官方安装器不会覆盖本构建。上游命令、配置路径和字段名保持兼容，文档里的 `grok` 对应本 fork 的 `grok2`。

如果你只关心“比上游改了什么”，先看下面的差异总表；每一项的用法在后面按领域展开。

- [差异总表](#差异总表)
- [当前实现状态](#当前实现状态)
- [快速开始](#快速开始)
- [模型与网关](#模型与网关)
- [成本与上下文](#成本与上下文)
- [定时任务与客户端循环检测](#定时任务与客户端循环检测)
- [Code Mode（实验）](#code-mode实验)
- [LSP](#lsp)
- [TUI 与交互](#tui-与交互)
- [Workflow、子 agent 与 hooks](#workflow子-agent-与-hooks)
- [Windows](#windows)
- [观测与诊断](#观测与诊断)
- [默认与开关差异](#默认与开关差异)
- [配置速查](#配置速查)
- [CLI 与斜杠命令增量](#cli-与斜杠命令增量)
- [与上游同步、构建与开发](#与上游同步构建与开发)
- [来源与许可](#来源与许可)

## 差异总表

图例：**默认** = 开箱生效；**配置** = 改 `config.toml`；**命令** = 手动触发；**实验** = 需 feature/环境变量；**设计** = 已定稿未实现。

| 领域 | 上游 grok build（基线） | 本 fork（`grok2`） | 生效方式 |
|---|---|---|---|
| 第三方模型 | 以 xAI 登录/内置模型为主，自定义模型要手写完整条目 | BYOK 一等公民：`[model_providers]` provider 级默认、三种 `api_backend`、`api_key`/`env_key`、`[auth_provider]` 动态铸 token；有任意 BYOK 凭据就不弹登录；`/auth` 五步写回配置 | 默认 + `/auth` |
| 模型目录/价格 | xAI 模型目录 | models.dev 主源 + OpenRouter 兜底；`/stats` 美元成本、`/model` 选择器目录详情、`accepts_images`/`reasoning_efforts` 能力回填 | 默认 |
| 供应商套餐用量 | SuperGrok 额度 | `/usage` 显示 7 家套餐/余额：OpenCode Go、Command Code、智谱 GLM、Kimi、MiniMax、DeepSeek 官方余额、Cline Pass | 默认 |
| 用量/性能报表 | 基础统计 | `/stats` 5h/日/周/30 天 × 模型/用途/会话，缓存命中、缓存断崖（含 `new_turn_cold`/`idle_expiry`/`dilution`，记录 `cachedDropTokens`，跳过 `prompt_tokens=0` 退化样本）、TTFT/TPS p50/p90、API 成本、Code Mode 汇总；账本含 turn/step/stopReason/attempts；`grok2 stats` CLI 同源 | 默认 |
| 国模流式兼容 | OpenAI 兼容基线 | `reasoning_content`/`reasoning`/`reasoning_text` 别名、think 标记剥离与回填、Responses 非标事件/keepalive/未知非终止帧容错、缺失工具 id 合成、扁平缓存命中字段；推理投影卫生（跨模型/backend 丢弃 encrypted reasoning、尾部/无正文 reasoning 丢弃、`reasoning_reset` 持久化标记）与 400 一次性剥离修复重试 | 默认 |
| 工具调用准确率 | 原始工具名/参数名，无别名与拼写提示 | `run_command`/`run_terminal_cmd` → `run_terminal_command` 静默别名；参数别名补齐：`read_file`（`file_path`/`filePath`/`path`、`offset` 别名 `start_line`/`line`、`limit` 别名 `lines`/`max_lines`）、`search_replace`（`path`/`oldString`/`newString`/`replaceAll` 等）、`write`（`path`/`contents` 等）、bash（`cmd`/`script`、`timeout_seconds` 等秒→毫秒）；缺参报错列出缺失、未知与全部期望参数；未知工具给大小写/近似拼写建议；已知工具非法 JSON 直接归因；路径不存在给全仓相似建议（≤3 条）；`grep` 拦截空/`.*` 通配、支持多 `glob` 与 `exclude`、Content 结果附续读 footer；`search_replace` 精确未命中时自动剥离 read 行号前缀重试（唯一匹配才应用） | 默认 |
| 工具结果错误态 | 仅工具文本结果 | `ToolResultItem.is_error` 贯通：Anthropic `tool_result.is_error`（仅 true 序列化）、Hook `PostToolUseFailure` 与 `ToolOutput::is_error()` 同源、旧会话冷恢复缺字段默认 false；`grep` exit 1 不置错 | 默认 |
| 工具结果呈现 | 纯成功句、无路径图像占位、按字符 50/50 截断 | `search_replace` 回显带行号的 `-`/`+` 变更行片段（≤3000 字符，超出提示重读；`replace_all` 报次数）；`write` 成功句附 `(N lines, M bytes)`；图像结果标 `Image <path> [<mime>]`；bash 进度 `\r` 折叠（CRLF 归一）、1/3 头 + 2/3 尾按行边界截断与行号范围 marker、截断快照 `<stem>.full.log` 与续读提示、超时可行动说明与 ≥30s `[took X]` | 默认 |
| Bash 护栏 | 无 | 前台顶层长 `sleep`（≥25 s）在 hook/权限之前直接拒绝并提示改后台；`FOO=1 sleep`、`timeout 40 sleep`、复合命令、`run_in_background`/`timeout: 0`/`block_until_ms: 0` 放行 | 默认 |
| 网关/网络 | 环境变量代理 | `[network]` host 后缀代理、单模型 `use_proxy`、IP 自签证书放行、`${session_id}` 会话亲和头、provider 级 `extra_headers`/`env_http_headers`/`query_params` | 配置 |
| 视觉桥 | 纯文本模型收到图片通常报错 | 主模型 `accepts_images = false` 时，用户图/工具图经 `[models] image_description` 识图模型转写；BYOK 必须显式指定，缺省剥图并提示 | 配置 |
| 上下文压缩 | 摘要套摘要，长度逐代增长 | 有界交接卡 + `.handoff` 全量历史/索引 + zcode 式 21k–32k token 硬帽；`/compact <instructions>` 保留重点；`/compress-fast` 零模型调用清旧工具结果；首条用户消息逐字 pin、保守 token 估算、窗口挤压收缩到最近 assistant + `[Tool result omitted for compaction]` 占位；完整历史+输出预算放得下时优先单 pass 尾部指令复用前缀缓存，窗口紧张才 two-pass | 默认 + 命令 |
| 长回合成本 | 无 | replay diet（默认开，阈值 20 calls/200k prompt）、idle-wait LLM 压缩、冷窗口 deterministic microcompaction（默认开）、阈值空闲压缩（实验） | 默认/配置 |
| 工具输出压缩 | 无 | headroom 风格压缩 bash/MCP 结果，`exit_code`/`stderr` 无损；原文存 `<<ccr:HASH>>`，`expand_output` 取回 | 配置（默认关） |
| 定时任务 | interval 型 scheduler | `/loop` 支持间隔与 `19:00`/`weekdays 19:00`、TUI 预览；scheduler 工具直挂；host 常驻计划 `grok schedule` S1–S3（cron/interval/once、SQLite 台账、HMAC 签名、gate、headless/timer 交付） | 默认/命令 |
| Code Mode | 无 | `codemode` 脚本工具：全内建 + MCP 目录（含写/编辑/终端/LSP/Skill/后台任务）、`search()` BM25 / `help("name")` / `ALL_TOOLS`、参数别名与 1 KiB 声明帽、`asyncio.gather`、持久 cell 与 `store(..., desc)`、按次限额与首行 pragma、结构化返回值缩短 + `tool-outputs` 落盘、压缩后 store 键摘要；`[codemode] enabled` 或 `GROK_CODEMODE=1` 开启 | 实验 |
| LSP | `lsp` 工具默认关 | 默认开；8 个只读 op + `lsp_rename`；5 语言 builtin 检测；`/lsp` 面板；懒启动；诊断被动回喂 | 默认 |
| TUI | 英文、6 套主题 | 中文 i18n（1400+ 条）、20 套主题、rewind 分支树、`/style`、欢迎屏、等待文案、通知、队列 Send now（Steer 下走插话）、状态行 | 默认/配置 |
| 远程 WebUI | 无 | `grok agent gateway` LAN 网关（API-only：`grok-gateway/1` 领域协议 + ACP stdio 桥接 + 会话/审批/队列状态机、TCS 薄桥接契约预留）；可交互 WebUI 为独立 fork `grokwebui`（T3 Code 裁剪，聚焦 grok、手机平板优先），按 TUI/WebUI 共用 leader 会话方向演进 | 命令 |
| Workflow/子 agent | 基础编排 | workflow 可见输出原位编辑/隐藏、子 agent 工具面白名单、跨供应商模型组、headless 拒绝续跑 | 配置/命令 |
| Hooks | 7 事件 | 新增 `BeforeModelCall`（出站消息改写）与 `PostCompact`（压缩后重注入）；`PostToolUseFailure` 统一按工具结果 `is_error` 路由 | 配置 |
| Windows | 通用实现 | `[shell] backend` 五选一（pwsh/powershell/bash/gash/cmd）、protoc/路径/identity 修复、测试门控 | 配置/默认 |
| 观测/诊断 | 基础 | 用量账本 purpose/session、缓存断崖、`/loop-detect`（含流内回复循环守卫 record-only、同错族 `same_error_family` 与 Code Mode 子调用投影）、Code Mode 账本 `codemode-usage.jsonl`、`[api_dump]`、状态行 `api-calls`/`api-retries`/`cache-misses`/`perf` | 默认/配置 |
| 默认值 | 上游 | 中文、状态行开、LSP 开、自动更新关、API dump 开、压缩交接/replay diet/idle 压缩开 | 默认 |
| 工程 | 上游 CI | main 直推、`PATCHES.md` 账本、`// LOCAL:` 标记、release-warm、Windows cross-compile | 工程 |

## 当前实现状态

当前发布基线为 **v1.0.110**（每版提交、CI/release 证据与资产 hash 见 [`docs-local/PATCHES.md`](docs-local/PATCHES.md)）。近期已落地并通过 CI 的特性与修复：

| 版本 | 主要改动 |
|---|---|
| v1.0.88 | 观测账本：回合/步/停止原因/重试、缓存断崖细分（`new_turn_cold`/`idle_expiry`）、`shell.turn.summary` 等结构化日志 |
| v1.0.89 | 修复 Steer 模式队列行 `Send now` 取消长回合并重发上下文的问题，改走回合内安全点插话 |
| v1.0.90 | `/loop` 支持每天/工作日墙钟日程，scheduler 工具直挂；`grok2`/`grok` argv0 身份跟随实际二进制名 |
| v1.0.91 | 有界压缩交接卡 + `.handoff/auto-compaction` 全量历史与索引；Code Mode M1/M2 |
| v1.0.92 | Code Mode M3：会话服务、脚本目录、嵌套 hook/plan/permission 门 |
| v1.0.93 | `[codemode] enabled` 配置开关；修复压缩完成行被后续上下文计数覆盖为 94.8k 的显示错误 |
| v1.0.94 | 修复定时任务 `fire_immediately` 永不触发，及调度只读/字符计数小修 |
| v1.0.95 | Code Mode P0/P1/P2：读写/终端/LSP 等全工具面、曝光规则、`search()`/`help(topic)`、`asyncio.gather`、持久 cell、`store`/`load`、合成 ACP 进度行 |
| v1.0.96 | Code Mode：声明发现、安全参数别名、详细 `help("name")`、排序 `search()`、Skill 与后台任务工具纳入脚本目录 |
| v1.0.97 | Code Mode：账本 `codemode-usage.jsonl` 与 `/stats` 汇总、按次 `timeout_ms`/`max_output_bytes`、cell 数量上限与空闲回收 |
| v1.0.98 | Code Mode：BM25 检索、单工具声明 ≤1 KiB、首行 `# @codemode:`/`# @options:` 限额 |
| v1.0.99 | host 定时任务 S1–S3：`grok schedule` 全套子命令、timer、SQLite 台账、HMAC 签名、gate、headless/交付 |
| v1.0.100 | 工具调用准确率：工具名别名、`read_file` 路径别名、未知工具大小写/拼写建议、已知工具非法 JSON 直接归因 |
| v1.0.101 | pi-fff P1：全仓路径相似建议（≤3 条）、grep 空/匹配一切通配拦截、Content footer 续读提示、工具描述引导 |
| v1.0.102 | 路径相似建议默认开启；grep 多 `glob`/`exclude` 与相对 glob 搜索根修复 |
| v1.0.103 | 流内回复循环守卫（record-only）：短句轮播/长无断点重复记账进 `loop-detect.jsonl` 与 `/stats` |
| v1.0.104 | Code Mode 收尾：压缩后 store 键摘要提醒；超限返回值结构化缩短 + 完整 JSON 落盘 `tool-outputs/` |
| v1.0.105 | 工具结果 `is_error` 贯通（Anthropic wire / Hook 失败路由 / 冷恢复）；循环检测同错族 `same_error_family` 与 Code Mode 子调用投影；`[skills]` 配置变化自动重载；前台顶层长 `sleep` 拦截；`search_replace` 读行号前缀失败重试 |
| v1.0.106 | 推理投影卫生（跨模型/backend 丢弃 encrypted reasoning、无正文尾部 reasoning 丢弃、`reasoning_reset` 持久化）与 400 一次性剥离修复重试；Kimi 压缩链路（首条用户消息逐字 pin、保守估算、未知窗口 262144、窗口挤压/empty_response 收缩到最近 assistant + 工具结果占位、实测前缀计数）；缓存 P1 完整历史单 pass 优先（跳过 prefire/two-pass final，保留窗口紧张 fallback）与 P2 账本加固（`dilution`、`cached_drop_tokens`、跳过 `prompt_tokens=0`） |
| v1.0.107 | 后台 subagent 停滞提醒（无进展 15 分钟起 30/60…≤4 小时、等审批暂停、投递前复验、`shell.subagent_stall.*`）；压缩后文件正文回补（read ledger、最近 5 文件、单文件 5k token/2000 行、总量 50k token、deny-only 权限、`## Restored Files`）；`search_tool` 查询面（`select:`、`mcp__<server>`、中文 BM25、`regex`/`namespace`/`top_k`/`offset` 分页、32 KiB 响应帽与 `oversized`）与 MCP `pending`/`needsAuth`/`failed` 状态事实、空命中 `available_servers` |
| v1.0.108 | promptId 关联与插话幂等认领（`PromptCompletionKind::Interjected`、`_meta.interjected`、host-turn 回显带 `promptId`、pager 按 id 作用域 echo skip 与只认领一次）；修复 v1.0.106 单 pass 压缩用保守估算裁历史导致前缀断裂的回归（实测放得下即保留完整 `Verbatim` 历史）；同类缓存前缀对齐审计：纯读 `get_wire_conversation()`（in-history 冻结头 + 按历史长度锚定快照并跨轮重建）、compaction/prefire/pass2/overflow/`/btw`/title 改读 wire 视图、`effective_turn_tool_specs()` 统一主回合/压缩/`/btw` 工具清单 |
| v1.0.109 | 工具结果呈现（oppi/pi-rich P1）：`search_replace` 回显带行号的 `-`/`+` 变更行片段（≤3000 字符，超限提示重读）与 `replace_all` 次数、`write` 成功句含行列与字节数；bash `\r` 进度折叠（CRLF 归一）、1/3 头 + 2/3 尾按行边界截断与行号范围 marker、截断快照 `<stem>.full.log` 与续读提示、超时可行动文案与 ≥30s `[took X]`；图像结果标 `Image <path> [<mime>]`；`search_replace`/`write`/`read_file`/bash 参数别名补齐（含秒→毫秒）与缺参错误列出缺失、未知与期望参数 |
| v1.0.110 | WebUI 多端适配 M1：`grok agent gateway` LAN 网关 + `grok-gateway/1` 协议（会话投影、审批/提问/计划/elicitation 状态机与 TTL、队列/收件箱/发件箱、快照预算与 refs、SSE 回放/重同步）；WebUI 改为独立 fork `grokwebui`（T3 Code 裁剪，聚焦 grok、手机平板优先），网关只保留 API 面 |

后续待做（见 [`docs-local/PATCHES.md`](docs-local/PATCHES.md) 与各专题）：host 定时任务 S4（`/schedule` 页面、通知、TUI inbox 认领、Linux/macOS timer 冒烟等）、Code Mode store 磁盘持久化/rewind 与脚本保存、缓存前缀指纹审计与 provider/relay miss 定位、`search_tool` 窗口冻结与 MCP 首提示 grace 命中率量测（`shell.mcp_startup_grace.done`）。

## 快速开始

1. 从 [Releases](https://github.com/daidaiJ/grok-build-proxy/releases) 下载 `grok2-vX.Y.Z-x86_64-linux.tar.gz` 或 `grok2-vX.Y.Z-x86_64-windows.zip`（附 `.sha256`），或[从源码构建](#与上游同步构建与开发)。放到 `PATH`，推荐命名 `grok2`。
2. 写配置：`~/.grok/config.toml`（设置 `GROK_HOME` 时用 `$GROK_HOME/config.toml`）。最小可用配置见下一节。
3. 运行：

```bash
grok2                          # 打开 TUI
grok2 -p "总结这个仓库"        # 无头模式
grok2 models                   # 模型与认证状态
grok2 stats --days 7           # 用量、成本、缓存、性能
grok2 inspect                  # 本目录实际生效的配置层
grok2 --help
```

首次进入目录有一次信任确认；没有第三方模型配置时，欢迎页会引导进 `/auth` 添加供应商。Grok 账号登录是 `/grok`（原 `/login`）。

## 模型与网关

### 最小配置

```toml
[models]
default = "ds-flash"              # 必改：否则新会话仍用内置 grok-4.6

[model.ds-flash]
model = "deepseek-v4-flash"       # 发给对方 API 的模型 id
base_url = "https://api.deepseek.com/v1"
name = "DeepSeek Flash"
api_key = "sk-..."                # 首次配置用内联 key 最稳
context_window = 128000           # 不写按 200000 算，影响自动压缩时机
```

验证：

```bash
grok2 models        # 顶部应显示 Model 'ds-flash' is using its own API key.
grok2 -p "ok"       # 真跑一次
```

`grok2 models` 显示 `You are not authenticated.` 时，通常是只写了 `env_key` 而变量没导出。首次配置用内联 `api_key` 最稳。

### 常用坑

| 现象 | 原因 → 处理 |
| --- | --- |
| 仍弹登录屏 | 只用 `env_key` 且变量未导出 → 内联 `api_key`，或确保启动 shell 已 export |
| 首次对话 401 | `[models] default` 没改 → 指到第三方模型键 |
| Anthropic 端点 401 | 它用 `x-api-key` → `api_backend = "messages"` + `extra_headers = { "x-api-key" = "sk-ant-...", "anthropic-version" = "2023-06-01" }` |
| 工具调用异常 | 部分 BYOK 网关不吃流式工具调用 → 该模型加 `stream_tool_calls = false` |
| 误选内置 grok 模型就 401 | `[models] hidden_models = ["grok-4.6", "grok-4.5"]` 收进选择器（`-m` 仍可用），或 `disabled_models` 彻底移除 |
| 联网检索/标题生成仍打 x.ai | `[models] web_search`、`session_summary`、`image_description`、`prompt_suggestion` 默认都是 `grok-4.6` → 一并指到第三方模型键 |
| 纯文本模型贴图就 400 | 视觉桥：主模型 `accepts_images = false` 时图走转写；BYOK 主模型必须显式写 `[models] image_description` 指到识图模型，否则剥图并提示 |

`api_key` 是明文写进 `config.toml`。库外密钥优先用 `env_http_headers`（值只在内存里）或 `env_key`；别把带 key 的配置提交进仓库。

### 进阶：provider、铸 token、模型组

```toml
# 多个模型共用同一网关：base_url / 凭据 / 头只写一次
[model_providers.my-gw]
base_url = "https://gw.example.com/v1"
env_key = "GW_API_KEY"
extra_headers = { "x-opencode-session" = "${session_id}" }   # 展开为会话 id

[model.gw-flash]
model = "deepseek-v4-flash"
model_provider = "my-gw"

# 密钥由 CLI 动态签发（网关侧 SSO / 短期 token）
[model_providers.my-gw2]
base_url = "https://gw2.example.com/v1"
[model_providers.my-gw2.auth]
command = "/usr/local/bin/gw-token"
token_ttl_secs = 3600

# 子 agent 的跨供应商降级链（主循环仍用 [models] default）
[model_groups.fallback]
entries = [
  { model = "gw-flash", effort = "high" },
  { model = "ds-flash" },
]
cooldown_minutes = 10

[subagents.model_groups]
explore = "fallback"
```

- **`/auth` 面板**：五步向导（协议 → base URL → SK → 模型目录勾选 → 确认写回），`toml_edit` 定点写回 `[model.<id>]`，注释和手工字段保留；目录回填 `context_window`/`max_completion_tokens`，写回后重载模型目录，免重启生效。
- **能力回填**：启动取到目录后，对缺键的 `[model.*]` 回填 `accepts_images` 与 `supports_reasoning_effort`/`reasoning_efforts`；显式写的值（含 `false`、空表）永远不覆盖，下次启动生效。
- **DeepSeek 服务端搜索**：`base_url` 指向 `api.deepseek.com` 的模型配 `supports_backend_search = true` 后，请求改发 DeepSeek `web_search` 并剥掉 `x_search`；官方仅 `deepseek-v4-pro` 执行搜索。
- **模型组**：`[model_groups.<name>]` 是子 agent 的有序降级链；条目按 `[model.<id>]` 解析供应商，rate-limit/5xx/连接错误时冷却并跳到下一条。`[subagents.models]` 的单模型 pin 优先。

字段全表见内置文档 [`11-custom-models.md`](crates/codegen/xai-grok-pager/docs/user-guide/11-custom-models.md) 与 [`26-config-reference.md`](crates/codegen/xai-grok-pager/docs/user-guide/26-config-reference.md)。

### 网关排障

- **出口代理**：`[network] proxy` + `proxy_hosts`（默认 `x.ai`、`grok.com`）；`GROK_PROXY`/`GROK_PROXY_HOSTS` 等价。单模型 `[model.<id>] use_proxy = true` 才走隧道，默认直连。
- **IP 自签证书**：`[network] insecure_tls_hosts = ["10.0.0.5", "192.168.1.20:8443"]`；只对 IP 字面量放行，DNS 域名仍全量校验。
- **API 失败落盘**：`[api_dump] enabled = true`（默认开）把 HTTP 错误、传输错误、解码失败、流错误写 `~/.grok/dump/`，含请求/响应与 SSE 前缀；429 不落盘；header/query 中的凭据自动打码。`GROK_API_DUMP=0` 关闭。
- **流式方言**：未知非终止帧不再终止回合；Responses `keepalive` 心跳、非标 `event:`、扁平缓存命中字段、缺失 tool call id 都有兼容处理。
- **推理投影与修复**：主请求投影时丢弃跨模型/跨 backend 的 encrypted/signed reasoning、来源已知时无 encrypted content 的 provider reasoning id、以及无后续正文/工具调用的尾部 reasoning；`reasoning_reset` 标记会持久化并让后续请求重复剥离该点之前的 encrypted reasoning。服务端 400 拒绝 encrypted reasoning / Anthropic thinking signature 时，采样器在普通重试预算外剥离后重试一次（压缩请求同样处理），成功回合带 `reasoning_reset` 落盘。

## 成本与上下文

### `/stats` 与用量账本

- `/stats` 按 5 小时 / 日 / 周 / 近 30 天切换（`1`–`4`），按模型/用途/会话分组（`g` 循环）；`y` 复制当前标签页；有 Code Mode 运行时追加 `runs / failed / nested calls / avg nested/run / avg duration` 汇总行。
- 每次模型调用（主循环 + recap/turn summary/title/goal/compaction 等 sidecar）追加一行到 `~/.grok/cache/model-usage.jsonl`，带 `session_id`、`purpose`、`turn_id`、`step_index`、`stop_reason`、`attempts`；旧行缺省按主循环、`unknown` 会话计。
- Code Mode 每次 run/wait/terminate 追加一行到 `~/.grok/cache/codemode-usage.jsonl`（2 MiB 上限、35 天修剪），含 nested calls、耗时、code/output/value 字节、截断与失败分类。
- 成本只在模型分组显示：models.dev 主源、OpenRouter 兜底，只留原厂价；缓存 `~/.grok/cache/prices.cache`，TTL 一天。
- 状态行内置 `api-calls` / `api-retries` / `tokens` / `cache` / `cache-misses` / `think` / `perf`；`perf` 是上一回合 `ttft · tok/s`。
- 缓存断崖写入 `~/.grok/cache/cache-breaks.jsonl`，原因分 `model_switch` / `history_rewrite` / `new_turn_cold` / `idle_expiry` / `dilution` / `unknown`；记录带 `cachedDropTokens`（旧行默认 0），`prompt_tokens=0` 退化样本跳过且不覆盖锚点，`/stats` 显示断崖数（不含 `dilution`）与断崖后未缓存 token。
- CLI：`grok2 stats --days 7 --model deepseek --limit 20 --json`。

### 压缩交接卡

长会话多次压缩后，摘要不再逐代膨胀：

- 压缩结果是有界交接卡（目标/背景/关键步骤/当前状态/活跃文件/下一步/恢复指针），超预算时保留头尾、中段省略。
- 预算按 zcode 式输出预留：`max(21k, 窗口×8%)`，不超过模型 max output（缺省 32k token）。
- 全量压缩前历史追加到 `<workspace>/.handoff/auto-compaction/<session>.jsonl`；同目录 `<session>.index.jsonl` 每块一行，记录代次、触发方式、`line_start`/`line_end`、字节范围、工具名、用户消息 preview。
- 内置 agent 提示要求先读索引，再只读命中块的行区间；目录自动写 `.gitignore`（`*`）。
- 压缩卡含 `summary_raw_chars` / `summary_capped` / `handoff_path` 遥测；压缩请求带 `prompt_cache_key = session_id` 复用前缀缓存。
- 首条用户消息（及原始 goal）在 relay anchor 中逐字保留；后续用户消息整条保留或整条省略、不截断，预算紧张时首条优先。
- 压缩侧使用保守估算（工具结果约 1.5 字符/token），未知上下文窗口回退 262144；压缩开始/完成计数使用最近实测前缀 + 新增估算（无锚点回退全量估算）。
- 窗口挤压的 empty_response / thinking-only 停止会先收缩到最近 assistant（其 tool calls 配 `[Tool result omitted for compaction]` 占位）并保持 owner+占位成对，再重试一次；溢出 ladder 的 fitted/lossy 阶段同样收缩真实前缀。
- 缓存对齐：完整历史 + 32k 输出预留放得下窗口时优先单 pass，把压缩指令追加在完整历史尾部以复用主请求前缀，并跳过 prefire 与 two-pass final；仅在窗口紧张时回退 two-pass（prefire pass-1 + pass-2）。v1.0.108 修复实测放得下仍被保守估算裁掉最老轮次的前缀断裂：实测放得下时保留完整 `Verbatim` 历史；压缩/prefire/pass2/overflow、`/btw`、title 刷新改读主回合 wire 视图（in-history 冻结头 + 锚定快照，跨轮重建保持 append-only），并共用 `effective_turn_tool_specs()` 的 forked/子代理工具投影。
- 压缩后文件回补（v1.0.107）：会话级 read ledger 记录成功 Read/SearchReplace 的路径、时间、内容 hash 与部分视图；压缩摘要后按最近顺序重读最多 5 个文件（跳过 `.git`、指令文件、plan、`MEMORY.md`、保留段已有文件与已删除/不可读文件），只做 deny-only 权限检查（不弹窗），单文件超 5k token/2000 行或 10 MiB 只放引用提示，总量超 50k token 丢弃；`## Restored Files` 并入压缩 reminder 随压缩结果落盘，冷恢复不再读盘。
- `GROK_COMPACTION_HANDOFF=0` 关闭新的自动记录；已有记录仍可读。

### Replay diet 与空闲压缩

| 机制 | 默认 | 开关 | 作用 |
|---|---|---|---|
| replay diet | 开 | `[compaction] replay_diet = false` / `GROK_REPLAY_DIET=0` | 长回合（≥20 calls、≥200k prompt）丢弃旧 reasoning、把旧大工具结果替换为短 stub；不写摘要，换来一次性缓存断点 |
| idle-wait LLM 压缩 | 开 | `[compaction] idle_wait_compact = false` / `GROK_IDLE_WAIT_COMPACT=0` | 回合结束且后台任务未完成时，在网关缓存 TTL 前压缩，减少下一次冷读 |
| 冷窗口 microcompaction | 开 | `[compaction] idle_microcompact = false` / `GROK_IDLE_MICROCOMPACT=0` | 纯空闲过 TTL 后做确定性裁剪，不调用模型 |
| 阈值空闲压缩 | 关 | `[features] idle_auto_compact = true` | 回合结束已过压缩阈值时，离线跑压缩，避免下一条 prompt 付摘要延迟 |

replay diet 的阈值仍可用 `GROK_REPLAY_DIET_MIN_CALLS` / `GROK_REPLAY_DIET_MIN_PROMPT_TOKENS` / `GROK_REPLAY_DIET_MIN_RECLAIM_TOKENS` 调整。策略在会话启动时读取，切换后 `/new`。

### 手动压缩与工具输出压缩

- `/compact [instructions]`：手动压缩，可附带“保留哪些重点”的说明。
- `/compress-fast`：零模型调用，清掉旧工具结果正文；用于上下文已满但不想付摘要成本时。
- `[tool_output_compression] enabled = true`：压缩 bash/MCP 结果（JSON、日志、grep、diff），`exit_code`/`stderr` 无损；原文存 `<<ccr:HASH>>`，模型可用 `expand_output` 取回。开关在会话启动时快照。

## 定时任务与客户端循环检测

### `/loop` 与 scheduler

```bash
/loop 5m 检查部署状态
/loop 2h 跑一次回归
/loop 19:00 写今天的日报
/loop weekdays 19:00 写工作日报
```

- 间隔支持 `60s` / `5m` / `2h` / `1d`；墙钟支持 `19:00`（每天）、`weekdays 19:00`（周一至周五，也认 `workdays`/`mon-fri`/AM/PM）。
- 模型工具：`scheduler_create`（可带 `task_id` 原地更新、`fire_immediately`）、`scheduler_list`、`scheduler_delete`；三者直接声明，不经 `search_tool`。
- 单会话最多 50 条；interval 任务 7 天 TTL，墙钟任务不设 TTL；`durable: true` 让任务在会话 resume 后恢复。`/loop` 任务随 TUI 进程退出停止（常驻计划走下方的 `grok schedule`）。
- 每次 fire 起一个 loop subagent，串在父会话 chain 上。`/loop` 在输入时显示 schedule/prompt 预览，模型调用 `scheduler_create` 后以实际返回替换。
- **host 常驻计划（`grok schedule`，TUI 关闭也跑）** 已落地 S1–S3：`grok2 schedule add`（交互 TTY；`--every/--daily/--weekdays/--at/--cron`、`--prompt/--prompt-file`、`--skill`、`--cwd`、`--model`、`--gate/--gate-file`、`--deliver existing:<session-id>|new_once|new-each:keep=N`）、`list/show/edit/pause/resume/run-now/records/remove/install-timer/uninstall-timer/status/rekey`。
  - 作业 JSON 用 HMAC-SHA256 签名，密钥为 owner-only `~/.grok/schedules/keys/master.key`（`rekey` 轮换并归档旧密钥）；run 台账在 `~/.grok/schedules/scheduler.db`（`run_key` 去重、心跳/超时/退避、连续 3 次失败暂停、90 天/1000 条清理）。
  - timer：Windows 使用当前用户计划任务（schtasks）；Linux/macOS 的 systemd/launchd 已实现但未冒烟。无 TUI 时走 headless 或 inbox 交付；模型工具不能创建常驻计划，只能建议用户运行 CLI。
  - S4/已知偏差：`/schedule` 页面、通知、TUI inbox 自动认领、trial run、gate 首错会话说明、`keep_sessions` 裁剪、DPAPI/OS keychain 尚未落地，详见 [`docs-local/scheduled-headless-runner.md`](docs-local/scheduled-headless-runner.md)。

### `/loop-detect`

BYOK 网关常见 ABAB 工具轮转、正文/思考重复。`/loop-detect abort|record|default` 控制越界时终止还是只计数；持久默认：

```toml
[features]
loop_detect_abort = true    # false = 只记录；GROK_LOOP_DETECT_ABORT 等价
```

记录写入 `~/.grok/cache/loop-detect.jsonl`，`/stats` 显示 `loop detects N · aborted N · recorded only N`。

流内回复循环守卫（v1.0.103）另外按回复流实时检测短句轮播（如 `Now. Writing. Go.`）与长无断点重复（`mcp mcp mcp…`），按 text/reasoning 分别计数并写入 `stream_reply_loop_text` / `stream_reply_loop_reasoning` 行（`phase: stop`、`aborted: false`）；当前为 record-only，不中断流，`/stats` 在有命中时追加 `stream text N · stream reasoning M`。

同错族守卫（v1.0.105）按工具 + 参数投影统计连续同族失败：错误归入 `tool:category`（权限/计划、命令不存在、无匹配、超时等，未知回退错误首行 120 字符），同族同工具且参数在变化才连续计数（参数完全相同的重复交给既有精确重复检测）；4 次时提醒模型换路、8 次时终止回合，二者受 `loop_detect_abort` 控制（false 时只记账）；成功或换族重置。Code Mode 脚本内的子调用错误经 `NestedResult.error_family` 投影计入，外层 `codemode` 调用不重复计数；记录写入 `loop-detect.jsonl`（`kind: same_error_family`，`phase: nudge/stop`），并写 `shell.turn.loop_detect_nudge/stop` 结构化日志。

## Code Mode（实验）

`codemode` 工具让模型用一条脚本串联多个工具调用，减少多轮往返与工具声明注入。默认构建已带 `codemode-monty` feature（工作区工具链 1.98，Monty）；运行时默认关闭，顶层会话用 `[codemode] enabled = true`（优先）或 `GROK_CODEMODE=1` 开启，子代理固定关闭。

- **工具面**：脚本可调用读写/编辑/删除/移动/搜索/终端/LSP/记忆/Web/MCP，以及 Skill、后台任务查询/等待/终止（`BackgroundTaskAction`/`WaitTasksAction`/`KillTaskAction`）；`codemode/workflow/task/search_tool/use_tool/plan/scheduler/update_goal/feedback/monitor/media` 不在脚本目录内。
- **发现与别名**：`help("name")` 返回完整参数文档（wire 名、类型、enum/default/minimum 约束与说明）；`help(topic)`/`search(query, limit=10)` 按 BM25 排序（名称权重×2，参数/描述参与检索，保留多词 AND），结果带 `signature`/`callable`/`read_only`；`ALL_TOOLS` 列出全部可调用签名。非法 Python 标识符参数（如 `-i`/`-A`）自动归一为 `_i`/`_A` 别名，冲突时落入 raw `**kwargs` 透传；单工具声明上限 1 KiB，超限截断并提示 `help("name")`。
- **运行时与限额**：Monty 在专用 OS 线程执行，HostCall 经 channel 回会话；默认 30 s deadline、50 次嵌套调用、32 KiB 输出。按次输入 `timeout_ms`/`max_output_bytes` 可调（clamp 到 `[codemode] max_timeout_ms` 默认 600000、`max_output_bytes_cap` 默认 262144）；也可在脚本首行写 `# @codemode: {"timeout_ms": 60000, "max_output_bytes": 65536}`（别名 `# @options:`，显式字段优先；非法值返回 `codemode_invalid_input`）。
- **并发与 cell**：`asyncio.gather` 异步批量调用（按 `max_parallel` 分块并发）；持久 cell（`cell="<id>"` + `yield_control()`/`action="wait"`/`action="terminate"`，每 cell 专用线程）；`max_cells` 默认 16、空闲 `cell_idle_timeout_ms` 默认 30 分钟回收；`text()`/`image()`（最多 5 张）/`exit()` 辅助函数。
- **store 与压缩后摘要**：会话级 `store(key, value, desc=None)` / `load(key)`（默认 200 项 / 1 MiB；`desc` 可选，重写时传 `None` 或省略会保留旧描述）；每次成功写入刷新按 key 排序的索引，压缩时在隐藏 reminder 中注入 `## Code Mode Store` / `PTC stored values:` 段（key、JSON 类型、字节大小、≤100 字符描述），让压缩后的模型知道还能 `load` 什么。当前 store 为进程内会话级，重启/rewind/fork 后不保留；`save_run_code_script` 尚未实现。
- **返回值缩短与落盘**：输出超过 `max_output_bytes` 时按结构逐级缩短（先长字符串头尾保留并标 `…[N chars cut]…`，再数组/对象保留首尾并标省略项数，再折叠深层嵌套；无空白且 ≤256 B 的原子 token 如路径/ID 不切），结果附 `[codemode result truncated: showing X of Y bytes. …]` 注记。完整返回值以缩进 JSON 写入会话 `tool-outputs/codemode-<call_id>.json`，注记提示用 `read_file` 按 offset 续读；落盘失败只报告不抛错，并记 `shell.codemode.return_spill` 日志。
- **嵌套门与进度**：与直接调用共用 PreToolUse（config/client hooks 的 deny/ask/rewrite）、plan-mode、permission、PostToolUse/PostToolUseFailure；拒绝/工具错误映射为脚本可见异常；嵌套调用发合成 ACP 进度更新（id `codemode:<parent>:<seq>`），不写模型对话历史、不产普通 ACP tool row。
- **曝光与模型门控**：`[codemode]` 支持 `default_exposure`、`[[codemode.rules]]`（wire glob / `namespace:<ns>` / `kind:<kind>`，后匹配覆盖先匹配）、`pinned`、`models`/`exclude_models`、`code_mode_only` 等；sampler 按策略过滤直接工具定义，并在未启用的模型上隐藏 `codemode`。
- **账本与观测**：每次 run/wait/terminate 写一行 `~/.grok/cache/codemode-usage.jsonl`（2 MiB 上限、35 天修剪），`/stats` 追加 runs/failed/nested calls/平均耗时汇总；结构化日志 `shell.codemode.started/completed/failed/nested_call/return_spill`。

```toml
# ~/.grok/config.toml
[codemode]
enabled = true     # 优先于 GROK_CODEMODE
# 可选：max_parallel=4、max_tool_calls=50、timeout_ms=30000、
# max_output_bytes=32768、max_cells=16、cell_idle_timeout_ms=1800000、
# max_store_entries=200、max_store_bytes=1048576 等
```

```bash
# 默认构建已带 codemode-monty；产物仍可命名 grok2
cargo build --locked --release -p xai-grok-pager-bin

GROK_CODEMODE=1 ./target/release/xai-grok-pager
```

`codemode-monty-spike` 工作流保留作构建体积/耗时测量与手动回归，不再是获取 feature 二进制的唯一途径。脚本使用中遇到工具描述/schema/错误文案不顺手，按 [`codemode-friction`](.grok/skills/codemode-friction/SKILL.md) 记录到它的 friction log，攒够后统一修。

## LSP

- `lsp` 工具默认开（上游默认关）。五个 builtin 按 `PATH` 检测：`rust-analyzer`、`gopls`、`pyright-langserver` → `basedpyright-langserver` → `pylsp`、`jdtls`、`clangd`；检测只 stat，不执行。
- 统一 `lsp` 工具 8 个只读 op：`goToDefinition`、`findReferences`、`hover`、`goToImplementation`、`documentSymbol`、`workspaceSymbol`、`diagnostics`、`workspaceDiagnostics`。
- `lsp_rename` 是独立写工具：多文件符号重命名，走语言服务器 WorkspaceEdit。
- 编辑/patch 后诊断被动回喂，150 ms 静默窗合并；server 崩溃自动重启并回放已打开文档；首次触达才懒启动。
- `/lsp` 面板：状态、门禁来源、server 清单、按工作区启用/关闭/勾选；零回合会话即时热加载，有回合的会话对新会话生效。
- 优先级：MDM pin > `GROK_LSP_TOOLS` > `/lsp` 工作区覆盖 > `[features] lsp_tools` > 服务端设置 > 默认开。显式 `~/.grok/lsp.json` / `<cwd>/.grok/lsp.json` / 插件贡献恒压 builtin。

## TUI 与交互

- **中文界面**：斜杠命令、快捷键栏、设置/用量/MCP/扩展/会话选择/权限与计划审批等弹窗默认中文（1400+ 词条）；`/lang` 中英即时切换，`GROK_LANG=en` 固定英文。
- **主题**：上游 6 套之外移植 14 套（Catppuccin Mocha/Latte、Dracula、Gruvbox Dark、Nord、One Dark、Everforest、Kanagawa、Vesper、Night Owl、Solarized Dark、Codex、Ayu、Deep Dark），共 20 套主题目录（`Terminal` 受 `GROK_TERMINAL_THEME` 灰度开关控制）+ `auto`；社区色板全部 truecolor 门槛。
- **`/rewind` 分支树**：弃回合保留在 append-only 会话文件里，旧分支点可 redo 切回；跨压缩检查点语义一致。
- **`/style`**：与 agent 变体解耦的极简输出覆盖层，状态持久化在 `<grok_home>/output_style.json`。
- **欢迎屏与等待文案**：熊猫头 logo、副标题、退出告别语；思考/回复阶段轮换中英文案。
- **通知**：`[notifications]` 的 `desktop` / `sound` / `min-interval-secs` / `suppress-after-user-input-secs` 全部 opt-in，走 OSC 9/777/BEL，无需写 hook。
- **队列 Send now**：队列行的 `[Send now]` 把排队 prompt 作为回合中插话（interjection）立即送入，不再等回合结束；v1.0.108 起用户块与回显按 `promptId` 关联，插话响应带 `_meta.interjected=true`，pager 按 id 幂等认领并保留已绘制块（重复广播只处理一次，无 `promptId` 的旧回显仍兼容）。
- **状态行**：默认 builtin 开，默认段为 `model`/`api-calls`/`api-retries`/`tokens`/`cache`/`cache-misses`/`think`/`perf`；`command` 行消费同一份 JSON payload。
- **极简 agent**：`grok-build-concise` 是真正的 minimal 模式（精简 system prompt + 输出规则）；`/agents` 列出全部内置变体。

## Workflow、子 agent 与 hooks

- **workflow 可见面编辑**：spawn prompt 可经 `replace_visible(seq, digest)` / `hide_visible(seq)` 原位替换/隐藏早前子代理的可见输出；journal 直记、重放确定。
- **子 agent 工具面白名单**：`AgentOpts.tools` 按角色裁剪声明面（canonical tool id，支持裸名），与 capability 过滤叠加只减不增；fan-out 省掉“每 agent × 全量工具面”的重复 token。
- **跨供应商模型组**：`[model_groups.<name>]` 为子 agent 提供 rate-limit/5xx/连接错误时的降级链；`[subagents.model_groups]` 绑定角色。
- **headless 拒绝续跑**：无人值守回合遇审批阻塞默认终止；`--non-interactive-denial continue` 把阻塞审批转成 PolicyDeny 失败工具结果，agent 带拒绝原因换路续跑。
- **新增 hooks**：
  - `BeforeModelCall`：请求组装完成、发送前改写消息列表（脱敏/裁剪/压缩），会话记录保留原文；fail-open，deny 只抑制改写。
  - `PostCompact`：压缩完成后通过 `additionalContext` 重注入状态（任务列表/记忆恢复），不阻塞压缩。
  - `PostToolUseFailure` 的失败判定（v1.0.105）统一取 `ToolOutput::is_error()`，与 `ToolResultItem.is_error` 和 Anthropic `tool_result.is_error` 同源。
- **工具结果错误态（v1.0.105）**：`ToolResultItem.is_error` 贯穿会话持久化、Anthropic `tool_result.is_error`（仅 true 序列化）、Hook 失败路由；旧会话 JSONL 缺字段默认 false，不按正文推断。
- **Skills 热重载（v1.0.105）**：config watcher 检测到 `[skills]` 变化后向会话注入 `x.ai/internal/reload_skills` 请求，无需重启即可刷新技能目录。
- **Bash 长 sleep 拦截（v1.0.105）**：前台顶层 `sleep N`（N ≥ 25 秒）在 hook/权限之前直接拒绝并提示改用后台等待/`run_in_background`；`enabled_background`、`is_background`、`timeout: 0`、`block_until_ms: 0`、环境变量前缀、`timeout 40 sleep 30`、`echo a; sleep 30` 均放行。
- **后台子 agent 停滞提醒（v1.0.107）**：仅跟踪后台 running 子代理；模型请求/响应、工具开始/结束（含 codemode 嵌套调用）与审批结束算进展，等审批不算进展且暂停提醒；无进展 15 分钟首次提醒，随后 30/60… 翻倍至 4 小时上限，有新进展清零；提醒入会话通知队列并在投递前复验（已结束/有新进展/等审批/attempt 变化则丢弃），写 `shell.subagent_stall.reminder_enqueued` / `dropped` 日志。
- **MCP 工具发现（v1.0.107）**：`search_tool` 支持关键词 BM25（含中文）、`select:name[,name...]`（≤64 精确名）、`mcp__<server>` 列出某 server 工具、`regex`（≤256，忽略大小写，跨名称/描述/schema）、`namespace`（≤128 精确或前缀）、`top_k`（默认 5，≤20）与 `offset`/`next_offset` 分页；单响应 ≤32 KiB，超大工具定义标 `oversized` 并省略 `input_schema`；响应带 per-server `pending`/`needsAuth`/`failed`（failed 含单行 error）状态事实与空命中 `available_servers`；无 MCP 会话的 tools 提示字节不变。

## Windows

`[shell] backend` 选择 bash 工具在 Windows 上使用的 shell；Unix 忽略该表：

| `backend` | Shell | 适用 |
|---|---|---|
| `pwsh` | PowerShell 7+ | 原生 Windows 工具链 |
| `powershell` | Windows PowerShell 5.1 | 同上，兼容旧环境 |
| `bash` | Git Bash/MSYS2 | make/脚本/grep 管线；注入 `MSYS_NO_PATHCONV=1`、`MSYS2_ARG_CONV_EXCL=*` 保护 `/flag` |
| `gash` | [gash](https://github.com/hex2f/gash)（原生 Rust bash） | 同上，命令延迟敏感；按 `GASH_ROOT` → 自身 exe 同目录 → `PATH` 查找 |
| `cmd` | `cmd.exe` | 纯 cmd 工作流 |
| unset | 自动级联 | pwsh → powershell.exe → Git Bash → powershell.exe |

`[shell] backend` 优先于 `GROK_SHELL`；取值不认识、或选了 `bash` 但没装 Git Bash / 选了 `gash` 但找不到 `gash.exe` 时打告警并退回级联。首次使用时固定，改完重启。所有 shell 变体注入 `PYTHONUTF8=1` / `PYTHONIOENCODING=utf-8:surrogateescape`。

其余 Windows 修复：`xai-proto-build` 的 protoc Unix 路径 panic、目录身份/路径语义/测试线程栈等环境族问题；测试门控与已知跳过台账见 [`docs-local/WIN-TEST-GATE.md`](docs-local/WIN-TEST-GATE.md)。

## 观测与诊断

| 入口 | 用途 |
|---|---|
| `/stats` | 时间窗 × 模型/用途/会话；成本、缓存命中、缓存断崖、TTFT/TPS、loop detect 汇总（含流内 `stream text/reasoning` 分项）、Code Mode 汇总 |
| `grok2 stats` | 同源 CLI，`--days`/`--model`/`--limit`/`--json` |
| `/usage` | 7 家供应商套餐余量或 DeepSeek 余额；按 `base_url` host 自动判定，TTL 缓存，过期先显旧值再后台刷新 |
| `[api_dump]` | 异常请求/响应/SSE 前缀落盘，`index.ndjson` 一行一文件；429 排除；凭据打码 |
| `/loop-detect` | ABAB/重复正文/重复思考/同错族的终止或记录策略 |
| 状态行 | `api-calls`（✓/✗）、`api-retries`、`cache-misses`、`perf`（ttft/tok/s）、`think` |
| `grok2 doctor` | 终端、剪贴板、颜色、输入能力检查 |
| `grok2 inspect` | 本目录实际生效的配置层（含 requirements/managed） |

用量账本落在 `~/.grok/cache/model-usage.jsonl`（含 `turn_id`/`step_index`/`stop_reason`/`attempts`）；缓存断崖在 `cache-breaks.jsonl`；loop detect 在 `loop-detect.jsonl`（含 `stream_reply_loop_text/reasoning`）；Code Mode 在 `codemode-usage.jsonl`；价格缓存在 `prices.cache`。`limit-probe` 还会被动落盘限流头/429 现场，供离线反推 TTL/RPM/TPM。

## 默认与开关差异

下表同时覆盖上游默认被改写的项，以及本 fork 新增特性的默认状态。

| 项 | 上游默认 | 本 fork 默认 | 切换方式 |
|---|---|---|---|
| 界面语言 | 英文 | 中文 | 恢复英文：`GROK_LANG=en`，或 `/lang` |
| 状态行 | 关 | 开（builtin） | 关闭：`[ui.status_line] type = "disabled"` |
| `lsp` 工具 | 关 | 开（builtin 自动检测） | 关闭：`[features] lsp_tools = false` / `GROK_LSP_TOOLS=0` / `/lsp off` |
| 自动更新 | 开 | 关 | 开启：`[cli] auto_update = true` |
| API 失败落盘 | 无 | 开 | 关闭：`[api_dump] enabled = false` / `GROK_API_DUMP=0` |
| 压缩交接卡 | 无 | 开 | 关闭：`GROK_COMPACTION_HANDOFF=0` |
| replay diet | 无 | 开 | 关闭：`[compaction] replay_diet = false` / `GROK_REPLAY_DIET=0` |
| idle-wait / 冷窗口压缩 | 无 | 开 | 关闭：`[compaction] idle_wait_compact = false`、`idle_microcompact = false` |
| 客户端循环检测终止 | 无 | 开 | 只记录：`[features] loop_detect_abort = false` |
| 流内回复循环守卫 | 无 | 开（record-only） | 仅记账进 `/stats`，暂不中止流 |
| 工具输出压缩 | 无 | 关 | 开启：`[tool_output_compression] enabled = true` |
| 路径不存在建议 | 无 | 开（全仓相似 ≤3 条） | 关闭：`[tools] path_not_found_hints = false` / `GROK_PATH_NOT_FOUND_HINTS=0` |
| Code Mode | 无 | 关 | 开启：默认构建已含 `codemode-monty`；设 `[codemode] enabled = true`（或 `GROK_CODEMODE=1`） |

命名差异：`/login` 更名 `/grok`（Grok 账号登录），不留旧名。

## 配置速查

只列 fork 新增或改变语义的键；完整表见 [`26-config-reference.md`](crates/codegen/xai-grok-pager/docs/user-guide/26-config-reference.md)。

| 配置 | 作用 |
|---|---|
| `[models] default` / `[model.<key>]` | 选模型、接第三方端点 |
| `[model.<id>] api_backend` | `chat_completions` \| `responses` \| `messages` |
| `[model.<id>] use_proxy` | 单模型显式走进程出口代理（默认 false 直连） |
| `[model.<id>] supports_backend_search` | `api.deepseek.com` 模型走 DeepSeek 服务端 `web_search` |
| `[model.<id>] reasoning_efforts` / `accepts_images` | 思考档位 / 视觉桥能力位；缺键时按目录回填 |
| `[model_providers.<id>]` | provider 级 base_url/凭据/头/query/`max_request_bytes` |
| `[model_providers.<id>.auth] command` / `token_ttl_secs` | 动态铸 token |
| `[auth_provider.<name>]` | 命名凭据 helper，供 `[model.<id>] auth_provider` 引用 |
| `[model_groups.<name>]` / `[subagents.model_groups]` | 子 agent 跨供应商降级链与角色绑定 |
| `[network] proxy` / `proxy_hosts` / `insecure_tls_hosts` | 出口代理、host 白名单、IP 自签证书放行 |
| `[shell] backend` | `pwsh` \| `powershell` \| `bash` \| `gash` \| `cmd`（仅 Windows） |
| `[compaction] replay_diet` / `idle_wait_compact` / `idle_microcompact` | 长回合裁剪 / 空闲压缩开关 |
| `[features] idle_auto_compact` / `loop_detect_abort` / `lsp_tools` | 阈值空闲压缩 / 循环检测终止 / LSP 总开关 |
| `[tools] path_not_found_hints` | 路径不存在时全仓相似建议（默认开；`GROK_PATH_NOT_FOUND_HINTS` 覆盖） |
| `[tool_output_compression]` | 工具输出压缩（默认关，实验） |
| `[api_dump]` | 异常 API 落盘（默认开，含体积/文件数上限） |
| `[codemode]` | Code Mode 总开关与控制器：`enabled`、`max_parallel`、`max_tool_calls`、`timeout_ms`/`max_timeout_ms`、`max_output_bytes`/`max_output_bytes_cap`、`max_code_bytes`、`max_store_bytes`/`max_store_entries`、`prompt_max_bytes`、`max_cells`、`cell_idle_timeout_ms`；曝光 `default_exposure`/`[[codemode.rules]]`/`pinned`/`models`/`exclude_models`/`code_mode_only` |
| `[ui.status_line] type` / `items` | 状态行开关与段集合 |
| `[notifications]` | 桌面通知与提示音（opt-in） |
| `[cli] auto_update` | 恢复自动更新（默认关） |

## CLI 与斜杠命令增量

**CLI**

| 命令/参数 | 说明 |
|---|---|
| `grok2 stats [--days N] [--model TEXT] [--limit N] [--json]` | 本地用量/成本/性能报表 |
| `grok2 schedule add/list/show/edit/pause/resume/run-now/records/remove/install-timer/uninstall-timer/status/rekey` | host 常驻计划管理（S1–S3）；`add`/`edit`/`install-timer` 要求交互 TTY，支持 `--json` 的查询子命令 |
| `--non-interactive-denial continue` | headless 专用：审批阻塞转 PolicyDeny 并续跑 |
| `grok2 models` | 模型与认证状态 |
| `grok2 inspect` / `grok2 doctor` | 配置层检查 / 终端能力检查（上游已有，排障常用） |
| argv0 identity | 二进制改名后 `--help`/`--version`/提示跟随实际名字（`grok2`），不再硬编码 `grok` |

**斜杠命令**

| 命令 | 说明 |
|---|---|
| `/auth` | 供应商五步配置面板 |
| `/usage` | 套餐余量/余额面板（7 家） |
| `/stats` | 用量、成本、缓存、性能、断崖、loop detect、Code Mode 汇总 |
| `/lang` | 中英界面切换 |
| `/style` | 极简输出风格覆盖层 |
| `/lsp` | LSP 状态/启停/勾选/清理 |
| `/loop` | 间隔或墙钟定时任务 |
| `/loop-detect` | 循环检测 abort/record/default |
| `/compress-fast` | 零模型调用清旧工具结果 |
| `/compact [instructions]` | 带说明的手动压缩 |
| `/grok` | Grok 账号登录（原 `/login`） |
| `/rewind` | 分支树 undo/redo（行为增强） |
| `/queue` 的 `[Send now]` | 排队 prompt 立即插话 |

**工具增量**：`lsp_rename`、`codemode`（feature）、`expand_output`（工具输出压缩开启时）；`scheduler_create/list/delete` 增加墙钟日程与 TUI 预览；工具调用支持 `run_command`/`run_terminal_cmd` 别名、`read_file`/`search_replace`/`write`/bash 参数别名与缺参全量提示、未知工具大小写/近似拼写建议；`grep` 支持多 `glob`/`exclude` 与通配拦截；`search_replace`/`write` 结果回显 diff 与行列计数，bash 输出折叠 `\r`、按行边界截断并保留 `.full.log` 快照，图像结果带路径。

## 与上游同步、构建与开发

- **同步模型**：本树由上游 monorepo 定期同步，[`SOURCE_REV`](SOURCE_REV) 记录对应 commit。上游同步会覆盖同步文件；本地补丁登记在 [`docs-local/PATCHES.md`](docs-local/PATCHES.md)，本地插入行带 `// LOCAL:` 注释，同步后按账本核对重放。`docs-local/` 上游不存在，不会冲突。
- **分支纪律**：直接在 `main` 施工，功能/修复/重构都提交 main；CI 绿后按 `vX.Y.Z` 打 tag。历史 `feat/local-*` 分支只作考古，不再新增。
- **CI**：docs-only 改动被 `build.yml` 的 `paths-ignore` 跳过；功能改动一次推送一批，main 红了当班修。发版由 `release.yml` 在 tag 上构建 Linux 与 Windows（Windows 用 cargo-xwin 交叉编译），`release-warm` 负责缓存预热。

### 从源码构建

要求：

- **Rust**：工具链由 [`rust-toolchain.toml`](rust-toolchain.toml) 固定（1.98）；`rustup` 首次构建自动安装。
- **[DotSlash](https://dotslash-cli.com)**：让 [`bin/`](bin/) 下的 hermetic 工具（主要是 `bin/protoc`）自动下载运行；构建前装好并确保 `dotslash` 在 `PATH`。也可自备 `protoc`（Windows 本机无 DotSlash 时，把真实 protoc 放进 `PATH`）。

```bash
cargo build -p xai-grok-pager-bin --release   # 产物 target/release/xai-grok-pager（发行时改名 grok2；含 Code Mode feature）
cargo run -p xai-grok-pager-bin               # 直接跑 TUI
```

### 验证

本机默认走 CI 验证，避免占用存储与时间；获得明确授权时，Windows 测试统一走 `scripts-local/ctest.sh -p <pkg> --lib`（L0 白名单 + L1 环境注入 + L2 `win-skip.txt` 跳过），禁止裸跑 `cargo test`。上游套件级回归留给 Linux CI。

### 内置文档与专题

- **TUI 内文档**：`/docs`，或直接读 `crates/codegen/xai-grok-pager/docs/user-guide/`。重点：[`11-custom-models.md`](crates/codegen/xai-grok-pager/docs/user-guide/11-custom-models.md)（第三方模型全量）、[`29-local-enhancements.md`](crates/codegen/xai-grok-pager/docs/user-guide/29-local-enhancements.md)（本地增强总表）、[`26-config-reference.md`](crates/codegen/xai-grok-pager/docs/user-guide/26-config-reference.md)（配置全表）、[`10-hooks.md`](crates/codegen/xai-grok-pager/docs/user-guide/10-hooks.md)（hooks 事件）、[`25-status-line.md`](crates/codegen/xai-grok-pager/docs/user-guide/25-status-line.md)（状态行）。
- **仓库专题**：[`docs-local/PATCHES.md`](docs-local/PATCHES.md)（补丁账本）、[`docs-local/scheduled-headless-runner.md`](docs-local/scheduled-headless-runner.md)（host 定时任务）、[`docs-local/codemode-port/implementation-plan-2026-12-12.md`](docs-local/codemode-port/implementation-plan-2026-12-12.md)（Code Mode 设计）与 [`docs-local/codemode-port/adoption-2026-12-15.md`](docs-local/codemode-port/adoption-2026-12-15.md)（Code Mode 落地/缺口）、[`docs-local/minimax-code-2026-12/README.md`](docs-local/minimax-code-2026-12/README.md)（MiniMax 吸收规格与落地记录）、[`docs-local/tool-call-accuracy-2026-12.md`](docs-local/tool-call-accuracy-2026-12.md)（工具调用准确率取证）、[`docs-local/pi-fff-adoption-2026-12.md`](docs-local/pi-fff-adoption-2026-12.md)（路径建议/grep 引导）、[`docs-local/oppi-pi-rich-adoption-2027-01.md`](docs-local/oppi-pi-rich-adoption-2027-01.md)（工具结果呈现与参数别名）、[`docs-local/compaction-handoff-2026-12-13.md`](docs-local/compaction-handoff-2026-12-13.md)（压缩交接卡）、[`docs-local/token-economy-port/`](docs-local/token-economy-port/)（token 经济）、[`docs-local/WIN-TEST-GATE.md`](docs-local/WIN-TEST-GATE.md)（Windows 测试门控）。

## 来源与许可

- 上游：[xai-org/grok-build](https://github.com/xai-org/grok-build)；本树对应上游 commit 记录在 [`SOURCE_REV`](SOURCE_REV)。
- 第一方代码遵循 **Apache License 2.0**（见 [`LICENSE`](LICENSE)）；第三方与 vendored 代码保留原许可，见 [`THIRD-PARTY-NOTICES`](THIRD-PARTY-NOTICES)、[`third_party/NOTICE`](third_party/NOTICE) 与 [`crates/codegen/xai-grok-tools/THIRD_PARTY_NOTICES.md`](crates/codegen/xai-grok-tools/THIRD_PARTY_NOTICES.md)。
- 本仓库是**非官方**发行：不提供 grok 账号、订阅或额度；用第三方模型时请遵守各提供商的服务条款。
