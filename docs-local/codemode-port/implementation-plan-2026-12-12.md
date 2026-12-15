# Grok Build Code Mode 实施方案（规划）

**结论：** 按“ABI 先行、运行时后选、嵌套权限门为核”的路线落地。第一个可交付里程碑是新的
`xai-grok-codemode` crate（请求/事件/结果 ABI、MockRuntime、声明渲染、名字归一），随后用
Monty 做 feature 隔离的 CI spike；在体积与构建门槛通过前不默认开启。完整版仍走
`docs-local/codemode-port/README.md` §6 的 freeform + 全工具链路，首个用户可见试点只开放
只读工具与 MCP。

**依据：**
- 行为契约：`docs-local/codemode-port/pi-and-runtime-2026-12-11.md`
- 完整接入 gate：`docs-local/codemode-port/README.md` §2、§5、§6
- 本仓现状：v1.0.90；`codemode` 尚无代码；无 `NestedToolService`；无客户端 freeform/custom tool 链路
- 本机限制：按 `AGENTS.md` 不跑本地 `cargo build/check/test`；验证走 CI 与只读审查

---

## 0. 起点与边界

### 0.1 已有可复用底座

| 机制 | 位置 | 复用方式 |
|---|---|---|
| 工具 → 会话 host 通道 | `implementations/grok_build/workflow/mod.rs`、`session/workflow/request_service.rs` | `codemode` 工具用同一模式：资源里取 handle，发请求，oneshot 等结果 |
| Rhai 同步宿主调用 | `xai-workflow/src/engine.rs` | 解释器跑在阻塞线程，host 调用经 channel 往返；Monty spike 采用同构 |
| 工具准备与权限门 | `session/acp_session_impl/tool_calls.rs` 的 `prepare_tool_call` | 抽取可复用的 gate；嵌套调用不得绕过 |
| 工具目录与定义 | `FinalizedToolset::tool_definitions()` / `tool_identity()` | 生成 codemode 目录、读只读标记、名字归一 |
| 延迟工具与 MCP | `session/tool_index.rs`、`implementations/search_tool` | codemode 目录可覆盖被延迟的 built-in 与 MCP 工具 |
| 统一日志/账本 | `xai-grok-telemetry::unified_log` | `shell.codemode.*` 事件 |

### 0.2 现状缺口

1. 没有 `codemode` 工具、运行时适配层、工具目录、声明渲染。
2. 没有 `NestedToolService`；`prepare_tool_call` 与 ACP 更新、权限提示、历史写入耦合。
3. Responses 只有 function tool 的正式链路；custom/freeform tool 只有 backend `x_search` 的读取分支。
4. 没有 `[codemode]` 配置、没有对应 TUI/状态行展示。
5. 工作树当前有 66 个已修改文件（未提交）。实施前先确认这些改动是先提交还是隔离，避免与 codemode 批次混在一次 push 里。

---

## 1. 目标与非目标

### 1.1 目标（沿用既有验收口径）

| 维度 | 目标 |
|---|---|
| 步数 | 终端密集型会话的 model step 降 15%–30% |
| 成本 | 长回合输入成本再降 15%–25% |
| 能力 | 一个脚本内完成多步只读/MCP/编辑/终端调用，只把压缩结果回灌主上下文 |
| 安全 | 每次嵌套调用走现有权限、hook、plan mode、锁、取消 |
| 回放 | freeform custom call 与 tool output 严格配对；Chat/Messages 走 JSON fallback |
| 缓存 | 同会话 cache 命中下降 ≤2% |
| 构建 | Windows release <55 分钟；二进制增量 ≤15 MB |
| 稳定 | Code Mode 失败率 <5% |

### 1.2 非目标（本轮明确不做）

- 持久 `store/load`、跨进程快照恢复。
- 远端沙箱（Cloudflare/远程 worker）。
- v1 不并行维护 Python 与 JS 两套运行时。
- 改变现有直接工具的行为或协议。
- 用 code mode 替代 workflow（Rhai 继续只服务 workflow journal）。

---

## 2. 关键决策（建议值，待用户拍板）

| 决策 | 建议 | 理由 |
|---|---|---|
| 运行时 | **Monty（Python 子集）先 spike** | 纯 Rust crate、host function 暂停/恢复、限额原生；Python 是模型最熟的脚本语言 |
| 运行时备选 | psychoscript Rust crate → rquickjs | 只在 Monty 语言子集/体积/构建不达标时启用；ABI 不变 |
| 隔离级别 | spike 用 in-process；**正式版用 worker 子进程** | Monty 文档明确：in-process 的 abort 会带走主进程；内存限额还要求 `monty-alloc` 作为全局分配器，不能为 CLI 全局替换 |
| 首个传输形态 | **function tool `{ "code": "..." }`** | 现有三条 wire（Responses/Chat/Messages）都支持；先把行为与权限跑通 |
| freeform | M5 再加，仅 Responses | custom tool 声明、流式输入、回放配对都要改；先用 JSON 验证价值 |
| 试点工具面 | 只读 + MCP | 与既有 S1 一致；写/终端在权限门稳定后放开 |
| 默认开关 | **默认关闭，`[codemode] enabled = true` 才注册** | 先狗粮，不把半成品给默认用户 |
| 限额 | 30s / 50 calls / 32 KB / 递归 200 / 代码 64 KB | 沿用文档；堆上限只在 worker 形态生效 |
| 持久化 | v1 不做 | 规避快照反序列化信任边界 |
| 模型可见声明 | 静态工具描述 + 运行时 `help()`；stub 渲染器先做但暂不塞进 tools | 工具定义在 finalize 时固定，MCP 在之后注册；静态描述保证字节稳定 |
| 直接工具隐藏 | 试点保持可见；完整版可配 `direct_tools = "hide_catalog"` | 先降低行为突变；隐藏是成本优化项，不是安全边界 |

