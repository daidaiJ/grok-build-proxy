# oppi 与 pi-rich 吸收评估：harness work 体验（2027-01-01）

**状态：** P1 五项随 v1.0.109（`23508dc5`）发版并三处部署（2027-01-01，待活体验收）；P2-2/P2-3 按「不购买 xAI 订阅」约束放弃（见 AGENTS.md 订阅约束）；P2-1/P2-4 待拍板。
**来源：**
- `huggingface/oppi` `@huggingface/oppi` 0.1.0，commit `7524422`（2026-12-28），单文件扩展 `extension/oppi.ts`。
- `oilbeater/pi-rich` 0.2.0，commit `1f2502e`（2027-01-01），扩展 `extensions/oppi`、`extensions/grok`、`extensions/pi-docs` 等。
- fork 侧：本仓 `main`（v1.0.108 基线）；全部锚点为只读代码核对，未运行本机构建/测试（遵循 LOCAL 构建禁令）。

## 1. 结论（先读）

值得吸收的是 **工具结果的"信息密度与可恢复性"** 和 **跨 harness 参数容错**；fork 的底座（后台任务/auto-bg、截断落盘、backend search、billing、cache 前缀纪律）已经比两个项目厚，不搬它们的架构和系统提示。

| 候选 | 优先级 | 来源与证据 | fork 现状 |
|---|---|---|---|
| 编辑结果回显改动行（≤3k 字符） | P1 | oppi / pi-rich；榜单轨迹 bare success 导致重读 15–27% → 返回 diff 后 9–12% | 只回 `The file … has been updated successfully.` |
| bash 输出整形：`\r` 进度条折叠、1/3 头 + 2/3 尾按行切、省略行号范围与续读提示、截断时存快照 | P1 | oppi / pi-rich；长输出里最后错误在尾部占 66%、首部 33% | 50/50 按字符硬切、无行号、保留 `\r` |
| `read_file` 图像结果带路径 | P1 | oppi；多图时模型猜文件名 | 文本块只有 `[Image content of type: image/png …]` |
| 参数别名补齐 + 缺参错误列出全部参数 | P1 | oppi / pi-rich；跨 harness 模型（qwen-code/Claude/Codex 命名）静默失败 | 仅 `read_file` 路径与工具名别名；缺参只由 serde 报第一个字段 |
| bash 结果注释：超时可行建议 + `[took X]` 慢命令提示 | P1 | oppi / pi-rich | 只有 `exit: killed (timeout)`，完成后无耗时 |
| 多编辑一次调用（`edits[]`） | P2 | oppi（榜单：pi 与 openclaw 约 1.6 edits/call）；pi-rich 沿用 Pi 的 `edits[]` | 默认 `search_replace` 单 old/new；hashline 编辑有 `edits: Vec<…>` 但非默认工具集 |
| `service_tier=priority`（2x 成本）开关 + 状态显示 + 额度告警 | 放弃 | pi-rich `/grok tier`；fork 无任何 `service_tier` 配置入口 | 依赖 xAI 订阅/付费能力；按 AGENTS.md 订阅约束不再考虑 |
| xAI hosted `code_interpreter` 开关 | 放弃 | pi-rich `/grok code_interpreter`；fork 已能解析并回放 backend `CodeInterpreter` 事件 | 依赖 xAI 订阅/付费能力；按 AGENTS.md 订阅约束不再考虑 |
| 提示词加"优先用任务与文件给出的事实" | P2 | oppi prompt（并因此不注日期；fork 注日期，保留） | 模板无此句 |
| pi-docs 的按需文档注入模式 | 模式参考（暂不施工） | pi-rich；前缀不变、命中前不注入、持久化会话条目、压缩清除 | fork 当前无大块常驻可选文档可裁 |
| 超时只停前台、保留 `&` 后台作业（POSIX） | 暂不做 | oppi / pi-rich；服务类任务失败案例 | fork `current` 契约下前台到点转后台而非杀死；仅旧契约/显式 background+timeout/关闭 auto-bg 时 killpg |

## 2. 两个项目是什么

