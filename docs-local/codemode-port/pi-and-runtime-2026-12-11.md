# Code Mode：pi 设计与运行时选型（2026-12-11）

> 结论：把 pi 的 codemode 当作**行为契约**——单工具、工具作为 host functions、结构化结果、有界执行、
> 确定性 resume；运行时先做 **Monty（Rust Python，1.7.0）** 的只读/MCP 有界 spike。
> JS 运行时保留 psychoscript / rquickjs 作第二实现；不引入 V8，QuickJS 只作为受限绑定备选，
> 不做通用运行时。本文只做选型与 ABI 设计，不改代码、不跑构建。

**证据标记：** `[外部]` 上游文档或包元数据（2026-12-11 抓取）；`[文档]` 本仓既有文档/代码审查；
`[待测]` 需 CI 或运行时测量。上游版本的体积/启动数字是厂商声明，不是本仓实测。

## 0. 结论（先读）

1. **pi 是目前最完整的 codemode 产品化参考。** 单 `codemode` 工具、`tools.<name>()` host functions、
   `text()/image()/exit()/store()/load()` 脚本环境、`value + output + calls + error` 结果契约、
   `timeout_ms`/`max_output_tokens`/内存上限/中断预算、确定性 `start()`/`deliver()` 恢复。
   这些正好覆盖本仓 P3 契约缺的“返回结构、调用轨迹、确定性恢复、声明渲染”。`[外部]`
2. **不要照搬 pi 的 QuickJS-WASM + Worker/Durable Object 部署形态。** 那是 TypeScript 宿主为了
   隔离阻塞型 QuickJS 做的进程/对象边界；本仓是单一 Rust 二进制，先看解释器能否直接嵌入。`[外部][文档]`
3. **运行时候选从“单一 psychoscript”扩为多类：**

   | 候选 | 语言 | 嵌入形态 | 挂起/恢复 | 结论 |
   |---|---|---|---|---|
   | **Monty 1.7.0** | Python 子集 | Rust crate，纯 Rust | 快照 + host function 暂停/恢复 | **首选 spike** |
   | psychoscript 0.16.1 / Rust crate 0.7.0 | JS | npm 包 / Rust crate | 内建 suspend/resume + 字节快照 | JS 备选，等 Rust crate 对齐 |
   | rquickjs 0.15.0（QuickJS-NG） | JS | C 库 + Rust 绑定 | 无内建快照，需自建状态机 | 第二备选 |
   | RustPython 0.6.0 | Python | Rust crate | 无 code-mode 快照/限额 | 不首选 |
   | Boa 0.22.0 | JS | 纯 Rust | 无面向 code-mode 的挂起/限额 | 暂不选 |
   | V8 / deno_core | JS | 重依赖 / 独立 host | 需自建 | 不引入 |
   | QuickJS-WASM（pi 形态） | JS | wasm 引擎或 JS 宿主 | pi 的 start/deliver | 只作参考；需 wasmtime 或 Node/Bun sidecar |

4. **Monty 优先的理由是“和本仓形态同构”**：1.x、MIT、crates.io 一等公民、无 C 依赖、
   无 ambient authority、快照/内存/时长/递归/挂起次数上限都在解释器内；Python 也是模型最熟的
   脚本语言，类型桩还能用内置 `ty` 做类型检查。`[外部]`
5. **缓存约束不变**：`codemode` 的单工具声明 + 生成的工具桩必须逐字节稳定；嵌套调用必须走现有
   权限/hook/锁/取消，不能因为“在代码里”绕过。缓存命中下降视为回归。`[文档]`
6. **下一步不是全量接入**：先做 30s / 50 calls / 32KB 的只读/MCP spike；spike 是 disposable，
   不默认开启、不发布半成品。完整接入仍按 `codemode-port/README.md` §5 的 gate 评审，
   运行时门槛按本文 §5 重排。`[文档]`

## 1. pi codemode 的事实

**包形态。** `@earendil-works/pi-codemode`（pi 1.x；README 取自 commit `d57c2d2`，2026-12-11 抓取）。
模型写的 JavaScript 在 **编译成 WebAssembly 的 QuickJS VM** 里执行；VM 唯一的能力是调用注入的工具。
嵌套工具调用不进入 LLM 上下文，只有脚本输出和返回值进入。`[外部]`