---

## 3. 总体架构

```text
model
  │  codemode({"code": "..."})           # 试点：function tool
  ▼
CodeModeTool (xai-grok-tools)
  │  resources: CodeModeHostHandle
  │  send CodeModeRunRequest + oneshot
  ▼
SessionActor (local task)
  │  codemode service (spawn_local)
  │    ├─ catalog: 从 live toolset 生成允许的工具清单
  │    ├─ runtime: 专用 OS 线程 / worker 子进程
  │    ├─ host call loop:
  │    │    HostCall { seq, wire_name, args }
  │    │      → NestedToolService.invoke()
  │    │      → PreToolUse hooks / plan mode / permission / dispatch / PostToolUse
  │    │      → resume(value)
  │    ├─ cancel token / deadline
  │    └─ CodeResult
  ▼
CodeModeToolOutput → 模型可见文本（value + prints + 失败轨迹摘要，32 KB 截断）
```

### 3.1 组件职责

| 组件 | 职责 |
|---|---|
| `xai-grok-codemode`（新 crate） | 语言无关 ABI、名字归一、JSON Schema → Python stubs、结果截断、MockRuntime、Monty adapter |
| `CodeModeTool`（`xai-grok-tools`） | 模型可见工具；校验参数；把请求转给会话；把结果转成模型文本 |
| `session/codemode/service.rs` | 每会话一个请求循环；启动/取消运行时；驱动 host call；写统一日志 |
| `session/codemode/catalog.rs` | 从 `FinalizedToolset` 生成目录；allowlist；名字冲突；digest |
| `session/codemode/nested.rs` | 嵌套调用门：解析、hook、plan mode、权限、派发、PostToolUse、锁 |
| `session/codemode/monty.rs`（或 crate adapter） | Monty `MontyRun` / `RunProgress` 映射；限额外；错误分类 |

### 3.2 为什么不把解释器放在 async 任务里

Monty 是同步解释器；放在 LocalSet 上会阻塞整个会话的异步推进。解释器跑专用 OS 线程（或
worker 子进程），host 调用经 `std::sync::mpsc` / `oneshot` 与本地服务往返；这与
`xai-workflow` 的 Rhai 线程模型同构，已有先例。

---

## 4. ABI 设计

### 4.1 请求、限额、结果

```rust
pub struct CodeRequest {
    pub code: String,
    pub language: CodeLanguage,      // Python | JavaScript
    pub limits: CodeLimits,
    pub parent_call_id: String,      // 外层 codemode tool call
    pub turn_id: Option<u64>,
    pub catalog_digest: String,
}

pub struct CodeLimits {
    pub timeout_ms: u64,             // 30_000
    pub max_tool_calls: u32,         // 50
    pub max_output_bytes: usize,     // 32 * 1024
    pub max_code_bytes: usize,       // 64 * 1024
    pub max_recursion: u32,          // 200
    pub max_heap_bytes: Option<usize>, // 仅 worker 形态
}

pub struct CodeResult {
    pub value: Option<serde_json::Value>,
    pub output: String,              // stdout/stderr 合并；已截断
    pub tool_calls: Vec<ToolCallTrace>,
    pub logs_truncated: bool,
    pub code_truncated: bool,
    pub error: Option<CodeError>,
    pub duration_ms: u64,
}

pub struct ToolCallTrace {
    pub seq: u32,
    pub name: String,                // 原始 wire name
    pub args_bytes: usize,
    pub result_bytes: usize,
    pub status: CallStatus,          // Ok | Error | Cancelled
    pub duration_ms: u64,
}

pub struct CodeError {
    pub kind: CodeErrorKind,         // Script | Timeout | Cancelled | Limit | Runtime | Host
    pub message: String,             // 截断后的诊断
    pub line: Option<u32>,
}
```

### 4.2 解释器 ↔ host 的同步桥

v1 不引入完整事件流；用一个阻塞桥，语义等价于 pi 的 `tools.<name>()`：