- **oppi**：Pi 1.2.0 加一个扩展，替换 Pi 的工具与系统提示。所有改动对应 Harness Leaderboard 轨迹里的具体发现：后台进程存活、默认超时、头尾截断、`\r` 进度条、图像文件名、编辑 diff、多编辑、参数别名、提示词瘦身与事实优先级。模型、压缩、reasoning replay、会话与 JSON 输出仍用 Pi 的。
- **pi-rich**：社区多扩展 Pi 包。与本仓相关的三块：
  1. `extensions/oppi`：把 oppi 的工具改进做成"交互安全"移植（保留 TUI 流式更新、不替换系统提示），并加 `structuredContent` 与 `[took X]` 耗时提示。
  2. `extensions/grok`：xAI 原生 server tools（`web_search`/`x_search`/`image_generation`/`code_interpreter`）注入与本地 `web_search` 自动压制、`service_tier` 切换、xAI 计费额度、生成图像落盘与最多 2 张回放。
  3. `extensions/pi-docs`：系统提示里的 Pi `<docs>` 段在无关对话中剥离；首次出现 Pi 话题时把 `<docs>` 注入**第一条匹配的用户消息**，并把匹配结果写入会话条目，压缩后清除；提示前缀全程不变。

## 3. 对照矩阵

| 设计 | oppi / pi-rich 做法 | fork 现状 | 判定 |
|---|---|---|---|
| 默认超时 | 300s（环境变量可调），错误文案说明如何加时/转后台 | 前台默认 120s，上限 300s；auto-bg 可选；`block_until_ms` 契约前台到点转后台（`grok_build/bash/mod.rs:126-155, 1810-1835`） | 机制已有且更强；只借**超时后的说明文案** |
| 后台进程存活 | 输出写文件不走管道；超时 SIGINT 进程组后仅 SIGKILL 未忽略 SIGINT 的前台成员（`oppi.ts:203-209`；pi-rich 同） | `current` 契约前台不杀；显式后台有独立 task 生命周期；旧契约/显式 timeout 才 killpg（SIGTERM→1s→SIGKILL），提示已写明 `setsid`/`nohup` 可存活 | 暂不改语义；待活体失败证据 |
| 输出截断 | 1/3 头 + 2/3 尾、按行边界、marker 带省略行号与全文路径 + `grep -n`/`sed -n` 提示（`oppi.ts:127-150`） | 50/50 按字符切（`computer/local/terminal.rs:389-413`），marker `... (output truncated) ...`，footer `[truncated: showing first/last … - full output at: …]`（`bash/mod.rs:362-369`），全文路径已有 | **P1 吸收**：比例、按行、行号范围、续读提示 |
| `\r` 进度条 | 每行取最后一个 `\r` 后的文本，CRLF 归一（`oppi.ts:111-122`） | 无处理（`strip_str` 的 vte 解析会丢弃 `\r`，进度帧被直接拼接，`types/output.rs:418-421`） | **P1 吸收** |
| 截断全文快照 | 截断时复制 `.full.log`，避免后台任务继续 append 导致"全文"漂移（`oppi.ts:361-364`） | 全文路径指向任务日志本身，后台子进程可能继续写；有输出文件上限 | **P1 顺带**（低成本，见 P1-2） |
| 图像读取 | 文本为 `Image /app/chart.png [image/png]`（`oppi.ts:396-405`） | 文本为 `[Image content of type: … is included inline in this tool result]`（`types/output.rs:675-681`），`ImageContent` 无路径字段 | **P1 吸收** |
| 编辑结果 | 返回变更行 `- old/+ new`，上限 3000 字符，超出提示重读（`oppi.ts:428-436`；pi-rich 同） | 只回成功句（`search_replace/mod.rs:763-781`）；`SearchReplaceEditsApplied.edits` 已带新旧串/行号，只服务 UI（`types/output.rs:269-300`） | **P1 吸收**（复用已有 details） |
| 写入结果 | `Wrote <path> (N lines, M bytes).` | `Wrote file successfully to <path>.`（`opencode/write/mod.rs:188-193`） | P1 顺带（仅 write 工具存在时） |
| 参数别名 | 路径/偏移/limit/编辑 old-new/write content/bash cmd+timeout 秒别名（`oppi.ts:74-105, 343-350, 417-420, 442-446`） | `read_file` 路径 4 个别名（`grok_build/read_file/mod.rs:136-143`）+ 工具名别名 `run_command` 等（`registry/types.rs:1442+`）；其余输入无别名 | **P1 吸收**（对齐 `tool-call-accuracy-2026-12.md` 末尾「暂缓候选」节） |
| 缺参报错 | 列出缺失、未知与全部期望参数（`oppi.ts:88-101`；pi-rich 同） | serde 反序列化错误只报第一个缺失字段（`registry/types.rs:1790-1806`） | **P1 吸收** |
| 慢命令/超时反馈 | 超时说明"可加时/转后台"并提醒后台作业可能已停；成功且 ≥30s 加 `[took X]` | 无耗时；超时只 `exit: killed (timeout)`（`bash/mod.rs:386-427`） | **P1 吸收** |
| 多编辑 `edits[]` | oppi 一次调用多处替换、schema 短、提示"每文件一次调用"；pi-rich 沿用 Pi 的 `edits[]` 并回显 diff | 单 old/new；hashline 编辑工具集支持 `edits: Vec<HashlineOp>`（`grok_build_hashline/edit/types.rs:16`） | P2（改默认工具 schema，需拍板） |
| 系统提示 | 四工具专用短提示（≈820 token），无日期注入，声明"优先任务事实" | 模板按工具类别门控（`templates/prompt.md`），日期在用户消息前缀（`shell/src/session/user_message.rs:55`，来源 `acp_session_impl/prompt_build.rs:646-658`） | 只借**一句事实优先级**；整体替换不做 |
| hosted xAI tools | 注入 `web_search/x_search/image_generation/code_interpreter` 并在原生搜索开启时压制本地 `web_search`；流事件提取 server tool call 从历史剥离；生成图锚定消息并回放最近 2 张 | 已有 backend `WebSearch`/`XSearch` 与本地 `web_search` 自动过滤（`agent/builder.rs:1335-1352`、`context_snapshot.rs:76-82`）；`HostedTool` 只有两类；backend `CodeInterpreter` 解析/回放已有（`sampling-types/conversation.rs:333-391`） | search 已对齐；code_interpreter 可作 P2；hosted image 不做（本地 Imagine 已有） |
| `service_tier` | `/grok tier default` / `priority`（2x）+ footer 徽标 + 额度提示 | 响应请求固定 `service_tier: None`（`conversation/responses.rs:150`）；无配置键 | P2（成本翻倍，需用户显式开关） |
| 用量额度 | 调 `cli-chat-proxy.grok.com/v1/billing`、`/v1/settings`（`extensions/grok/usage.ts:3-5`） | `extensions/billing.rs` 已接同类账单字段（`creditUsagePercent`/`prepaidBalance`）与 `/usage` | 已有，不搬 |
| 按需文档注入 | 剥离未命中的 `<docs>`；命中后注入第一条匹配用户消息；`appendEntry` 持久化；压缩清除；前缀不变 | 当前无同类大块常驻文档；skills 已是按需加载/公告 | 模式保留，暂不施工（§7） |
| 生成图回放 | 保存图片 + 会话条目 + 重建 `image_generation_call` 输入（最近 2 张，锚定 assistant message id） | 本地 `image_gen`/`image_edit` 落盘并返回路径，模型按路径继续编辑 | 不搬 |
| 流式工具更新 | oppi 关闭（榜单沙箱 64MiB 限制）；pi-rich 移植时恢复节流（150ms、尾 16KiB） | fork 按 ~100ms tick 推送、单帧上限 16KiB（`bash/mod.rs:70-84`） | 保留 fork 现有行为 |