**沙箱种类。** 同一套 API/脚本环境/结果格式，三种落点：`CodemodeSandbox`（Node/Bun，每次执行一个
worker thread）、`RemoteCodemodeSandbox`（Cloudflare Durable Object）、`InlineCodemodeSandbox`
（调用线程，阻塞可接受时）。`[外部]`

### 1.1 脚本环境

| 能力 | 行为 |
|---|---|
| `tools.<name>(args)` | 返回 Promise；参数/结果走 JSON 往返；工具抛错则 reject；非标识符字符归一为 `_`，同时保留 `tools["original-name"]` |
| `ALL_TOOLS` | `{ name, description }` 目录，`name` 是归一后的标识符 |
| `text(value)` | 追加 text item；非字符串 JSON.stringify |
| `image(urlOrItem)` | 追加 image item；接受 base64 `data:`、`image_url`、image block；拒绝远程 URL |
| `exit()` | 立即成功结束，保留 output 与 store 写入 |
| `store(key, value)` / `load(key)` | 同步读写 JSON；单值 ≤256 Ki 字符，总量 ≤1 Mi 字符；失败执行不落写入 |
| `globals` | host 注入的顶层函数；像工具但不记入 `result.calls`；`models.classify` 这类名字落到 frozen 对象 |
| `console.*` | 追加 text item，带 `console: true` |
| 其他 | 没有 timers、`fetch`、`process`、`require`、modules、`WebAssembly`；`eval`/`Function` 只在同一 VM 内产生更多代码 |

`[外部]`

### 1.2 源码格式与结果

- 首行可带 `// @options: {"max_output_tokens": 2000, "timeout_ms": 30000}`；解析后替换为空行，
  保持 stack trace 行号。空输入、未知字段、非首行 options 都会报 `CodemodeSourceError`。
  `parseCodemodeSource()` 与 `CODEMODE_SOURCE_GRAMMAR`（Lark，供 grammar-constrained 输入）可单独导入。
  `[外部]`
- `result` 形状：`value`（JSON-safe）、`output`（text/image，按产生顺序，失败也保留）、
  `calls`（每次工具调用 `status: ok|error|cancelled`；脚本返回时仍在跑的调用会被 abort 并记 cancelled）、
  `error.kind`（`script|timeout|aborted|sandbox`）、`storeWrites`（成功才报告）。
  `[外部]`
- 输出上限：16 Mi 字符/图片 base64、100,000 items；超过即 `RangeError`，即使脚本 catch 也算失败。
  这个上限是 host 侧保护，不是模型可见预算；本仓仍按 32KB 截断。`[外部][文档]`
- 失败语义：`execute()` 对脚本失败不 reject；错误进 `result.error`，带 `codemode.js:<line>` stack。
  `[外部]`

### 1.3 限额与隔离

- `timeoutMs` 硬截止；`memoryLimitBytes` 限制 VM 堆；`timeoutMs: Infinity` 可关闭截止。
- 一个永远等不到结果的 Promise（没有 pending 工具调用，VM 也没有 timer/IO）会立即失败，不悬挂。
- 每次 `execute()` 起一个 worker thread（含 VM 创建约 20ms），实例化新的 QuickJS VM；VM 只导入
  WASI shim（clock/random/stdout/stderr，worker 丢弃输出）和一个 host-call 入口。
- host 持有 deadline/abort signal；超时先置共享中断标志，再 `worker.terminate()`。中断标志是必要的：
  Bun 上 `terminate()` 停不住正在 wasm 里空转的线程。
- QuickJS 是解释器，没有 JIT；胶水代码和过滤结果够快，重计算比 V8 慢。`[外部]`

### 1.4 确定性与 durable resume

- `start(code, options)` 让 host 逐步应答调用；`onCall(call)` 拿到 VM 自己的 call id，host 用
  `run.deliver(resultNumber, now, call.id, { ok, value })` 回填。结果编号必须 1,2,3… 无缺口，
  VM 严格按编号顺序应用，无论传输顺序。
- `startedAt` 固定 `Date.now()` 起点；`seed` 固定 `Math.random()` 等随机源；时区固定 UTC；
  没有 `WeakRef`/`FinalizationRegistry`。
- 同一脚本、`startedAt`、`seed`、工具（含 `jsName`）、globals、store，并按同序回答同样的结果，
  在任意同 fingerprint 的 VM 上产生同样的调用、参数和输出。`onStarted(fingerprint)` 报告引擎版本、
  prelude hash、限额。`[外部]`