```rust
pub trait HostCallBridge {
    fn call(&mut self, name: &str, args: serde_json::Value) -> Result<serde_json::Value, HostCallError>;
    fn emit(&mut self, text: &str);            // print/console
    fn cancelled(&self) -> bool;               // 解释器在长循环里可轮询
}

pub trait CodeRuntime: Send {
    fn execute(&mut self, request: &CodeRequest, host: &mut dyn HostCallBridge) -> CodeResult;
}
```

- `HostCallBridge::call` 在解释器线程阻塞，等待会话服务完成嵌套调用。
- 取消：服务侧停止回复并置取消位；桥返回 `HostCallError::Cancelled`；CPU 死循环由
  `max_feed_duration` 兜底。
- 并行调用（`asyncio.gather`）留到 M6；v1 顺序执行，语义简单、可回放。

### 4.3 Monty 映射

| ABI | Monty |
|---|---|
| `code` | `MontyRun::new(code, "codemode.py", vec![], CompileOptions::default())` |
| host functions | `MontyObject::function(name, None)` 作为 input；`RunProgress::FunctionCall` → `call.resume(value, writer)` |
| stdout/stderr | `PrintWriter` 的收集模式；host 侧按 32 KB 截断 |
| `timeout_ms` | `ResourceLimits.max_feed_duration`（墙钟）+ 服务侧 deadline |
| `max_tool_calls` | host 计数；超限用 `call.abort(...)` 抛不可捕获异常（Monty 的 `max_suspensions` 语义由 host/worker 计数） |
| `max_recursion` | `ResourceLimits.max_recursion_depth` |
| `max_heap_bytes` | worker 的 `--max-memory`；in-process 不做（需要全局 `monty-alloc`） |
| 错误 | `MontyException` 的 traceback → `CodeError { kind: Script, line }`；超时/限额单独分类 |
| JSON ↔ 值 | 手写 `serde_json::Value` ↔ `MontyObject`（dict/list/str/int/float/bool/None）；不可 JSON 化的值转 `repr` 字符串 |

**待 M2 验证：** `MontyRun` / `MontyObject` 是否 `Send`；`PrintWriter` 收集 API 的具体签名；
`call.abort` 的错误类型；Windows 上的 `max_feed_duration` 行为。

---

## 5. 工具目录、名字与声明

### 5.1 目录来源

- `FinalizedToolset::tool_definitions()` 拿到全部工具（含 MCP 与被延迟的 built-in）。
- `FinalizedToolset::tool_identity(name)` 拿 `read_only` 与 `ToolKind`。
- 试点过滤：
  - 保留：`Read`、`Search`、`ListDir`、`List`、`Lsp`、`MemorySearch`、`MemoryGet`、`WebSearch`、`WebFetch`；MCP 工具。
  - 排除：`codemode` 自身、`workflow`、`task`、`send_subagent_message`、`search_tool`、`use_tool`、`enter_plan_mode`、`exit_plan_mode`、`ask_user_question`、`scheduler_*`、`update_goal`、`send_feedback`、媒体生成、`monitor`、`kill_task`、`wait_tasks`。
- 写/编辑/终端在 M6 放开；`read_file` 的图片/PDF 输出在 v1 转成文本提示（`[image omitted]`），不把 base64 回灌脚本。

### 5.2 名字归一

- Python 标识符：`[A-Za-z_][A-Za-z0-9_]*`；非标识符字符归一为 `_`。
- MCP 名 `server__tool` 保留 `tools["server__tool"]` 原始键；归一后名字冲突时**拒绝目录构建**并返回明确错误，不静默覆盖。
- 生成 `ALL_TOOLS = [{name, py_name, description}]` 与 `help()`；`help()` 输出一行式签名 + 短描述。

### 5.3 声明渲染

`render_python_stubs(catalog) -> String`：

```python
# codemode catalog v1 (digest: <blake3>)
def read_file(target_file: str, offset: int | None = None, limit: int | None = None) -> Any: ...
def grep(pattern: str, path: str | None = None, glob: str | None = None) -> Any: ...
def mcp__linear__save_issue(title: str, ...) -> Any: ...
```

- 固定按 wire name 排序；不带时间戳/会话 id；digest 只随目录内容变化。
- 属性约束渲染为注释标签：`# @integer @minimum 1`。
- **注入位置：** M1 先只用于 `help()`；M4 评估是否放进 `codemode` 工具描述。工具定义在
  finalize 时构建，MCP 在之后注册，直接塞目录会让描述与真实工具面不一致；`help()` 每次调用
  读取 live catalog，天然一致。

---

## 6. 嵌套调用门（本方案的核心）

### 6.1 必须复用的门

| 门 | 现有实现 | 嵌套处理 |
|---|---|---|
| 参数解析/规范化 | `bridge.try_parse` + `normalize_empty_arguments` | 直接复用 |
| PreToolUse hooks | `apply_pre_tool_use_gate` | 抽取为嵌套可用；deny/ask/rewrite 语义一致 |
| plan mode | `plan_mode_edit_gate` | 只读工具放行；编辑类在 M6 按同一规则拒绝 |
| 权限 | `PermissionHandle::request` | 用合成 `ToolCallUpdate` 请求；父 call id 写入 `_meta` |
| 派发 | `dispatch_observed` | 直接复用；per-call 锁在 M6 加 |
| PostToolUse | `dispatch_post_tool_use_hook` | 运行 hook；`model_output` 作为脚本拿到的值，additional context 汇总到最终结果 |
| 取消 | turn task abort / drop | 工具 drop → cancel token → 服务停止 host call → 运行时终止 |