## 4. P1 规格（小步、可独立验收）

### P1-1 编辑结果回显改动行

**现状**

- `SearchReplaceTool` 成功时 `tool_output_for_prompt` 只有成功句（`search_replace/mod.rs:752-781`），模型看不到改了什么，典型反应是再 `read_file` 一遍；concise 版本同理。
- 变更明细已经在 `SearchReplaceEditsApplied.edits.details`（old/new 字符串、前后行号、上下文，`types/output.rs:269-300`，由 `helpers.rs:112` 的 `build_edit_details` 生成），随结果进入 details/JSON，但默认 prompt 文案没有渲染它。
- oppi 与 pi-rich 都把 diff 放回工具结果，pi-rich 注明"result shows the changed lines"并写入工具描述；同时把 snippet 限制在 3000 字符，截断时提示重读。

**做法**

1. 在 `search_replace/mod.rs` 生成成功后，用已有 details 渲染带行号的 `-`/`+` 片段（`line_diff` 与 `SearchReplaceEditDetail` 足够），追加到 `tool_output_for_prompt`；`tool_output_for_prompt_concise` 保持简洁（或只加一行统计，按已有 concise 约定）。
2. 片段上限 `EDIT_SNIPPET_CHARS = 3000`；超出追加 `[... diff cut; read the file to see the rest]`。
3. `write` 工具（`opencode/write/mod.rs:188-193`）顺带报告行数与字节数：`Wrote <path> (N lines, M bytes).`。
4. 工具描述补一句结果会显示改动行，引导模型避免立即重读。