- 这套设计可以直接映射成“持久日志 + 重放”：host 只需把每次 `HostCall` 的结果落盘，重启后从
  `start()` 重放到同一 call id，不需要保存整个 VM。`[外部][建议]`

### 1.5 声明渲染

- `renderDeclarations({ tools, globals })` 把 JSON Schema 渲染成 TypeScript 声明：
  `declare const tools: { read(args: { path: string }): Promise<string>; ... }`。
  属性描述变 `//` 注释；类型表达不了的约束变 `// @integer @minimum 1 @default 20` 标签，
  超尺寸时先丢标签。本地 `$ref` 展开；递归/远程引用渲染为 `unknown`。
- schema 只塑形声明，不校验运行时值。`[外部]`

### 1.6 集成 caveat（对本仓最重要的一条）

- pi 文档明确：直接调用 `tool.execute()` 会跳过 agent 的 `beforeToolCall`/`afterToolCall`。
  要让嵌套调用也走 hooks，必须通过 `runToolCall()`。`[外部]`
- 这验证了本仓 P3 的约束：嵌套调用必须走 `prepare_tool_call`/权限/hook/锁/取消，不能走
  `call_raw` 快路径。`[文档]`

### 1.7 不照搬的部分

| pi 的东西 | 本仓处理 |
|---|---|
| QuickJS-WASM + worker thread | 参考隔离思路；Rust 侧优先用解释器自带的线程/池，不引入 wasm 引擎 |
| Cloudflare Durable Object 远端沙箱 | 不适用；本仓是本地 CLI |
| `store/load` 持久 KV | v1 不做；先做单次执行，持久 session 后评估 |
| 16 Mi 输出上限 | 不照搬；模型可见输出仍 32KB，host 侧可留更大缓冲 |
| `// @options` 首行 | v1 把限额放工具参数；首行 options 作为后续兼容项 |
| `eval`/`Function` | 不开放；只执行入口脚本 |

## 2. 与本仓 P3 契约的映射

| pi 机制 | 本仓 P3 契约 | 处理 |
|---|---|---|
| 单 `codemode` 工具 + 生成声明 | 工具作为 host functions，一个程序内多步调用 | 采纳；声明渲染器必须确定性 |
| `tools.<name>()` + JSON 往返 | `NestedToolService` → 现有 dispatch | 采纳；补名字归一与 `tools["original"]` |
| `text()/image()/console` | `value + output + toolCalls + logs + truncated` | 采纳结构；Python 用 `print` 捕获 + 返回值，减少 host 往返 |
| `result.calls` 状态 | 原有契约只有 `toolCalls` 轨迹 | 采纳 `ok/error/cancelled` 与 `argsBytes/resultBytes` |
| `error.kind` + stack | 原有契约只说“返回诊断” | 采纳四类错误 + 位置；诊断截断 |
| `timeoutMs/memoryLimitBytes` | 原有 `timeoutMs/maxToolCalls/maxOutputBytes` | 采纳；增加堆/递归/挂起次数上限 |
| `start()/deliver()` | 原有“支持 suspend/resume” | 采纳事件 ABI；v1 不做持久快照 |
| `renderDeclarations` | 原有“工具目录/声明”未定 | 采纳；Python type stubs / JS TS 声明二选一 |
| hooks caveat | 原有“每次 host 调用走权限/审批/取消” | 保留并加测试：嵌套调用不得绕过 hook |
| `store/load` | 未列 | v1 不做 |

## 3. 运行时候选对比

版本与日期取自 crates.io / GitHub release（2026-12-11）；日期是包更新时间或 release 时间。
`[外部]`

