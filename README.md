# Grok Build 社区增强版（`grok2`）

[Grok Build](https://x.ai/cli)（`grok`）的社区 fork。本 README 的主线是**相对上游 grok build 改了什么**：功能矩阵、开箱默认值、配置入口和验证方式。上游同步基线记录在 [`SOURCE_REV`](SOURCE_REV)，每一笔本地改动登记在 [`docs-local/PATCHES.md`](docs-local/PATCHES.md)。

二进制发行名是 **`grok2`**，与官方 `grok` 并存互不干扰；自动更新默认关闭，官方安装器不会覆盖本构建。上游命令、配置路径和字段名保持兼容，文档里的 `grok` 对应本 fork 的 `grok2`。

如果你只关心“比上游改了什么”，先看下面的差异总表；每一项的用法在后面按领域展开。

- [差异总表](#差异总表)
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
| 用量/性能报表 | 基础统计 | `/stats` 5h/日/周/30 天 × 模型/用途/会话，缓存命中、缓存断崖、TTFT/TPS p50/p90、API 成本；`grok2 stats` CLI 同源 | 默认 |
| 国模流式兼容 | OpenAI 兼容基线 | `reasoning_content`/`reasoning`/`reasoning_text` 别名、think 标记剥离与回填、Responses 非标事件/keepalive/未知非终止帧容错、缺失工具 id 合成、扁平缓存命中字段 | 默认 |
| 网关/网络 | 环境变量代理 | `[network]` host 后缀代理、单模型 `use_proxy`、IP 自签证书放行、`${session_id}` 会话亲和头、provider 级 `extra_headers`/`env_http_headers`/`query_params` | 配置 |
| 视觉桥 | 纯文本模型收到图片通常报错 | 主模型 `accepts_images = false` 时，用户图/工具图经 `[models] image_description` 识图模型转写；BYOK 必须显式指定，缺省剥图并提示 | 配置 |
| 上下文压缩 | 摘要套摘要，长度逐代增长 | 有界交接卡 + `.handoff` 全量历史/索引 + zcode 式 21k–32k token 硬帽；`/compact <instructions>` 保留重点；`/compress-fast` 零模型调用清旧工具结果 | 默认 + 命令 |
| 长回合成本 | 无 | replay diet（默认开，阈值 20 calls/200k prompt）、idle-wait LLM 压缩、冷窗口 deterministic microcompaction（默认开）、阈值空闲压缩（实验） | 默认/配置 |
| 工具输出压缩 | 无 | headroom 风格压缩 bash/MCP 结果，`exit_code`/`stderr` 无损；原文存 `<<ccr:HASH>>`，`expand_output` 取回 | 配置（默认关） |
| 定时任务 | interval 型 scheduler | `/loop` 支持 `19:00`/`weekdays 19:00`，TUI 预览；scheduler 工具直挂；host 常驻计划（TUI 关闭也跑）设计已定稿 | 默认/设计 |
| Code Mode | 无 | `codemode` 脚本工具：只读内建 + MCP 目录、`help()`/`ALL_TOOLS`、嵌套 hook/plan/permission 门、30 s/50 calls/32 KiB；需 1.98 + feature 构建；`[codemode] enabled = true` 或 `GROK_CODEMODE=1` | 实验 |
| LSP | `lsp` 工具默认关 | 默认开；8 个只读 op + `lsp_rename`；5 语言 builtin 检测；`/lsp` 面板；懒启动；诊断被动回喂 | 默认 |
| TUI | 英文、6 套主题 | 中文 i18n（1400+ 条）、20 套主题、rewind 分支树、`/style`、欢迎屏、等待文案、通知、队列 Send now、状态行 | 默认/配置 |
| Workflow/子 agent | 基础编排 | workflow 可见输出原位编辑/隐藏、子 agent 工具面白名单、跨供应商模型组、headless 拒绝续跑 | 配置/命令 |
| Hooks | 7 事件 | 新增 `BeforeModelCall`（出站消息改写）与 `PostCompact`（压缩后重注入） | 配置 |
| Windows | 通用实现 | `[shell] backend` 五选一（pwsh/powershell/bash/gash/cmd）、protoc/路径/identity 修复、测试门控 | 配置/默认 |
| 观测/诊断 | 基础 | 用量账本 purpose/session、缓存断崖、`/loop-detect`、`[api_dump]`、状态行 `api-calls`/`api-retries`/`cache-misses`/`perf` | 默认/配置 |
| 默认值 | 上游 | 中文、状态行开、LSP 开、自动更新关、API dump 开、压缩交接/replay diet/idle 压缩开 | 默认 |
| 工程 | 上游 CI | main 直推、`PATCHES.md` 账本、`// LOCAL:` 标记、release-warm、Windows cross-compile | 工程 |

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

## 成本与上下文

### `/stats` 与用量账本

- `/stats` 按 5 小时 / 日 / 周 / 近 30 天切换（`1`–`4`），按模型/用途/会话分组（`g` 循环）；`y` 复制当前标签页。
- 每次模型调用（主循环 + recap/turn summary/title/goal/compaction 等 sidecar）追加一行到 `~/.grok/cache/model-usage.jsonl`，带 `session_id` 和 `purpose`；旧行按主循环、`unknown` 会话计。
- 成本只在模型分组显示：models.dev 主源、OpenRouter 兜底，只留原厂价；缓存 `~/.grok/cache/prices.cache`，TTL 一天。
- 状态行内置 `api-calls` / `api-retries` / `tokens` / `cache` / `cache-misses` / `think` / `perf`；`perf` 是上一回合 `ttft · tok/s`。
- 缓存断崖写入 `~/.grok/cache/cache-breaks.jsonl`，原因分 `model_switch` / `history_rewrite` / `unknown`；`/stats` 显示断崖数与断崖后未缓存 token。
- CLI：`grok2 stats --days 7 --model deepseek --limit 20 --json`。

### 压缩交接卡

长会话多次压缩后，摘要不再逐代膨胀：

- 压缩结果是有界交接卡（目标/背景/关键步骤/当前状态/活跃文件/下一步/恢复指针），超预算时保留头尾、中段省略。
- 预算按 zcode 式输出预留：`max(21k, 窗口×8%)`，不超过模型 max output（缺省 32k token）。
- 全量压缩前历史追加到 `<workspace>/.handoff/auto-compaction/<session>.jsonl`；同目录 `<session>.index.jsonl` 每块一行，记录代次、触发方式、`line_start`/`line_end`、字节范围、工具名、用户消息 preview。
- 内置 agent 提示要求先读索引，再只读命中块的行区间；目录自动写 `.gitignore`（`*`）。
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
- 模型工具：`scheduler_create`（可带 `task_id` 原地更新、`fire_immediately`）、`scheduler_list`、`scheduler_delete`。
- 单会话最多 50 条；interval 任务 7 天 TTL，墙钟任务不设 TTL；`durable: true` 让任务在会话 resume 后恢复。TUI 进程退出即停。
- 每次 fire 起一个 loop subagent，串在父会话 chain 上。`/loop` 在输入时显示 schedule/prompt 预览，模型调用 `scheduler_create` 后以实际返回替换。
- **host 常驻计划**（TUI 关闭也跑、OS timer 拉起 headless）设计已定稿，尚未实现：见 [`docs-local/scheduled-headless-runner.md`](docs-local/scheduled-headless-runner.md)。模型工具拿不到这条路径；常驻计划只能由本地交互用户创建。

### `/loop-detect`

BYOK 网关常见 ABAB 工具轮转、正文/思考重复。`/loop-detect abort|record|default` 控制越界时终止还是只计数；持久默认：

```toml
[features]
loop_detect_abort = true    # false = 只记录；GROK_LOOP_DETECT_ABORT 等价
```

记录写入 `~/.grok/cache/loop-detect.jsonl`，`/stats` 显示 `loop detects N · aborted N · recorded only N`。

## Code Mode（实验）

v1.0.92 起源码包含 Code Mode M3：模型可以用一条脚本串联多个工具，而不是逐条发工具调用。

- **工具**：`codemode`，输入 `{ code }`。脚本里可调用只读内建（Read/Search/ListDir/List/Lsp/MemorySearch/MemoryGet/WebSearch/WebFetch）与全部 MCP 工具；`help()` / `ALL_TOOLS` 每次按真实目录渲染。
- **运行时**：Monty 在专用 OS 线程执行，HostCall 经 channel 回会话；30 秒 deadline、最多 50 次嵌套调用、输出 32 KiB 截断；取消不悬挂。
- **嵌套门**：与直接调用共用 PreToolUse（config/client hooks 的 deny/ask/rewrite）、plan-mode、permission、PostToolUse/PostToolUseFailure；拒绝/工具错误映射为脚本可见异常，不写会话历史、不产普通 ACP tool row。
- **目录排除**：codemode/workflow/task/search_tool/use_tool/plan/scheduler/update_goal/feedback/monitor/media 不在脚本目录内。
- **开启条件**：顶层会话 + `[codemode] enabled = true`（或 `GROK_CODEMODE=1`；配置优先），且二进制编译了 feature `codemode-monty`。Monty 1.7 要求 Rust 1.98，主线默认 1.94，标准 release 包**不含**该 feature。

```toml
# ~/.grok/config.toml
[codemode]
enabled = true     # 优先于 GROK_CODEMODE
```

```bash
# 需要用 1.98 工具链单独构建；产物仍可命名 grok2
RUSTUP_TOOLCHAIN=1.98 cargo build --locked --release \
  -p xai-grok-pager-bin --features codemode-monty

GROK_CODEMODE=1 ./target/release/xai-grok-pager
```

CI 的 `codemode-monty-spike` 工作流会跑测试并上传 Windows feature 二进制 artifact。脚本使用中遇到工具描述/schema/错误文案不顺手，按 [`codemode-friction`](.grok/skills/codemode-friction/SKILL.md) 记录到它的 friction log，攒够后统一修。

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
- **队列 Send now**：队列行的 `[Send now]` 把排队 prompt 作为回合中插话（interjection）立即送入，不再等回合结束。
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
| `/stats` | 时间窗 × 模型/用途/会话；成本、缓存命中、缓存断崖、TTFT/TPS、loop detect 汇总 |
| `grok2 stats` | 同源 CLI，`--days`/`--model`/`--limit`/`--json` |
| `/usage` | 7 家供应商套餐余量或 DeepSeek 余额；按 `base_url` host 自动判定，TTL 缓存，过期先显旧值再后台刷新 |
| `[api_dump]` | 异常请求/响应/SSE 前缀落盘，`index.ndjson` 一行一文件；429 排除；凭据打码 |
| `/loop-detect` | ABAB/重复正文/重复思考的终止或记录策略 |
| 状态行 | `api-calls`（✓/✗）、`api-retries`、`cache-misses`、`perf`（ttft/tok/s）、`think` |
| `grok2 doctor` | 终端、剪贴板、颜色、输入能力检查 |
| `grok2 inspect` | 本目录实际生效的配置层（含 requirements/managed） |

用量账本落在 `~/.grok/cache/model-usage.jsonl`；缓存断崖在 `cache-breaks.jsonl`；loop detect 在 `loop-detect.jsonl`；价格缓存在 `prices.cache`。`limit-probe` 还会被动落盘限流头/429 现场，供离线反推 TTL/RPM/TPM。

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
| 工具输出压缩 | 无 | 关 | 开启：`[tool_output_compression] enabled = true` |
| Code Mode | 无 | 关 | 开启：标准包不含；需 1.98 + `codemode-monty` + `[codemode] enabled = true`（或 `GROK_CODEMODE=1`） |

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
| `[tool_output_compression]` | 工具输出压缩（默认关，实验） |
| `[api_dump]` | 异常 API 落盘（默认开，含体积/文件数上限） |
| `[codemode] enabled` | Code Mode 总开关（默认关；配置优先于 `GROK_CODEMODE`；需 feature 构建） |
| `[ui.status_line] type` / `items` | 状态行开关与段集合 |
| `[notifications]` | 桌面通知与提示音（opt-in） |
| `[cli] auto_update` | 恢复自动更新（默认关） |

## CLI 与斜杠命令增量

**CLI**

| 命令/参数 | 说明 |
|---|---|
| `grok2 stats [--days N] [--model TEXT] [--limit N] [--json]` | 本地用量/成本/性能报表 |
| `--non-interactive-denial continue` | headless 专用：审批阻塞转 PolicyDeny 并续跑 |
| `grok2 models` | 模型与认证状态 |
| `grok2 inspect` / `grok2 doctor` | 配置层检查 / 终端能力检查（上游已有，排障常用） |
| argv0 identity | 二进制改名后 `--help`/`--version`/提示跟随实际名字（`grok2`），不再硬编码 `grok` |

**斜杠命令**

| 命令 | 说明 |
|---|---|
| `/auth` | 供应商五步配置面板 |
| `/usage` | 套餐余量/余额面板（7 家） |
| `/stats` | 用量、成本、缓存、性能、断崖、loop detect |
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

**工具增量**：`lsp_rename`、`codemode`（feature）、`expand_output`（工具输出压缩开启时）；`scheduler_create/list/delete` 增加墙钟日程与 TUI 预览。

## 与上游同步、构建与开发

- **同步模型**：本树由上游 monorepo 定期同步，[`SOURCE_REV`](SOURCE_REV) 记录对应 commit。上游同步会覆盖同步文件；本地补丁登记在 [`docs-local/PATCHES.md`](docs-local/PATCHES.md)，本地插入行带 `// LOCAL:` 注释，同步后按账本核对重放。`docs-local/` 上游不存在，不会冲突。
- **分支纪律**：直接在 `main` 施工，功能/修复/重构都提交 main；CI 绿后按 `vX.Y.Z` 打 tag。历史 `feat/local-*` 分支只作考古，不再新增。
- **CI**：docs-only 改动被 `build.yml` 的 `paths-ignore` 跳过；功能改动一次推送一批，main 红了当班修。发版由 `release.yml` 在 tag 上构建 Linux 与 Windows（Windows 用 cargo-xwin 交叉编译），`release-warm` 负责缓存预热。

### 从源码构建

要求：

- **Rust**：工具链由 [`rust-toolchain.toml`](rust-toolchain.toml) 固定（1.94）；`rustup` 首次构建自动安装。
- **[DotSlash](https://dotslash-cli.com)**：让 [`bin/`](bin/) 下的 hermetic 工具（主要是 `bin/protoc`）自动下载运行；构建前装好并确保 `dotslash` 在 `PATH`。也可自备 `protoc`（Windows 本机无 DotSlash 时，把真实 protoc 放进 `PATH`）。

```bash
cargo build -p xai-grok-pager-bin --release   # 产物 target/release/xai-grok-pager（发行时改名 grok2）
cargo run -p xai-grok-pager-bin               # 直接跑 TUI

# Code Mode（实验）：需要 Rust 1.98
RUSTUP_TOOLCHAIN=1.98 cargo build --locked --release \
  -p xai-grok-pager-bin --features codemode-monty
```

### 验证

本机默认走 CI 验证，避免占用存储与时间；获得明确授权时，Windows 测试统一走 `scripts-local/ctest.sh -p <pkg> --lib`（L0 白名单 + L1 环境注入 + L2 `win-skip.txt` 跳过），禁止裸跑 `cargo test`。上游套件级回归留给 Linux CI。

### 内置文档与专题

- **TUI 内文档**：`/docs`，或直接读 `crates/codegen/xai-grok-pager/docs/user-guide/`。重点：[`11-custom-models.md`](crates/codegen/xai-grok-pager/docs/user-guide/11-custom-models.md)（第三方模型全量）、[`29-local-enhancements.md`](crates/codegen/xai-grok-pager/docs/user-guide/29-local-enhancements.md)（本地增强总表）、[`26-config-reference.md`](crates/codegen/xai-grok-pager/docs/user-guide/26-config-reference.md)（配置全表）、[`10-hooks.md`](crates/codegen/xai-grok-pager/docs/user-guide/10-hooks.md)（hooks 事件）、[`25-status-line.md`](crates/codegen/xai-grok-pager/docs/user-guide/25-status-line.md)（状态行）。
- **仓库专题**：[`docs-local/PATCHES.md`](docs-local/PATCHES.md)（补丁账本）、[`docs-local/scheduled-headless-runner.md`](docs-local/scheduled-headless-runner.md)（host 定时任务定稿）、[`docs-local/codemode-port/implementation-plan-2026-12-12.md`](docs-local/codemode-port/implementation-plan-2026-12-12.md)（Code Mode）、[`docs-local/compaction-handoff-2026-12-13.md`](docs-local/compaction-handoff-2026-12-13.md)（压缩交接卡）、[`docs-local/token-economy-port/`](docs-local/token-economy-port/)（token 经济）、[`docs-local/WIN-TEST-GATE.md`](docs-local/WIN-TEST-GATE.md)（Windows 测试门控）。

## 来源与许可

- 上游：[xai-org/grok-build](https://github.com/xai-org/grok-build)；本树对应上游 commit 记录在 [`SOURCE_REV`](SOURCE_REV)。
- 第一方代码遵循 **Apache License 2.0**（见 [`LICENSE`](LICENSE)）；第三方与 vendored 代码保留原许可，见 [`THIRD-PARTY-NOTICES`](THIRD-PARTY-NOTICES)、[`third_party/NOTICE`](third_party/NOTICE) 与 [`crates/codegen/xai-grok-tools/THIRD_PARTY_NOTICES.md`](crates/codegen/xai-grok-tools/THIRD_PARTY_NOTICES.md)。
- 本仓库是**非官方**发行：不提供 grok 账号、订阅或额度；用第三方模型时请遵守各提供商的服务条款。