**注意**

- 新建文件（空 old_string）不走 diff 片段，保持创建成功句即可。
- 多行替换、`replace_all` 时统计替换次数并截断片段。
- 输出会进入对话历史，单次上限必须硬编码；否则大编辑会把 token 预算吃回去。

**验收**

- 单处替换：结果含变更行与行号、原成功句语义保留；`replace_all` 统计次数；无匹配/多匹配错误文案不变。
- 超过 3000 字符时出现截断提示；concise 输出变化符合预期；现有 output 单测更新。
- 活体验收观察：连续编辑后是否减少紧邻的 `read_file` 重读（可从会话历史统计）。

### P1-2 bash 输出整形与截断续读

**现状**

- `computer/local/terminal.rs:389-413` 的 `maybe_truncate` 用 `output_byte_limit / 2` 前后各半、按字符位置硬切，可能切在行中间；`ring_output` 用固定 marker（`525-531`）。
- bash 结果在 `bash/mod.rs:362-427` 拼 `exit: …` / 截断 footer；`types/output.rs:418-421` 只做 ANSI 剥离与软换行，`\r` 留在正文。
- 读取工具的截断 marker 已带行号范围与续读 offset（`grok_build/read_file/mod.rs:200-222`），可作为文案风格基准。

**做法**

1. **`\r` 折叠**：在 `make_output_for_prompt`（或截断之前的统一整形点）先把 CRLF 归一为 `\n`，每行取最后一个 `\r` 之后且非空的片段；纯空行保留。函数写为纯函数便于单测。
2. **截断比例与边界**：保留 1/3 头 + 2/3 尾（尾部承载最后错误的概率更高），两端都向最近的换行边界回退；单行超长时允许行内切。`maybe_truncate` 的流式实现需要同步改：front buffer 大小按 1/3 预算、tail 按 2/3 预算，避免只在收尾重排而破坏流式 delta 语义。
3. **marker**：中间 marker 带 `omitted chars` 与省略行号范围（`lines A-B of N`）；footer 保留全文路径，并给续读提示。提示优先用工具名（`read_file` 的 offset/limit，或 `grep` 工具）；**不要硬编码 `sed -n`/`grep -n`**——fork 的 bash 描述在无 Unix 工具环境会明确禁用这些命令（`bash/mod.rs:1815`）。有 `has_unix_utilities` 时可以带一句 shell 建议。
4. **快照**：当结果确实被截断时，把当前全文复制为与任务日志并列的只读快照（如 `<name>.full.log`），footer 指向快照；避免后台子进程继续追加导致模型读到的"全文"与结果不一致（oppi `oppi.ts:361-364` 用 `copyFileSync` 快照，pi-rich 用同步整文件写入折叠后的快照）。
5. **注释**：超时结果追加可行动说明（"命令已停止；需要更久可加大 timeout 或转后台；它启动的后台作业在 Windows 上已一并停止，在 POSIX 上可能已停止"）；非超时且耗时 ≥30s 追加 `[took X]`。耗时可由 terminal 结果补一个 `duration` 字段（后台任务详情已有 `duration_secs`，`types/output.rs:773`，复用同一来源）。