| 运行时 | 版本/日期 | 语言 | 嵌入 | 挂起/恢复 | 限额 | 体积/构建 | 判定 |
|---|---|---|---|---|---|---|---|
| **Monty** | 1.7.0 / 2026-11-24 | Python 3.x 子集 | `monty` crate；`monty-pool` 是父进程侧，需独立 `monty` worker 二进制 | host function 暂停、`resume`；快照可序列化到字节 | feed/turn 时长、递归、挂起次数、sleep；堆上限只在 worker 形态可执行 | 纯 Rust、无 C 依赖；PyPI 包约 4.5MB（上游）；Rust 增量与 Windows 构建待 CI | **首选 spike** |
| **psychoscript** | npm 0.16.1 / 2026-12-11；Rust crate 0.7.0 / 2026-12-10 | JavaScript | npm（Node/Bun/浏览器）或 Rust crate | 内建 suspend/resume、`toBytes/fromBytes`、build-pinned 快照 | 超时、`maxBytes`；内存/调用数需 host 侧 | Rust 实现；Rust crate 明显落后 npm；仍 0.x | JS 备选 |
| **rquickjs** | 0.15.0 / 2026-11-27 | JavaScript（ES2020） | Rust 绑定 QuickJS-NG | 无内建快照；需自建 host-call 状态机 | 中断 handler、内存限制需自建 | 需 C 工具链/bindgen；QuickJS 很小 | 第二备选 |
| **RustPython** | 0.6.0 / 2026-10-02 | Python | `rustpython-vm` | 未见 code-mode 快照/暂停 API | 需自建 | 纯 Rust，但完整 Python 体积大 | 不首选 |
| **Boa** | 0.22.0 / 2026-08-28 | JavaScript | `boa_engine` | 未见面向 code-mode 的快照/挂起 API | 需自建 | 纯 Rust；实验性，>90% ES 规范 | 暂不选 |
| **V8 / deno_core** | — | JavaScript | 重依赖/独立 host 进程 | Codex 用独立 host + V8 | V8 自带 isolate/sandbox | 构建/二进制成本最高 | 不引入 |
| **QuickJS-WASM（pi 形态）** | — | JavaScript | wasm 引擎或 JS 宿主 | pi 的 start/deliver | pi 已实现 | 需 wasmtime 或 Node/Bun sidecar | 只作参考 |

**说明：**

- **Monty 不是 CPython。** 它是从零写的字节码 VM，用 Ruff 的 parser；支持函数/闭包/生成器、
  `async`/`await`、`asyncio.gather`、类、`match`、`with`、dataclass、类型桩、host functions、
  快照和资源限额；不支持第三方包、metaclasses、`async with`/`async for`、exception groups、
  PEP 695 type alias。工具编排够用，完整 Python 语义不够。`[外部]`
- **Monty 的安全边界是语言级，不是 OS 级。** 没有 ambient authority；文件系统在单独 crate
  （`monty-fs`），默认不可达；快照反序列化只接受可信来源。`[外部]`
- **psychoscript 的 Rust crate 与 npm 版本号不同步**：npm 0.16.1，crates.io 0.7.0。
  若要在 Rust 二进制里直接嵌入，只能用 0.7.0 或 vendor；npm 侧的新能力和修复不能假定已在
  crate 里。`[外部]`
- **rquickjs 没有内建快照。** 可以靠“VM 保活 + host 调用暂停”实现单进程挂起，但跨进程/重启
  恢复要自己序列化；硬超时还要中断 handler 或 worker。`[外部]`
- **RustPython 是通用 Python 运行时**，不是 code-mode 沙箱；要自己裁 import/文件/网络、
  自己做限额和暂停。只有当 Monty 的语言子集卡住任务时才值得评估。`[外部]`
- **Boa 仍是实验性引擎**；README 自述 experimental，未见面向 code-mode 的暂停/限额接口。`[外部]`

### 3.1 为什么 Monty 排第一

1. **形态匹配**：纯 Rust crate，可进现有二进制；不引入 C 工具链、wasm 引擎或 Node sidecar。
2. **契约匹配**：host function 暂停/恢复、快照、`max_feed_duration`（≈ timeout）、
   `max_recursion_depth` 在解释器内；调用次数由 host 计数并用 `call.abort` 终止。
   堆上限在 in-process 形态需要 `monty-alloc` 作为进程全局分配器，本仓不替换全局分配器；
   正式版由 worker 的 `--max-memory` 执行。
3. **成熟度**：1.7.0，MIT；不是 0.x 追版本状态。
4. **错误率**：Python 是模型最熟的脚本语言；Monty 自带 `ty` 类型检查，可用工具桩在编译期
   抓参数类型错误（上游称带类型检查约 4.8ms，不带约 4.5μs；本仓待测）。
5. **与 workflow 隔离**：Rhai 仍只服务 workflow journal；Monty 只跑 code mode 的工具编排，
   不参与 journal hash，不执行 workflow 脚本。

### 3.2 什么情况下改选 JS