### 6.2 明确不做的捷径

- 不走 `call_raw` / `InnerDispatch` 快路径。
- 不把嵌套调用的结果推进 `chat_state` 历史；脚本结果只回灌一次。
- 不把嵌套调用注册成普通 ACP tool row（默认）；权限提示与统一日志足够，TUI 噪声可控。
  需要调试时用 `[codemode] verbose_nested_calls = true` 打开。
- 不把 `prepare_tool_call` 原样复用：它绑定 ACP 更新、历史写入与 `ToolLoop` 控制流；
  嵌套路径需要自己的 `NestedOutcome`，避免把脚本内部失败变成回合级失败。

### 6.3 建议的抽取方式

在 `tool_calls.rs` 内把 `prepare_tool_call` 的纯门部分拆成：

```rust
struct GateInput<'a> { call, raw_input, dispatch_target, mcp_preparation, ... }
struct GateOutcome { parsed: ToolInput, args: Value, hook_ask, hook_notes, rewrite, access_kind }
async fn run_tool_gate(&self, input: GateInput<'_>) -> Result<GateOutcome, GateDeny>
```

`prepare_tool_call` 与 `NestedToolService` 都调用它；`prepare_tool_call` 保留 ACP/历史副作用，
`NestedToolService` 把 `GateDeny` 映射成脚本可见错误。这样权限/hook 只有一份实现，避免漂移。

### 6.4 取消与锁

- `CodeModeTool::run` 持有一个 `CancelOnDrop` guard；future 被 abort 时置位。
- 服务在 host call 派发与等待上 `select!` 取消位；in-flight 嵌套 dispatch future 直接 drop。
- Monty in-process 的 CPU 死循环靠 `max_feed_duration`；正式版 worker 用 `terminate` 硬杀。
- M6 写工具：复用 `lock_path_for_args` 的 key 规则，按路径加锁；读工具不加写锁。

---

## 7. 配置与开关

```toml
[codemode]
enabled = false                  # 默认关闭
runtime = "python"               # python（后续 javascript）
transport = "json"               # json（后续 freeform）
tool_scope = "read_only_mcp"     # read_only_mcp | all
timeout_ms = 30000
max_tool_calls = 50
max_output_bytes = 32768
max_code_bytes = 65536
max_recursion = 200
max_heap_bytes = 67108864        # 仅 worker 形态
direct_tools = "keep"            # keep | hide_catalog
verbose_nested_calls = false
```

- 优先级：`[codemode]` > 环境变量（`GROK_CODEMODE=1` 等）> 默认关闭。
- 实现状态（v1.0.93）：`[codemode] enabled` 已落地（`Option<bool>`，默认关闭，配置优先于
  `GROK_CODEMODE`）；其余键留待后续。
- 只在顶层会话注册；子代理默认不带（与 workflow 的顶层限制一致），后续按能力模式评估。
- 配置键加入 `Config` 的 `serde_ignored` 白名单与 `config_tests`，避免“unrecognized key”告警。
- 能力模式：`CapabilityMode::filter` 把 `CodeMode` 归到元工具类（始终允许），真正的安全边界在
  嵌套门；这一点必须在测试里覆盖，防止只靠 capability 过滤。

---

## 8. 模型可见面与缓存

### 8.1 工具描述（静态）

`codemode` 的工具描述固定包含：

- 用途：一次脚本完成多步工具调用，只返回压缩结果。
- 语言与入口：Python 子集；顶层 `return` 返回值；`print()` 进 output。
- 目录发现：`print(help())` 或 `ALL_TOOLS`。
- 限额与错误语义。
- 两三个短示例（读多个文件后过滤、批量 grep、MCP 串联）。

描述里不列具体工具签名，避免 finalize 时 MCP 尚未注册导致的不一致。

### 8.2 系统提示

在 `templates/prompt.md` 增加条件段：

```text
${%- if tools.by_kind.code_mode %}
# Code Mode
... 何时使用、如何发现工具、失败后如何修复 ...
${%- endif %}
```

改模板后按既有流程重新生成 `prompt_encrypted.rs`（`scripts/encrypt_templates.py`）。

### 8.3 缓存验收

- 同会话内 `codemode` 描述字节稳定；`help()` 输出不进请求前缀，只进 tool result。
- 目录 digest 进统一日志；cache 断崖记录补 `codemode_digest` 字段，便于 A/B。
- 隐藏直接工具（若启用）只在会话启动/工具面变化时发生一次；同会话内不重排。

---

## 9. 观测

统一日志事件：