**注意（Windows）**

- 保持现有 Windows 分支（Job Object / `taskkill`）不动；`\r` 折叠与截断是平台无关的纯文本变换。
- 快照文件命名/路径遵循会话目录约定与现有清理策略；不要新增清理遗漏。
- 修改 `maybe_truncate` 会触达 `terminal_snapshot_tests.rs` 对 `FRONT_BACK_TRUNCATION_MARKER` 的断言，需同步更新。

**验收**

- 单测：200 帧 `\r` 进度条只剩最终状态；CRLF 归一；中文/多字节在行边界与行内切都不产生非法 UTF-8。
- 长输出（头尾各有错误标记）截断后两边都在、行号范围正确、全文路径可 `read_file` 取回；50/50 改 1/3–2/3 的比例断言。
- 后台命令持续追加输出时，截断结果指向的快照不漂移。
- 超时/慢命令注释只在对应条件出现；`isError`/`exit_code`/结构化字段不回归。

### P1-3 `read_file` 图像结果带路径

**现状**

- 图像走 `ReadFileOutput::ImageContent`，prompt 文本无路径（`types/output.rs:675-681`）；`ImageContent` 没有 path 字段（`uri` 为空，`types/output.rs:218-230`）。
- oppi 把 `Read image file [image/png]` 改为 `Image <path> [image/png]`，解决多图场景模型对不上文件名的问题。

**做法**

- 在图像读取成功路径（`read_file/mod.rs:525-546` 调 `image_read_output`）把展示路径带进 `ReadFileOutput::ImageContent`（复用一个仅用于 prompt 的字段或填充 `uri`，需确认协议边界对 `uri` 的解释），文本块输出 `Image <model-visible path> [<mime>]`。
- 路径用模型可见的相对/工作区路径，沿用现有 `display_cwd` 映射，避免泄漏内部 worktree 路径。

**验收**

- 单带图与多图连续读取时文本均含对应文件名；SVG/超限回退路径文案不变；协议层图像内容结构不回归。

### P1-4 参数别名补齐与缺参全量提示

**现状**

- 已有：`read_file` 的 `target_file` 接受 `file_path`/`filePath`/`path`（`read_file/mod.rs:136-143`）；工具名别名 `run_command`/`run_terminal_cmd`（`registry/types.rs:1442+`）；未知工具大小写/拼写建议；非法 JSON 归因。这条正是 `docs-local/tool-call-accuracy-2026-12.md` 末尾「暂缓候选」节列出的待办（`search_replace` 的 `path` 等）。
- 未覆盖（按当前输入结构核对）：
  - `search_replace`（`search_replace/mod.rs:70-89`）：`file_path` 的 `path`/`filePath` 别名、`old_string/new_string` 的 `oldString/newString/old_str/new_str/old/new`、以及 `edits[]` 形态（若做 P2）。
  - `write`（`opencode/write/mod.rs:29-35`）：`file_path` 的 `path`/`filePath`/`filename`/`file`/`absolute_path`，`content` 的 `contents`/`text`/`data`。
  - `read_file`：`offset` 的 `start_line`/`line`，`limit` 的 `lines`/`max_lines`。
  - `run_terminal_command`（`grok_build/bash/mod.rs:225-277`）：`command` 的 `cmd`/`script`，`timeout` 的 `timeout_seconds`/`timeoutSeconds`/`timeout_sec`（注意单位是**秒→毫秒换算**，fork schema 为毫秒，不要原值直传）；数字字符串已有 lenient 反序列化。
- 缺参：经 `serde_json` 反序列化，错误只含第一个缺失字段（`registry/types.rs:1790-1850`）。

**做法**