- 需要大量现成 JS 生态/库，或模型在 JS 上的工具编排质量明显更好；
- Monty 的 Python 子集挡住常见任务（例如复杂 `async with`、异常组、第三方库）；
- Monty 在 Windows 的体积/构建超预算，而 psychoscript 的 Rust crate 已追平 npm 能力；
- 需要浏览器/Node 侧复用同一套 codemode 脚本。

改选顺序：psychoscript Rust crate（若已对齐）→ rquickjs → 不做。不要同时上两套运行时。

## 4. 建议的 ABI：语言无关，运行时可换

```
model
  │  codemode(code)            // freeform 或 JSON {code}
  ▼
CodeRuntime (Monty / JS adapter)
  │  HostCall { id, tool, args }
  ▼
NestedToolService → prepare_tool_call → 权限/hook/锁/取消 → dispatch
  │  result JSON
  ▼
CodeRuntime.resume(call_id, result)
  │  ...
  ▼
CodeResult { value, output, toolCalls, logs, truncated, error? }
```

### 4.1 请求/事件/结果

```rust
pub struct CodeRequest {
    pub code: String,
    pub limits: CodeLimits,
    pub store: Option<serde_json::Value>, // v1 可为 None
}

pub struct CodeLimits {
    pub timeout_ms: u64,         // 30_000
    pub max_tool_calls: u32,     // 50
    pub max_output_bytes: usize, // 32 * 1024
    pub max_heap_bytes: usize,   // 可选
    pub max_recursion: u32,      // 可选
}

pub enum CodeEvent {
    HostCall { id: u32, tool: String, args: serde_json::Value },
    Log { text: String },
    Output { item: OutputItem },   // text/image；Python 可只走 Log+value
    Complete { value: Option<serde_json::Value> },
    Failed { error: CodeError },
}

pub struct CodeResult {
    pub value: Option<serde_json::Value>,
    pub output: Vec<OutputItem>,        // text/image；Python 可只走 logs+value
    pub tool_calls: Vec<ToolCallTrace>, // tool, args_bytes, result_bytes, status, duration
    pub logs: String,                   // 截断
    pub truncated: bool,
    pub error: Option<CodeError>,
}
```

`CodeRuntime` 只需四个动作：`start`、`resume`、`cancel`、可选的 `snapshot/restore`。
Monty 侧映射：`MontyRun::start` → `HostCall`；`call.resume(value)` → 下一个事件；
`RunProgress` 的 `ResolveFutures` 用于并行 host 调用。JS 侧映射：`start()/deliver()` 或
`program.run()/suspend()`。`[外部]`

### 4.2 嵌套调用

- 每个 `HostCall` 都进 `NestedToolService`，复用普通工具的审批、hook、超时、取消、结果媒体
  和 turn-stop；不提供 `call_raw` 后门。`[文档]`
- `args`/`result` 只走 JSON-safe 值；非 JSON（bytes、NaN、循环引用）在 host 侧转 base64 或报错。
- 工具名归一：`mcp__server__tool` 这类名字保留原始名，同时给 Python/JS 一个合法标识符；
  重名拒绝启动，不静默覆盖。
- 取消：外层 turn 取消 → `CodeRuntime.cancel()` → 取消所有 in-flight host 调用 → 释放锁；
  解释器若不能立即停，走 worker/进程 kill 兜底。

### 4.3 声明渲染与缓存

- 输入是稳定的工具清单（name、description、JSON Schema）；输出是 Python type stubs 或 TS 声明。
- 工具桩按 host 侧语义生成 `def` 或 `async def`；并行调用用 `asyncio.gather`，串行调用不强制 `await`。
- 排序固定（按 name），不带时间戳/服务器状态/随机 id；渲染器版本号进 digest。
- 一行式签名 + 短描述；完整文档放 `ALL_TOOLS`/`help()`，避免每次请求都带全量长描述。
  pi 1.0 把 codemode prompt 瘦身约 40%，方向一致。`[文档][外部]`
- 声明变化只应来自工具集合变化；每回合重排/动态状态视为缓存回归。
- 目标：同一会话内 `codemode` 工具描述字节稳定；cache hit 下降 ≤2%，否则回退。

示例（Python/Monty）：模型看到生成的 stub，而不是每个工具一份 JSON schema：

```python
# stub: async def search_code(query: str, limit: int = 20) -> list[dict]: ...
hits = await search_code("CodeRuntime", limit=50)
rs = [h for h in hits if h["path"].endswith(".rs")]
print(f"{len(rs)} rust hits")
return rs[:5]
```