| 事件 | 字段 |
|---|---|
| `shell.codemode.started` | tool_call_id、turn_id、runtime、limits、catalog_digest、tool_count、code_bytes |
| `shell.codemode.host_call` | seq、tool、args_bytes、status、result_bytes、duration_ms |
| `shell.codemode.completed` | value_bytes、output_bytes、calls、failed_calls、truncated、error_kind、duration_ms |
| `shell.codemode.cancelled` | reason、seq、elapsed_ms |
| `shell.codemode.catalog` | digest、tool_count、hidden_direct_count、name_collisions |

`/stats` 后续增加 codemode 分组（calls/turn、失败率、平均 host calls）；M4 先保证事件可观测。

---

## 10. 里程碑

> 每个里程碑一次 push，CI 绿后进入下一个；不为一处改动单独烧构建。

### M0 — 设计冻结（0.5 人日，仅文档）

- 把本方案落到 `docs-local/codemode-port/implementation-plan-2026-12-12.md`。
- 更新 `pi-and-runtime-2026-12-11.md` 的三条新事实：`monty-pool` 需要 worker 二进制；
  内存限额需要全局 `monty-alloc`；Responses 的 custom tool 需要新增流式/回放分支。
- 验收：用户确认运行时、试点范围、默认关闭、freeform 时机。

### M1 — ABI + MockRuntime + 声明渲染（2–3 人日）

新增 `crates/codegen/xai-grok-codemode`：

- `types.rs`：`CodeRequest/CodeLimits/CodeResult/ToolCallTrace/CodeError`。
- `runtime/mod.rs`：`CodeRuntime` + `HostCallBridge`。
- `runtime/mock.rs`：按脚本化序列返回 host call，覆盖成功、错误、超时、取消、未完成调用。
- `names.rs`：标识符归一、原始键保留、冲突拒绝。
- `declarations.rs`：JSON Schema → Python stubs、固定排序、digest、超尺寸裁剪。
- `result.rs`：32 KB 截断、错误分类、trace 摘要。
- 单元测试覆盖：名字冲突、schema 渲染字节稳定、截断边界、Mock 取消。

验收：`cargo test -p xai-grok-codemode` 在 CI 绿；不改任何现有行为。

### M2 — Monty 依赖 spike（2–3 人日 + CI）

- `Cargo.toml` 加 optional `monty` / `monty-types`，feature `codemode-monty`，默认关闭。
- `runtime/monty.rs`：`MontyRun` 驱动、`FunctionCall` resume、`PrintWriter` 收集、限额映射、
  错误分类、JSON ↔ `MontyObject`。
- 集成测试/示例：脚本调用 fake host function，验证 value/print/error/timeout。
- CI 增加手动 `workflow_dispatch` spike job：Linux/Windows 编译、记录构建时间与二进制增量；
  不进入默认 test job。
- **2026-12-12 实测约束**：Monty 1.7.0 / 1.6.0 声明 `rust-version = 1.98`，本仓
  `rust-toolchain.toml` 与默认 CI 固定 `1.94.0`。spike job 单独用 1.98；是否升主线 toolchain
  必须等 spike 数据后单独拍板，不能顺手改默认 CI。
- 验收：spike job 绿；体积/构建数据落文档；若超红线，停止并评估 psychoscript。

### M3 — 会话服务 + 嵌套门（7–11 人日）

拆成两批，先小后大：

**M3a — 服务骨架（2–3 人日，仅内部验证，不发布）**
- `CodeModeHostHandle` + `CodeModeTool` + 注册。
- `SessionActor` 增加 `codemode_tx`；`spawn_local` 服务。
- 目录构建、只读 allowlist、`help()`、`ALL_TOOLS`。
- 嵌套调用先只走 `dispatch_observed` + 只读检查；权限/hook 留 M3b。
- 验收：内部 opt-in 会话里脚本能读文件/MCP；取消不悬挂；不写历史。用户可见试点从 M3b 开始。

**M3b — 权限/hook/plan mode 对齐（5–8 人日）**
- 抽取 `run_tool_gate`；嵌套路径接 PreToolUse、plan mode、permission、PostToolUse。
- `NestedOutcome` 错误映射；权限拒绝/取消返回脚本可见错误。
- 测试：hook deny/ask/rewrite、permission reject、plan mode 拒绝、无历史写入、无 ACP 行。
- 验收：嵌套调用与直接调用的门行为一致；任何门拒绝都不能执行工具。

### M4 — 模型面 + 配置 + 观测（2–3 人日）

- `[codemode]` 配置、环境变量、`serde_ignored` 白名单、config tests。
- 静态工具描述 + `# Code Mode` 提示段 + 模板重新加密。
- 统一日志事件；`direct_tools` 隐藏逻辑（默认 keep）。
- TUI：`ToolKind::CodeMode` 的标题/渲染（最小集）。
- 验收：描述字节稳定；同一会话 cache 命中对照；事件可在 `unified.jsonl` 查到。

### M5 — Responses freeform（5–8 人日）