1. 别名走各输入结构体的 serde `alias`（与 `read_file` 同款）或 registry 解析前归一化；canonical 字段优先，别名不写进 schema、不改变序列化名。
2. 缺参错误在反序列化失败且属于 `missing field` 时，用该工具的参数 schema/字段清单补一段：缺失字段、未知字段、全部期望参数及必填/可选标注（对齐 oppi `requireArgs` 文案）。保留现有多问题分类与非法 JSON 的优先路径。
3. 明确不做值猜测/模糊字段匹配；只在缺字段时给出清单。

**验收**

- 别名表逐项单测：canonical 优先、别名不覆盖 canonical、别名不出现在 schema 与回放参数中。
- 缺参报错含缺失字段、未知字段、全部参数及 required/optional；非法 JSON 仍走专门归因；未知工具仍走 `Tool not found` + 建议。
- `timeoutSeconds: 10` 落到 `timeout: 10000`；`timeout_seconds` 字符串数字同样处理。

### P1-5 超时与慢命令反馈（与 P1-2 同批，不单开）

见 P1-2 第 5 条。验收：超时文案含"可加时/转后台"与后台作业可能停止的提醒，Windows/POSIX 措辞分开；`[took X]` 仅在成功且 ≥30s 时出现，格式化复用现有 `format_bytes` 风格。

### P1 实现落点（2027-01-01）

- **P1-1：** `grok_build/search_replace/{helpers,mod}.rs` 渲染带行号 `-`/`+` 片段（`EDIT_SNIPPET_CHARS=3000`，超限提示重读；`replace_all` 报次数），描述加引导句；`opencode/write/mod.rs` 成功句附 `(N lines, M bytes)`。concise 变体保持简洁不变。
- **P1-2：** `types/output.rs` `make_output_for_prompt` 折叠 `\r` 进度与 CRLF；`computer/local/terminal.rs` 1/3 头 + 2/3 尾、按行边界回退、行号范围 marker、尾部预算触发保持总量不超限；`bash/mod.rs` 截断时复制 `<call>.full.log` 快照并把 footer 指向快照（复制失败回落任务日志），footer 追加由 `TemplateRenderer` 解析的 Read/Search 续读提示（无 Unix 工具不出现 `sed -n`/`grep -n`）。
- **P1-3：** `types/output.rs` `ImageContent.path`（`Option<String>`，serde 省略 None）；`grok_build/read_file` 用 `display_path`、opencode read 用输入路径；prompt 文本 `Image <path> [<mime>]`，无路径保留旧文案。
- **P1-4：** `util/input_aliases.rs` + 各输入自定义 `Deserialize`：`search_replace`/`write`/`read_file`（offset/limit 别名）/`BashToolInput`（`cmd`/`script`、秒别名换算毫秒）；`registry/types.rs` `missing field` 错误追加缺失/未知/全部参数（required/optional），别名键不误报。
- **P1-5：** `bash/mod.rs` 前台耗时 `Instant`，超时结果追加可行动说明（动态参数名、是否可转后台、平台后台作业提醒）；成功且 ≥30s 追加 `[took X]`；均为纯函数与单测覆盖。

## 5. P2 候选（需拍板）

### P2-1 多编辑一次调用（`edits[]`）

- **依据：** oppi 的 edit schema 是 `edits: [{oldText, newText}]`，结果一次返回所有变更行，描述里写明"Put all changes to one file in a single call"；oppi README 引用榜单数据 pi/openclaw 约 1.6 edits/call，多编辑能省调用。pi-rich 沿用 Pi 的 `edits[]` 并补上 diff 回显。fork 默认工具集只有单 old/new（`agent/config.rs:253-293`），hashline 方案另有 `edits: Vec<HashlineOp>`（`grok_build_hashline/edit/types.rs:16`）。
- **做法备选：**
  - A（推荐）：`SearchReplaceInput` 增加可选 `edits: Vec<{old_string,new_string}>`，与 `old_string/new_string` 互斥校验；所有 edit 对**原始内容**匹配、非重叠校验（对齐 Pi 语义），再一次性写盘；结果 diff 覆盖全部 edit；read-before-edit 账本按一次编辑记账；描述里加"同一文件的改动放在一次调用"。
  - B：保持 schema 不加字段，只加别名把多 edit 形态折叠成单次调用（需要协议层多次执行，复杂度更高，不做）。