### 4.4 限额映射

| 本仓 | Monty | 备注 |
|---|---|---|
| `timeout_ms` | `max_feed_duration` / `request_timeout` | 墙钟；CPU 模式仅 Linux |
| `max_tool_calls` | host 计数 + `call.abort` | 不用 `max_suspensions` 做 1:1 映射：它也计 host function/OS/name/future 等内部挂起 |
| `max_heap_bytes` | worker `--max-memory` | in-process 需 `monty-alloc` 全局分配器，本仓不采用；spike 留 `None` |
| `max_recursion` | `max_recursion_depth` | 默认 1000，不可关闭 |
| `max_output_bytes` | host 侧截断 | `PrintWriter` 收集后截断 |
| 总 sleep | `max_total_sleep` | 防止脚本靠 sleep 拖时间 |

### 4.5 快照与重放

- v1 不做持久快照；先把 `HostCall`/`resume` 事件跑通。
- 需要跨重启恢复时，记录 `(call_id, tool, args, result)` 到会话日志，重放时按同一顺序
  `deliver`；这比保存整个 VM 更可控。pi 的 `start()` 已证明这套语义可行。`[外部]`
- 若用 Monty 快照：只接受本进程/本版本产生的快照；反序列化前校验来源与完整性，
  不加载模型或外部输入给的快照。`[外部]`

### 4.6 传输形态（2026-12-12 修订）

- v1 用 function tool `{ "code": "..." }`：Responses/Chat/Messages 三条 wire 都支持，先把权限、
  限额、结果与缓存跑通。
- Responses 的 custom/freeform tool 需要新分支：当前 `OutputItem::CustomToolCall` 走后端 X search
  映射；freeform 还要改工具声明、流式输入组装和回放配对。Chat/Messages 没有 custom tool 形态。
- 因此 freeform 放 M5，仅 Responses；JSON `{code}` 是默认形态与 fallback。

## 5. Spike 计划

**S0 — ABI + fixture（0.5–1 人日）**

- 定义 `CodeRequest/CodeEvent/CodeResult`、错误类型、限额结构。
- 用 fake runtime 跑通“host call → resume → complete”和取消；不引入依赖。
- 验收：单测覆盖成功、脚本错误、超时、取消、未 await 调用、输出截断。

**S1 — Monty 只读/MCP spike（2–3 人日 + CI 测量）**

- 只暴露只读工具 + MCP 工具；terminal 继续走现有工具。
- 30s / 50 calls / 32KB；堆/递归按 Monty 默认或更小。
- 嵌套调用走现有权限/hook；验证拒绝、审批、取消。
- 在 CI（或用户授权的唯一一轮构建）测：Windows release 时间、二进制增量、依赖树。
- 验收：calls/turn 降 ≥15%（或证明模型不配合）；工具成功率不降；cache hit 下降 ≤2%；
  二进制增量 ≤15MB、Windows release <55 分钟；错误率 <5%。

**S2 — 声明渲染与结果归一（1–2 人日）**

- JSON Schema → Python stubs；固定排序；digest；超尺寸裁剪。
- `toolCalls` 轨迹、日志截断、错误分类；`/stats` 或统一日志加 `shell.codemode.*` 事件。
- 验收：声明字节稳定；同会话 cache hit 不降；诊断能定位到脚本行。

**S3 — 决策 gate**

- Monty 通过 → 进入完整链路评估（freeform/JSON fallback、历史回放、provider 兼容、
  默认开关策略）。
- Monty 不通过 → 用同一 ABI 换 psychoscript Rust crate 或 rquickjs，只做一次对比 spike；
  不并行维护两套。
- 任一项超红线：停止，不进入默认开启。

## 6. 对既有决策的修订

- **2026-11-28 的“等到 2027-02-15”以 psychoscript 0.4 为前提。** 现在 npm 已到 0.16.1、
  Rust crate 到 0.7.0，Monty 到 1.7.0；继续把 gate 绑在单一 psychoscript 上会漏掉更匹配的
  Rust Python 路线。本文把 gate 改为“先 spike 选运行时，再按完整链路 gate”。
- **“不做猴版”仍然成立。** S1 是 disposable spike，不默认开启、不发布；它只验证
  ABI、权限、限额和体积，不作为最终形态。