- 声明：`extra_tool_entries` 加 `{"type":"custom","name":"codemode","format":{"type":"text"}}`。
- 流式：`ResponseCustomToolCallInputDone` → 一条 `ToolCallDelta`（arguments 包成 `{"code": ...}`，
  或走独立 `FreeformToolCall` 事件），不把原始 delta 当 function args。
- 回放：`AssistantItem.freeform_calls` 或新 `ConversationItem::FreeformToolCall`；Responses 发
  `custom_tool_call` + `custom_tool_call_output`；Chat/Messages 回退为 function call。
- provider gate：只在支持 custom tool 的 provider 启用；其余保持 JSON。
- 测试：wire fixture 配对、混合历史拒绝、fallback 回放。
- 验收：主 provider freeform 可用；fallback 不丢功能；cache 下降 ≤2%。

### M6 — 全工具 + 狗粮 + gate（2–4 周）

- 放开 edit/write/terminal/web；加文件锁、终端背景任务语义、图片输出处理。
- 并行 host call（`asyncio.gather` / futures）与 `max_suspensions` 完整语义。
- worker 子进程形态（bundled `monty` 或 hidden subcommand）与堆限额。
- 狗粮：真实会话 3–7 天，按 §1.1 验收；不达标保持 opt-in。
- 验收：calls/turn、成本、失败率、cache、Windows release、二进制增量全部过线。

---

## 11. 文件级改动清单

### 新增

| 路径 | 内容 |
|---|---|
| `crates/codegen/xai-grok-codemode/Cargo.toml` | 新 crate |
| `crates/codegen/xai-grok-codemode/src/lib.rs` | 导出 |
| `.../src/types.rs` | ABI |
| `.../src/runtime/mod.rs` | trait |
| `.../src/runtime/mock.rs` | MockRuntime |
| `.../src/runtime/monty.rs` | Monty adapter（feature） |
| `.../src/names.rs` | 名字归一 |
| `.../src/declarations.rs` | stubs |
| `.../src/result.rs` | 截断/错误 |
| `crates/codegen/xai-grok-tools/src/implementations/grok_build/codemode/mod.rs` | `CodeModeTool` |
| `crates/codegen/xai-grok-shell/src/session/codemode/mod.rs` | 模块 |
| `.../session/codemode/service.rs` | 请求循环 |
| `.../session/codemode/catalog.rs` | 目录 |
| `.../session/codemode/nested.rs` | 嵌套门 |
| `.../session/acp_session_tests/codemode_*` | 集成测试 |

### 修改

| 路径 | 改动 |
|---|---|
| `Cargo.toml` | workspace member；workspace deps（monty 可选） |
| `crates/codegen/xai-grok-tools/src/implementations/grok_build/mod.rs` | 导出 |
| `crates/codegen/xai-grok-tools/src/registry/types.rs` | 注册 `CodeModeTool` |
| `crates/codegen/xai-grok-tools/src/types/tool.rs` | `ToolKind::CodeMode` |
| `crates/codegen/xai-grok-tools/src/tool_taxonomy.rs` | 展示名/只读分类 |
| `crates/codegen/xai-grok-tools/src/media_gen_limits.rs` | 新 kind 的空分支 |
| `crates/codegen/xai-grok-tools/src/types/tool_io.rs` / `output.rs` | 输入/输出变体（若需要） |
| `crates/codegen/xai-grok-workspace/src/capability.rs` | `ALL_TOOL_KINDS` + `kind_allowed` |
| `crates/codegen/xai-grok-shell/src/session/mod.rs` | 声明 `codemode` 子模块 |
| `crates/codegen/xai-grok-shell/src/session/acp_session.rs` | `codemode_tx` 字段 |
| `.../session/acp_session_impl/spawn.rs` | 建通道、spawn 服务、注册资源 |
| `.../session/acp_session_impl/tool_calls.rs` | 抽取 `run_tool_gate`；嵌套模式 |
| `.../session/acp_session_impl/cancel.rs` | 取消 codemode 运行 |
| `.../session/acp_session_impl/sampler_turn.rs` | 目录 digest / 隐藏直接工具 |
| `.../agent/config.rs` + `config_tests.rs` | `[codemode]` |
| `.../util/config/*` | env/raw key 解析 |
| `crates/codegen/xai-grok-agent/src/builder.rs` | 顶层 gating |
| `crates/codegen/xai-grok-agent/templates/prompt.md` + `scripts/encrypt_templates.py` | Code Mode 段 |
| `crates/codegen/xai-grok-pager/src/acp/tracker.rs` | 标题（可选） |
| `crates/codegen/xai-grok-sampling-types/src/conversation*.rs` | freeform（M5） |
| `crates/codegen/xai-grok-sampler/src/stream/responses.rs` | custom tool（M5） |
| `crates/codegen/xai-grok-sampler/src/client.rs` | custom tool 声明（M5） |
| `.github/workflows/build.yml` | codemode crate 测试 + 可选 spike job |
| `docs-local/codemode-port/*`、`docs-local/PATCHES.md`、`AGENTS.md` | 记录与状态 |