- **风险/注意：** 改默认工具 schema 会一次性更新所有提示缓存与 schema 快照测试；`replace_all` 与 `edits[]` 互斥；行号偏移与上下文片段生成要按顺序推进；concise 变体同步。
- **验收：** 2+ 处替换一次成功、重叠/顺序冲突报明确错误、单处旧路径不回归、diff 截断、read-before-edit 门槛保持、`edits` 别名表生效。

### P2-2 `service_tier=priority`（2x 成本）可选开关 — 已放弃（2027-01-01）

> 放弃原因：用户明确不购买 xAI 订阅，依赖 xAI 订阅/付费能力的功能不再考虑（已写入 AGENTS.md 顶部订阅约束）。

- **依据：** pi-rich `/grok tier default|priority`（优先延迟、双倍计费）、footer 徽标、xAI 订阅额度查询（`extensions/grok/index.ts:27-45, 149-162, 404-418`）。fork 侧请求固定 `service_tier: None`（`conversation/responses.rs:150`），客户端对响应 `service_tier` 已有容错（`xai-grok-sampler/src/client.rs:626`），说明依赖类型支持该字段；fork 无任何配置键。
- **做法：** 新增 opt-in 配置（如 `[api] service_tier = "priority"` 或 `/tier` 命令），仅对 xAI Responses 路由写入请求体；状态栏/页脚显示当前 tier；开启前/状态里提示 2x 消耗并联动现有 billing 使用率（`extensions/billing.rs` 已取 `creditUsagePercent`/`prepaidBalance`）。默认必须保持 `default`。
- **风险：** 真实计费翻倍；第三方兼容端点可能不认该字段（按 provider/route 限定，未知供应商不注入）。
- **验收：** 配置切换只影响 xAI Responses payload；非 xAI 模型不注入；状态显示与关闭恢复；无配置时请求字节不变。

### P2-3 xAI hosted `code_interpreter` 开关 — 已放弃（2027-01-01）

> 放弃原因：用户明确不购买 xAI 订阅，依赖 xAI 订阅/付费能力的功能不再考虑（已写入 AGENTS.md 顶部订阅约束）。

- **依据：** pi-rich `/grok code_interpreter` 向 Responses payload 注入 `{type: "code_interpreter"}`。fork 后端已能解析 `CodeInterpreterToolCall` 并在历史中回放（`sampling-types/conversation.rs:333-391, 1707-1711`；`responses.rs:62-65, 287-288`），但 `HostedTool` 枚举只有 `WebSearch`/`XSearch`（`conversation.rs:517-529`），请求无法主动声明。
- **做法：** `HostedTool` 增加 `CodeInterpreter` 变体与 wire 映射；builder 在配置/工具允许时注入（与 backend search 相同的 hosted_tool_allowed 过滤）；默认关闭；前缀缓存注意 hosted tool 列表稳定性。
- **不做的部分：** hosted `image_generation`——fork 已有本地 Imagine `image_gen`/`image_edit`（`grok_build/image_gen/mod.rs`），且图像回放需要输出事件解析与落盘，新增价值低于维护面。
- **验收：** 开关开启时 payload 含 `code_interpreter` 且流式/历史回放不重复；关闭时字节不变；与工具允许列表、模型能力位联动。

### P2-4 提示词事实优先级一句

- oppi 系统提示有："Use the facts the task and its files give you (dates, versions, paths, data) over your own assumptions."
- fork 的用户消息前缀已注入 `Today's date`（`shell/src/session/user_message.rs:55`，来源 `acp_session_impl/prompt_build.rs:646-658`；系统提示上下文另有 `current_date`，`builder.rs:1312-1318`）。建议保留日期，在 `templates/prompt.md` 的 `<work_policy>` 或通信段补一句"优先任务与文件给出的事实（日期、版本、路径、数据）于假设"。与其他提示改动合并发版即可，单独做收益小。

## 6. 明确不吸收