- **workflow 的 D1 不变。** Rhai 继续只服务 workflow journal；code mode 运行时只做工具编排，
  不参与 journal hash、不执行 workflow 脚本、不被 workflow 调用。
- **P3 仍是 P3。** 先 reminder，再 code mode 有界原型；不因为选型文档就默认开启。
- **2027-02-15 仍是完整接入评审点**，但若 S1/S2 提前通过，可以提前进入 G3–G6；
  不通过则顺延，不启动代码。

## 7. 风险与待拍板

**风险：**

- Monty 的 Python 子集缺 `async with`/异常组/第三方库；工具编排够用，复杂脚本可能不够。
- Monty 是语言级沙箱；解释器漏洞或 host function 参数校验不严会放大权限。host function 必须
  像对待不可信输入一样校验参数。
- 快照反序列化是信任边界；v1 不做持久快照可以规避。
- 单工具声明 + 生成桩可能变大；声明渲染不稳定会打断前缀缓存。
- 模型写 Python/JS 的错误率未知；弱模型可能把 code mode 变成更多重试。
- Windows 构建/体积是硬约束；上游体积数字不能代替本仓 CI 测量。
- **MSRV 冲突（2026-12-12 发现）**：Monty 1.7.0 声明 `rust-version = 1.98`，本仓
  `rust-toolchain.toml` 与 CI 固定 `1.94.0`。M2 用独立 job 装 1.98 并以
  `RUSTUP_TOOLCHAIN=1.98` 覆盖固定工具链（`codemode-monty-spike.yml`，仅手动
  dispatch）；实测 Linux +94 s / +14.03 MB、Windows +219 s / +10.88 MB，五个 smoke
  场景双绿。主线仍为 1.94；完整接入前需单独拍板升 toolchain 或把运行时放进 1.98
  构建的 worker。
- 嵌套调用绕过 hook 是最高危回归；必须有 fixture 覆盖。

**待拍板：**

1. **首选语言**：Python（Monty）还是 JS（psychoscript/QuickJS）？建议 Python 先 spike，
   JS 仅在 Python 子集或体积不达标时启用。
2. **隔离级别**：S1 用 in-process `MontyRun` 验证 ABI；正式版用 worker 子进程做硬超时/崩溃隔离。
   剩余待定：worker 是独立 `monty` 二进制，还是本仓新增子命令；`monty-pool` 需要前者配合。
3. **限额**：30s / 50 calls / 32KB 是否照旧？堆上限给多少（如 64MB）？
4. **持久化**：v1 是否完全不做 `store/load` 与快照？建议不做。
5. **工具范围**：第一批只读 + MCP；terminal/edit/write 放到完整接入阶段？
6. **投入**：S0–S3 约 5–8 人日（不含 CI 等待）；完整接入仍按 `codemode-port/README.md`
   §6.4 的 30–42 人日量级，需在 spike 后重估。

## 8. 参考

- pi codemode README（commit `d57c2d2`，2026-12-11 抓取）：
  <https://github.com/earendil-works/pi/blob/d57c2d2/packages/codemode/README.md>
- pi 1.0 codemode 说明与本仓旧调研：`docs-local/workflow-pi-port/README.md`、
  `docs-local/workflow-pi-port/deferred-tool-exposure.md`
- Monty：<https://github.com/pydantic/monty>；Rust quickstart：
  <https://pydantic.dev/docs/monty/quickstart/rust/>；快照：
  <https://pydantic.dev/docs/monty/concepts/snapshots/>；限额：
  <https://pydantic.dev/docs/monty/concepts/resource-limits/>；安全：
  <https://pydantic.dev/docs/monty/concepts/security/>
- psychoscript：<https://github.com/anomalyco/psychoscript>；CHANGELOG 与 npm 0.16.1 /
  crates.io 0.7.0（2026-12-11 抓取）
- rquickjs：<https://github.com/DelSkayn/rquickjs>（0.15.0）
- Boa：<https://github.com/boa-dev/boa>（0.22.0）
- RustPython：<https://github.com/RustPython/RustPython>（rustpython-vm 0.6.0）
- 本仓既有设计：`docs-local/codemode-port/README.md` §6；`docs-local/harness-efficiency-special-2026-12/README.md` §12；
  `docs-local/token-economy-port/README.md` 的 Codex code-mode 运行时记录；`docs-local/workflow-pi-port/README.md` D1。