---

## 12. 验证计划（无本地构建）

1. **单元/集成测试**
   - `xai-grok-codemode`：ABI、Mock、名字、声明、截断。
   - shell：`codemode_service_*`、`codemode_nested_gate_*`、`codemode_cancel_*`。
   - sampling-types：freeform 回放配对、Chat fallback。
2. **CI**
   - Linux test job 增加 `-p xai-grok-codemode`。
   - `xai-grok-shell` 现有 test job 覆盖新集成测试。
   - Windows 保持编译；M2 的 monty spike 用独立 `workflow_dispatch` job，记录构建时间与
     `target/release` 二进制增量。
3. **只读代码审查**
   - 嵌套门逐项对照 `prepare_tool_call` 的权限/hook 分支。
   - 缓存：同一会话两次请求的 tools 描述字节对比（dump 或 fixture）。
4. **运行时验证**
   - M2/M6 需要真实运行；按 `AGENTS.md` 先向用户申请授权，或并入唯一一轮 CI。
5. **TUI**
   - 手工验证 codemode 行、权限提示、取消、`/stats`（M4）。

---

## 13. 风险与停止条件

| 风险 | 触发 | 应对 |
|---|---|---|
| Monty in-process 崩溃带走主进程 | 模型代码触发 abort | 正式版 worker 子进程；spike 不发布 |
| 堆限额不可用 | in-process 需要全局 `monty-alloc` | 不在主进程换分配器；用 worker |
| 二进制/构建超预算 | Windows release >55 min 或 +>15 MB | 停 Monty，评估 psychoscript/rquickjs |
| Python 子集不够 | 常见脚本写法不支持 | 运行时 ABI 不变，换 JS；记录缺口 |
| 嵌套门绕过 | hook/permission 分支漂移 | 抽取单份 gate；fixture 覆盖 deny/ask/rewrite |
| 权限提示过多 | 每个嵌套调用都弹窗 | 只读工具按规则放行；批量/脚本级提示后评估 |
| freeform 协议不稳 | provider 拒绝 custom tool | JSON `{code}` 保底；按 provider 灰名单 |
| 缓存回退 | 描述/目录抖动 | 静态描述；digest 固定；隐藏工具只在启动时 |
| 模型代码质量差 | 失败率 >5% | `help()` + 诊断 + 修复轮；必要时关闭默认 |

**停止条件：** M2 体积/构建超红线；M3b 无法保证嵌套调用走同一权限/hook 门；M5 provider
无法稳定 fallback；M6 狗粮失败率 >5% 或 cache 下降 >2% 且无解释。任何一条成立，保持 opt-in
或停止，不进入默认开启。

---

## 14. 待用户拍板

1. **运行时**：Monty（Python）先 spike，还是直接走 psychoscript（JS）？
2. **试点门**：M3b 的完整权限/hook 门完成后再开放 opt-in，还是允许先做只读、无 hook 的内部
   spike（不发布）？
3. **传输**：先 function tool `{code}`（建议），还是直接做 freeform？
4. **工具可见性**：试点保持直接工具可见（建议），还是一开始就隐藏 catalog 工具？
5. **CI 授权**：M2 需要一次带 `monty` 依赖的 CI 构建（Linux/Windows 编译 + 体积记录）；是否
   授权这次 push/构建？

---

## 15. 下一步（批准后）

1. 把本方案写入 `docs-local/codemode-port/implementation-plan-2026-12-12.md`，更新
   `pi-and-runtime-2026-12-11.md` 的三条新事实。
2. 确认工作树里 66 个未提交文件的处理方式，保证 codemode 批次独立。
3. 开工 M1：新增 `xai-grok-codemode`，不碰现有行为；一次 push，等 CI 绿。

---

## 16. 执行状态（2026-12-12）

- **M0 完成**：本计划入库；`pi-and-runtime-2026-12-11.md` 补三条事实（`monty-pool` 需 worker
  二进制、in-process 堆限额需全局 `monty-alloc`、Responses custom tool 需新流式/回放分支）。
- **M1 代码完成**：`crates/codegen/xai-grok-codemode` 含 ABI、名字归一、Catalog/digest、
  Python stubs/help、32KB 截断、MockRuntime/RecordingBridge 与单测；已登记 workspace 成员与
  Linux/Windows CI。
- **本地只读验证**：`rustfmt --check` 通过；`cargo metadata --locked --no-deps` 能解析新 crate
  与 `Cargo.lock`。按本机构建禁令，未运行 `cargo build/check/test`。
- **M1 CI 首跑红（48990118442）**：仅两处声明测试失败——可选参数 schema 已是 `["integer",
  "null"]` 时渲染成 `int | None | None = None`。修复为仅在类型不含 `None` 时补 `| None`，
  加回归测试；`b359d5e9` 已推，run `48993270743` Linux/Windows 双绿。