- **oppi 的整套系统提示替换**：fork 的提示按工具类别门控且带本地工作流/记忆/压缩约定，替换会丢功能并破坏现有缓存前缀。
- **关闭流式工具更新**：oppi 是因为榜单沙箱 64MiB 输出上限；fork 已有单帧 16KiB 上限与 TUI/ACP 进度展示。
- **前台超时只停前台（保留 `&` 作业）**：fork `current` 契约下前台到点转后台而不是杀死，后台任务另有生命周期；改 kill 语义会与 `kill_all`、会话清理、Windows Job Object 冲突。等活体出现"旧契约下服务任务被杀"证据再单独评估。
- **pi-rich 的 `/rich` 装饰、Gemini/MiniMax 原生工具注入、Pi 的 `/pi-docs` 文案本身**：与 grok fork 的能力面或用户面无关。
- **生成图回放（最近 2 张锚定消息）**：fork 本地图像工具返回文件路径，模型按路径继续编辑，无需重建 `image_generation_call` 输入。
- **xAI 计费查询实现**：fork 的 `extensions/billing.rs` 与 `/usage` 已有同源字段，不重复造。

## 7. pi-docs 模式评估（暂不施工，留作规范）

pi-rich 的 `extensions/pi-docs/index.ts` 解决的是"可选的大块文档常驻系统提示会破坏前缀缓存/浪费 token"：

1. 模式 `auto` 下先剥离系统提示的 `<docs>` 段；若首轮用户消息、`AGENTS.md`（project_context）、自定义 preamble/addendum 命中 Pi 话题，则保留原生 `<docs>`（`matchesPiDocsIntent`：强特征 + Pi 词与话题词组合，`extensions/pi-docs/index.ts:24-28, 56-58, 102-112`）。
2. 首轮未命中、后续某条用户消息命中时，把保留的快照 `<docs>` **前置到那条用户消息**，不修改系统提示与历史消息对象（`applyPiDocsMatch`，`index.ts:114-133`）。
3. 首次匹配写入会话自定义条目 `pi-docs`（`appendEntry`）；恢复会话时从分支回读，遇到 `compaction` 条目即视为失效并重新匹配（`restoreMatch`，`index.ts:88-98, 195-203`）。
4. `session_compact`/`session_tree` 触发重读，保证 resume/压缩后重建出的上下文与首次一致；测试覆盖"非 Pi 首轮后前缀逐轮不变、注入不重复、压缩后清除"（`tests/pi-docs.test.ts`）。

fork 侧现状：系统提示只有按工具类别门控的章节与一条 `<user_guide>` 指针；skills 走公告+按需加载，codemode 工具文档走 `help()`，没有需要剥离的大块常驻文档。因此当前没有直接施工点。若未来加入"只在与某子系统相关时才需要"的大段说明（例如 codemode/插件/调度文档内联），按此模式落：**系统提示保持不含该段；首次命中时注入第一条匹配用户消息；匹配状态持久化到会话条目；压缩后清除**——这与本仓缓存前缀对齐规则（AGENTS.md 调试规则第 8 条）同向。

## 8. 建议批次与待拍板

- **P1 一批（推荐先做）：** P1-1 编辑 diff + write 计数、P1-2/P1-5 bash 输出整形与超时/耗时注释、P1-3 图像路径、P1-4 别名与缺参提示。改动集中在 `xai-grok-tools`（`search_replace`、`bash`、`terminal`、`read_file`、`types/output`、输入结构体）与 `registry`；不改配置键，图像路径字段需同步协议边界类型检查；一轮 CI + 一次发版可收口。
- **P2 需选择：**
  1. 多编辑 `edits[]` 是否进默认 `search_replace` schema（会改工具契约与缓存前缀）；
  2. ~~是否开放 `priority` tier 开关~~（已放弃：依赖 xAI 订阅/付费能力）；
  3. ~~是否加 hosted `code_interpreter`~~（已放弃：依赖 xAI 订阅/付费能力）；
  4. 事实优先级提示句是否随下批一起改。
- **验证限制：** 本评估未运行两个外部仓的测试，仅读码与测试用例定义；fork 侧未运行构建/测试（本机构建禁令），实现后以 CI 双绿与活体验收为准。