- **M2 完成，spike 双绿（49002128424）**：
  - `codemode-monty` feature（默认关闭）接入 optional `monty` / `monty-types` / `num-bigint`；
    `MontyRuntime`/`MontyTool` 驱动 `RunProgress`、映射限额与异常分类、手写 JSON ↔ Monty 值桥。
  - `examples/monty_smoke.rs` 覆盖 value/print/script error/host rejection/timeout 且全部通过；
    `examples/baseline.rs` 作为体积基线。
  - `.github/workflows/codemode-monty-spike.yml` 仅 `workflow_dispatch`，Linux/Windows 装
    1.98 并用 `RUSTUP_TOOLCHAIN=1.98` 覆盖本仓固定的 1.94；结果写 step summary。
  - `cargo metadata` 重解引入了 Monty 的依赖树，`Cargo.lock` 新增约 60 个包；共享依赖
    （ICU 2.0→2.4 等）随新依赖上移，feature 关闭的主 build `48996571123` 与 release-warm
    `48996571238` 双绿。
  - 实测：Linux +94 s / +14.03 MB，Windows +219 s / +10.88 MB（release example 口径），
    细节与 `input_names` 绑定缺陷见 `monty-spike-2026-12-12.md`。
- **待办**：M3 会话服务 + 嵌套门；用户可见试点前单独拍板 toolchain（1.94 主线 + 1.98
  worker，或升主线）。

## 17. M3 执行状态（2026-12-13）

- **M3a+M3b 代码完成（未发版，内部 opt-in）**：提交 `498d1c83`（服务/目录/嵌套门/
  注册/注入）、`84b4e80c`（feature 编译修复）、`c2348150`（CI protoc）。
- **工具与服务**：`CodeModeTool`（输入 `{code}`）注册进 grok_build registry；
  `CodeModeHostHandle` 作为 tool resource；`session/codemode/service.rs` 用专用 OS
  线程跑 Monty，经 unbounded channel 把 HostCall 送回会话 LocalSet。服务侧 select
  同时处理取消通知与 30 s deadline，最多 50 次嵌套调用；输出按 32 KiB 截断。
- **目录**：`catalog.rs` 从 `FinalizedToolset` 取只读内建（Read/Search/ListDir/
  List/Lsp/MemorySearch/MemoryGet/WebSearch/WebFetch）与全部 MCP 工具；显式排除
  codemode/workflow/task/search_tool/use_tool/plan/scheduler/update_goal/feedback/
  monitor/media。`help()` 文本与 `ALL_TOOLS` 每次运行按目录渲染，后者作为输入值
  传给 Monty。
- **嵌套门**：`nested.rs` 复用 `run_pre_tool_use_gate`（config/client hooks 的
  deny/ask/rewrite）、plan-mode gate、permission request（合成
  `acp::ToolCallId` + PendingInteraction）、`dispatch_observed`、PostToolUse/
  PostToolUseFailure。嵌套调用不调 `send_tool_call_start`，不写会话历史，不产生
  普通 ACP tool row；拒绝/工具错误映射为脚本可见异常。
- **接线**：`[codemode] enabled = true` 或 `GROK_CODEMODE=1`（配置优先）且顶层会话时
  `agent_rebuild` 注入工具；`spawn.rs`
  注册 handle 并启动服务；模型切换重建后重注册；`xai-grok-pager-bin` 新增
  `codemode-monty` feature 转发，`cargo build -p xai-grok-pager-bin --features
  codemode-monty`（1.98）即可产出带能力的二进制。`ToolKind::CodeMode` 已接入
  taxonomy/capability/pager 文案。
- **测试**：catalog 选择/排除、`help()`/`ALL_TOOLS`、嵌套读文件且历史不变、
  PreToolUse deny、hook ask（yolo 下仍弹一次并放行）、hook rewrite（脚本读到
  改写后的路径）、permission reject（脚本可见且文件未改）、plan mode 拒绝
  （文件未改）、预取消；Monty help 与工具位置对齐。首跑 1.98
  `49068080696` 因 `service::spawn` 可见性（E0364/E0603）红，`6c791141`
  修复；重跑 `49069585383` 又因测试的 `str::as_str`（E0658）红，`8fe2e844`
  修复；`05f6e317` 改写两处门测试（catalog 只暴露只读内建+MCP，permission
  走 hook ask，plan 门用合成目录）。1.98 `49073271508` 与默认 build
  `49073255286` 双绿。
- **2026-12-15 默认构建**：工作区 toolchain 升到 1.98.0；`xai-grok-pager-bin`
  的 `default` / `default-bazel` / `release-dist` 均启用 `codemode-monty`，
  release 包不再需要单独 feature artifact；运行时仍由 `[codemode] enabled` /
  `GROK_CODEMODE=1` 决定。
- **待办**：M4 其余提示段与观测（`[codemode] enabled` 已随 v1.0.93 落地）；
  活体 opt-in 验收（读文件/MCP、取消）；成本账本补 codemode 次数/嵌套调用计数。
