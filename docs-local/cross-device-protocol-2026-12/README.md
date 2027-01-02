# 跨端消息事件协议改造调研：先跨端，再对照专题 Agent WebUI 原型做看板 / 多会话多 Agent 协作

> **状态**：调研与路线建议（2026-12-27，第六版：明确**薄前端 + daemon 专用协议**定位——领域化投影，体验定制强于通用 ACP/A2UI（§3.8）；已拍板 T3 Code 裁剪扩展作为可选薄渲染壳原型；并入 Paseo/qwen/ZCode/OpenChamber/OpenCode、**Orca、Pi Roam、Happy** 原型；**Inbox / 泳道看板**作 ADE 多视图扩展；列入 T3 社区诟病裁剪清单与多阶段优先级）；纯文档，无代码改动。
> **2027-01-02 增补**：Pi Roam 按 `earendil-works/pi` main `fb582c9f`（2027-01-01，release `v1.12.0` 2026-12-25）的源码/CHANGELOG 复核，证据等级由 B 升为 A，补充插件契约版本化/依赖解析、七组 per-place 工具集与权限、端口转发与 UI 扩展点、PWA/主屏/插件 app、harness 上下文（§2.2 表、A15）；仍为 experimental，不作依赖。
> **输入**：用户提供的《Agent Core Daemon 双向事件协议》草案（`markDown1798363160486.md.txt`，2026-12-27 读）；
> 目标：① 先把跨端（WebUI / 手机 / 桌面 GUI）跑通；② 同一套协议便于扩展出看板、多会话与多 Agent 协作所需底层接口；
> ③ 原型参照 = `docs-local` 专题目录里那些 agent 软件的 **WebUI 功能设计、布局、移动端显示 / 渲染优化**，
> 并补以 **Orca**（并行 agent IDE / 多机 runtime / 手机伴侣）与 **Pi Roam**（自托管多人 agent 平台）的特性与能力；
> ④ 按“底子很好、移动端适配好的前端做原型裁剪适配”对比多个方案，已拍板以 **T3 Code** 为裁剪扩展基座（§1.5）。
> **证据等级**：**A** = 本机/远端源码或官方文档直读（除注明外 2026-12-27 快照；Pi Roam 为 2027-01-01 main 源码/CHANGELOG 核对）；**B** = 项目 README/公开文档/release notes 摘要；
> **C** = 估算/待实测。星标、许可证为 2026-12-27 GitHub 读取值，会变动。
> **未验证项**：未运行 T3 Code / Paseo / HAPI / OpenChamber / pi-web / qwen Web Shell / ZCode，未实测它们与本 fork 的 ACP 握手或移动端表现；所有“可直接接”“可裁剪”均为读码判定，落地前按 §1.3 冒烟。

---

## 0. 结论摘要

1. **opencode / pi 生态确实有口碑好的跨端 WebUI，但它们与 grok build 的协议不通，不能“直接引入”当 grok 前端**：
   - OpenCode 系（OpenChamber ★14k、OpenCode 官方 Web/Mobile ★237k）全部绑定 **OpenCode Server 的 HTTP + SSE API**；
     官方事件流标注 *volatile*（慢消费即断流、断线丢事件，无游标/重放），没有通用 ACP 接入面。
   - Pi 系（agegr/pi-web ★9.4k、jmfederico/pi-web ★1k、pi-agent-dashboard ★371）全部绑定 **Pi runtime / Pi 会话文件 / Pi SDK**，
     也不说 ACP，只认 pi。
   - 硬接 OpenCode/Pi 生态 UI，等于在 grok 侧实现一套 OpenCode Server 或 Pi runtime 兼容层（OpenCode 有 30+ API 分组），
     投入大于收益。它们适合当 **UX/功能/移动端交互参照**（以 OpenChamber、pi-web 为主）。
2. **真正能“先解决跨端”的是 ACP 系开源客户端——它们已经能直接连 grok**：
   | 候选 | 星标 | 许可 | 为何可直接接 | 建议 |
   |---|---|---|---|---|
   | **Paseo** (`getpaseo/paseo`) | ★29.0k | Apache-2.0 | 自带 ACP 目录，Grok 条目命令就是 `["grok","agent","stdio"]`；支持自定义 ACP provider | **P0 首选接入候选** |
   | **T3 Code** (`pingdotgg/t3code`) | ★113.7k | MIT | 有通用 ACP provider + Local ACP command；Web/Desktop/iOS/Android + 远程访问；架构最值得抄 | **P0 并行候选 + 架构/移动端主参照** |
   | **HAPI** (`tiann/hapi`) | ★5.7k | AGPL-3.0 | 原生 `hapi grok` ACP 适配（远端即 `grok agent stdio`），Web/PWA + 原生 App + Telegram | AGPL 可接受时可选；已有 `HAPI × grok` 对接文档 |
   - 三者都可把 `grok2 agent stdio`（本机已同时部署 `~/.grok/bin/grok.exe`）当 ACP 子进程拉起。**先不写新协议**，
     用手头二进制做一轮冒烟（§1.3），1～2 天就能有手机/浏览器上的跨端体验。
3. **协议改造的正确落点不是“再造一个并行核心”，而是“ACP 基线 + 一层 fork 自有的事件/命令网关”**：
   现有 fork 已有相当多家底（leader 多客户端扇出、`eventId` 游标重放、`session/load` 游标、pending interaction 多端广播 +
   first-answer-wins、`x.ai/sessions/list|changed` roster、task/subagent/workflow/scheduler/usage/terminal 扩展查询）。
   真正缺的是：**dense `seq` + `rev/logEpoch` 的 snapshot/delta 语义、命令幂等/CAS 账本、显式多端审批错误码、
   HTTP POST+SSE 传输、跨会话看板投影（带版本的 sessions-index、任务/代理树/审批队列）、设备配对与角色**。
4. **对原协议草案的三处关键修订**（其余沿用）：
   - `seq` 必须由单一事件总线按会话 **dense 递增**，不能直接拿现有 `_meta.eventId`（进程全局稀疏计数器）；
     游标用 `(seq, logEpoch)`，缺口/epoch 变化一律回落 snapshot（ZCode/T3 同款）。
   - 审批主键沿用 `tool_call_id`（现有 pending 表与 transcript 的稳定键），`approval_id` 可由其派生；
     多端第一写入胜出后，落败方要收到显式 `APPROVAL_ALREADY_RESOLVED`（现状只是未匹配响应），并广播 `interaction_resolved`。
   - `turn.submit` 必须异步立即返回 `{turn_id, accepted_seq}`；ACP `session/prompt` 是阻塞到回合结束的语义，
     只适合 WS/stdio 通道，HTTP+SSE 不能复用该阻塞形态。
5. **专题目录 agent 软件的 WebUI 是看板 / 多会话协作接口的原型参照（用户口径）**：功能设计、布局、移动端显示与
   渲染优化三个面都已整理成“原型 → 协议/视图模型要求”映射（§2.2）：triage console 优先级与 attention 计数、
   12–20+ 会话 Live Monitor Wall 与子会话 fleet 面板、最多 6 分屏、`Send now` / `Send all now` 队列反馈、
   长会话有界 transcript 与按需子代理详情、latest-first 历史分页、200KB 首屏字节预算 + `bodyRefs` 补拉、
   replayable 单写者流渲染、safe-area / dvh / 键盘适配、恢复时按帧批量派发等。
   **追加原型**：**Orca**（`stablyai/orca`，MIT ★216.0k）— coordinator/worker 编排、Run inbox/Tasks/Dispatches/decision
   gates、Needs you 与手机推送、`orcad` 跨机 runtime（local / SSH / relay）、Chat/Terminal 同会话、diff 行内批注回传、
   Split Anything 分屏、插件与 CLI 对等；**Pi Roam**（Earendil，2027-01-01 main `fb582c9f`，release `v1.12.0`，仍 experimental）—
   自托管个人 Pi + 浏览器/桌面/手机、places & things 层级、可继承角色（Viewer/Participant/Editor/Admin；Private 断继承；
   agent 上限/Admin/elevation）、七组 per-place 工具集、插件契约版本化与 `requiresFrom` 依赖、端口转发 Settings、
   PWA/主屏/插件 app 与 UI 扩展点、`handoff` + 历史检索 + code mode 默认（§2.2 补充表）。
6. **前端底子已拍板（2026-12-27）：从 T3 Code 裁剪扩展，吸收 Paseo 等原型的交互与体验改善（§1.5、§3.6）**：
   T3 Code（MIT，★113.7k）有 React Web + Expo 原生移动 + 共享 client-runtime、五层移动布局、能力位/适配器分层，
   裁掉账号/集成/桌面等重块后可接 grok-gateway；Paseo（Apache-2.0，★29k，原生移动优先、插件/自定义 provider 与
   Grok ACP 目录）以及其他原型（qwen Web Shell、ZCode、OpenChamber、OpenCode、Orca、Pi Roam、Codync/HAPI）的交互与
   体验优化作为吸收清单逐条并入 T3 基线。OpenChamber/qwen/OpenCode/ZCode 仍不作底子（深绑各自后端协议或单体过重）。
   **T3 的社区诟病在裁剪中一律列为删除/整改项（§3.6）**：默认 telemetry/隐私争议、`statev2.sqlite` 无界增长与巨量磁盘写、
   后台资源监控/内置预览浏览器/diff worker 空转 CPU、2 分钟 idle release 拖慢长会话与 reaper 杀后台任务、Clerk/T3 Connect
   账号与托管 relay/配对摩擦、过多 provider/集成带来的 bug 面、聊天自动滚底与 turn folding 吞掉实质回答（Grok 实测）等。
7. **分阶段**：P0 现成 ACP 客户端接入（跨端先通，加最小兼容补丁）→ P1 网关协议内核（seq/快照/幂等/审批/双传输）→
   P2 看板与多 Agent 协作接口（sessions-index、任务板、代理树、队列、schedule）→ P3 **T3 Code 子集裁剪扩展**并
   吸收体验改善（不再从零自研 UI，见 §3.3 P3 与 §3.6）。新增能力放 **fork 自有新 crate**（如 `xai-grok-gateway`），
   ACP/`xai-acp-lib` 保持同步面干净，必要改动记 `PATCHES.md`。
8. **形态定性（2026-12-27 追加）：薄前端 + daemon 专用双向协议，体验可以比通用 ACP / A2UI 更友好**：
   前端只做渲染、输入、设备能力（安全区/键盘/手势/通知）与临时视图缓存；业务状态机、dense `seq`、快照字节预算/`refs`、队列、
   审批裁决、任务/子代理树与 `sessions-index` 全部由 daemon 侧 `grok-gateway` 产出**领域化投影**。ACP 保留为外部互操作基线与
   P0 过渡，A2UI 仅可作插件/生成式小组件补充，均不作工作台主协议；开源 agent 的机制用于深度定制（§3.8 职责边界与落点表）。
   T3 子集只作可裁剪、可替换的薄渲染壳原型，WebUI / mygo / nsgo / 自研 GUI 共用同一协议。
9. **原型补充（2026-12-27）：Happy + ADE 扩展视图**：**Happy**（`slopus/happy`，MIT ★25.2k）用专用扁平会话协议（9 类事件）
   替代 ACP 直接渲染，并在 inverted 聊天列表/键盘稳定、扫码配对与全屏步骤、E2E 同步/presence、多人同看同 steer、语音与多模型
   harness 上提供可吸收原型（§2.2、§3.6 A16–A18）。**Inbox 收件箱**与**泳道看板**都作为 ADE 扩展风格，由同一
   `sessions-index`/`task.*`/`approval.*` 投影驱动（§3.8、S3-8），WebUI 只加薄视图与过滤，不建第二套状态。

---

## 1. 先解决跨端：现成 WebUI / 跨端客户端调研

### 1.1 候选总表（2026-12-27）

| 项目 | 生态 / 后台契约 | 星标（许可） | 跨端界面 | 与 grok 直连 | 主要风险 / 备注 |
|---|---|---|---:|---|---|---|
| **Paseo** `getpaseo/paseo` | 自有 daemon（Node）+ WebSocket；native providers + ACP 目录（37+）+ 自定义 ACP provider | 29.0k（Apache-2.0） | Expo App（iOS/Android/Web）、Desktop（Electron）、CLI、TypeScript SDK、Docker Web UI | **可**：ACP 目录 Grok = `grok agent stdio`；可改自定义 provider 指向 `grok2.exe` | 生态较新；未实测与 grok2 握手；relay 可选自托管（`getpaseo/paseo-relay`） |
| **T3 Code** `pingdotgg/t3code` | 自有 server（Node）+ client-runtime；provider 适配器（ACP/Codex/Pi/OpenCode…） | 113.7k（MIT） | Web、Desktop（Electron）、iOS、Android；T3 Connect / LAN / Tailscale / SSH | **可（走通用 ACP）**：`Add provider → Local command` 指到 `grok2 agent stdio`；ACP v2 预览、自动回退 v1 | 内置 “Grok Build” provider 现已改走 Cursor SDK（`docs/user/providers-grok.md`），不要走内置项；ACP 通用面是正路；托管 relay 走 T3 账号 |
| **HAPI** `tiann/hapi` | Hub（REST + SSE + Socket.IO + SQLite）+ CLI wrapper（ACP 后端） | 5.7k（AGPL-3.0） | Web/PWA、原生 iOS/Android（收费）、Telegram Mini App | **可**：`hapi grok` 原生适配 `grok agent stdio`；`_x.ai/*` 扩展探测 | AGPL 网络版传染；固定命令名 `grok`；HAPI 调 `_x.ai/*` 与 fork `x.ai/*` 不一致（fork 现只别名 `_x.ai/session/update`）；原生 App 付费 |
| **OpenChamber** `openchamber/openchamber` | OpenCode Server（随包内置）+ 自家扩展服务；非 ACP | 14.1k（MIT） | Desktop、Web/PWA、VS Code、iOS/Android；Private Relay | **否**（OpenCode API 绑定） | 功能/UX 参照价值高：leads、Session Goals、Multi-run、Changes Walkthrough、移动端、配对 relay |
| **OpenCode 官方** `anomalyco/opencode` | OpenCode Server：HTTP OpenAPI + `/api/event` SSE（**volatile**，无游标） | 236.7k（MIT） | TUI、`opencode web`、官方 Mobile App | **否**（OpenCode API 绑定） | 事件流本身不解决断线恢复，说明“快照+增量+游标”必须自己做 |
| **agegr/pi-web** | Pi runtime（同 pi 配置/会话文件）+ 本地 Web server | 9.4k（MIT） | 浏览器、PWA（`PI_WEB_PASSWORD`、`--hostname 0.0.0.0`、桌面壳） | **否**（pi 绑定） | 移动端/PWA/远程上线体验可抄：密码保护、PWA、会话 workspace、worktree |
| **jmfederico/pi-web** | Pi Coding Agent 的 remote-first runtime | 1.0k（MIT） | Web（桌面+手机布局）、服务化 `pi-web install` | **否**（pi 绑定） | 会话后台保活、断连仍运行、服务管理接口可参考 |
| **pi-agent-dashboard** | Pi 扩展桥 + Dashboard server（Electron/CLI） | 371（MIT） | Web/Electron；多会话、实时镜像、终端、diff、ask_user、tunnel | **否**（pi 绑定） | 多会话看板形态可参考（会话/分支/成本/等待输入） |
| opencode-mobile-client | 包壳渲染 OpenCode Web UI（Android/iOS） | 103（MIT） | 原生壳 | 否 | 仅作“包壳”形态参考 |

> 结论：**“先引入 opencode/pi 生态 webui”仅适合照 UX，不适合直接接后端**；直接解决跨端请用上表前三行的 ACP 系客户端。
> 其中 Paseo 许可最宽松且原生带 Grok ACP 条目；T3 Code 社区与移动端体验最强、其 `thread/turn/checkpoint/子代理/多环境`
> 模型是最贴近“ADE 看板 + 多会话多 agent”的参考实现；HAPI 已有针对本 fork 的对接设计与现成 grok flavor（受 AGPL 限制）。

### 1.2 为什么 OpenCode / Pi 生态不能直接当 grok 前端（A）

- **OpenCode**：本机 `D:\CODE\ai\opencode`（`anomalyco/opencode`）服务端以 Effect HTTP API 分组：
  `session / message / permission / event / pty / project / provider / model / vcs / worktree / integration / mcp / …`
  共 30+ 个分组；事件走 `GET /api/event`（`packages/server/src/handlers/event.ts`，SSE，15s heartbeat）。
  协议自述 *“Volatile by contract: a slow consumer overflows and fails the stream, and events during disconnection are missed.”*
  → OpenChamber/官方 web 全靠“重拉快照”补齐；这套 API 与 ACP 无交集，做兼容层等于在 grok 里重演一个 OpenCode Server。
- **Pi**：`agegr/pi-web` 直接读取 pi 的本地配置/会话文件并在进程内跑 pi runtime；`pi-agent-dashboard` 以 pi extension
  桥接实时会话；`jmfederico/pi-web` 是 pi 的 remote-first runtime。它们没有 ACP 适配层，grok build 的 ACP 会话
  与 pi 的会话格式/工具事件模型都不兼容。

### 1.3 grok 侧最小兼容清单（P0，接 Paseo / T3 / HAPI 前先过一遍）

**已有基础（A，读码）**：`grok agent stdio` 是标准 ACP JSON-RPC；`initialize` 返回 `protocolVersion V1`、
`loadSession=true`、`session/list`（分页 `next_cursor`）与 `resume` 能力、embedded context、MCP http/sse；
已实现 `session/new|load|resume|list|close|prompt|cancel|set_mode|set_model|set_config_option` 与大量 `x.ai/*` 扩展；
`PromptResponse` 带 `usage`（`prompt_usage`）；本机三处部署含 `C:\Users\panda\.grok\bin\grok.exe`。

| 项 | 现状 | 需做 | 面向 |
|---|---|---|---|
| 可执行名 / 路径 | 产物 `grok2.exe`，同时部署 `~/.grok/bin/grok.exe`、`agent.exe` | PATH 保障；Paseo 自定义 provider / T3 Local ACP command 直接填完整路径 + `agent stdio` | Paseo / T3 |
| `_x.ai/*` 命名空间别名 | 指定分发只接受 `x.ai/*`，仅 `_x.ai/session/update` 有别名 | 扩展分发层对 `_x.ai/<x>` 做统一别名到 `x.ai/<x>`（HAPI 的 rewind/fork/会话探测依赖） | HAPI（也利旧客户端） |
| ACP 版本协商 | 仅返回 V1 | T3 会“先试 ACP v2 预览、自动回退 v1”，冒烟确认回退路径无异常；无需先实现 v2 | T3 |
| `PromptResponse.usage` | 已有 `usage` 字段 | 冒烟确认按“每轮计数”被 T3 正确记账（旧版累计值会放大） | T3 |
| 权限 / 模式探测 | `session/request_permission`、mode/configOption 已有 | 确认各客户端能列出 fork 实际模式（auto/plan/yolo 等）；HAPI 文档指出 auto 命令暴露可能缺失 | 三者 |
| `session/load` 游标 | `_meta.cursor` + `updates.jsonl` 回放已有 | 用真实长会话验证客户端重连/切端恢复一致 | 三者 |
| Windows | 本机为 Windows | 各客户端 daemon 在 Windows 的启动/路径/PATH 冒烟（Paseo 代码含 Windows 路径解析，未实测） | 三者 |

**冒烟验收（C，建议）**：手机或第二台设备 → 通过 Paseo/T3 连到本机 → 新建会话 → 发消息看流式 → 触发一次权限审批并批准 →
中断正在跑的回合 → 切到另一设备继续同一会话 → 重启客户端后经 `session/load` 恢复历史。全程不改 grok 代码或只打上表补丁。

### 1.4 建议顺序

1. **P0-a（1～2 天）**：Paseo 与 T3 Code 各拉一遍，用同一 `grok2 agent stdio` 冒烟；记录 ACP 缺口（预计集中在 §1.3 表）。
   选一个作为“默认跨端壳”/自托管推荐，另一个保留验证。
2. **P0-b**：补 §1.3 的最小兼容补丁（若 `_x.ai/*` 别名或 Windows 相关），记 `PATCHES.md`。
   跨端问题在这一步就已解决，不需要等新协议。
3. **HAPI**：若 AGPL 可接受且想要 Telegram/原生 App，可并行验证 `hapi grok`（其对接缺口已有两份 fork 文档，见 §6）。
4. **OpenChamber / pi-web**：只作为 UX 与功能参照，不进接入主线。

### 1.5 若要“找底子裁剪适配”：候选对比与选择

> 用户口径（2026-12-27）：找个底子很好、移动端适配好的前端做原型完成裁剪适配；对比多种方案，选扩展性不错、
> 体验也足够好的。**已定**：以 **T3 Code** 子集为可选的**薄渲染壳原型**基座（协议与业务状态在 daemon 侧 `grok-gateway`，§3.8），
> **Paseo 转作第一交互体验吸收源**，其余原型（含 Happy）按 §3.6 清单吸收；下表保留对比依据。
> 星标与许可见 §6；框架版本为 2026-12-27 读取的 `package.json` / 源码。

| 候选（★ / 许可） | 技术栈与形态（A/B） | 移动端底子 | 扩展性 / 底子质量 | 接到 grok 的裁剪代价 | 判断 |
|---|---|---|---|---|---|
| **T3 Code**（★113.7k / MIT） | pnpm monorepo：`apps/web`（React + Vite + Tailwind 4、Base UI、TanStack Router、TipTap、`@legendapp/list`、`@pierre/diffs`）、`apps/mobile`（Expo 58 + RN 0.88 + uniwind + expo-router/native UI）、`apps/desktop`（Electron）；共享 `packages/client-runtime`、`contracts`、provider 适配器、`terminal-ghostty` | **最强**：`11_mobile-layout.md` 五层布局（router / workspace shell / feature screens / design system / native），compact <600pt、medium 600–720pt、expanded；底部 tab/inset 专门处理；`09_connection-runtime` 单重试 owner、回前台探针、缓存离线可读不覆盖新数据 | 高：能力位驱动 provider 适配器、契约与投影分层、独立 client-runtime、回放夹具与契约测试；MIT；超活跃；Web 与原生移动共用 TS 逻辑 | 中高：UI 消费 T3 自己的 thread/thread-shell/RPC 契约；P0 可**不 fork** 直接用 T3 server 走 ACP；后续裁剪 `apps/{web,mobile}` + `client-runtime/contracts` 子集并加 gateway 传输适配，删账号/集成/办公/语音等 | **裁剪薄渲染壳原型（2026-12-27 已定；协议见 §3.8）** |
| **Paseo**（★29.0k / Apache-2.0） | `packages/app`（Expo 57 + RN 0.86 + RN-web）、desktop（Electron 包 web）、`packages/{client,protocol,server,plugin,relay}`；协议 schema 集中在 `protocol` | **原生移动优先**：iOS/Android/Web/Desktop 同一 Expo 应用；`@legendapp/list`、bottom sheet、原生 markdown、硬件键盘/手势原生模块；产品主客户端就是手机 | 中高：协议包/插件包/custom provider/多 agent 编排与调度；ACP 目录自带 Grok `grok agent stdio` | 中：可保留 Paseo daemon 直接跑 grok（P0 零 fork）；要接 grok-gateway 则换 `PaseoClient`/protocol 传输与状态适配，UI 块更单一但 RN 工具链重 | **第一交互体验吸收源**（不再作候选底子） |
| **OpenChamber**（★14.1k / MIT） | `packages/ui`（React + Vite + Base UI + TanStack Virtual + CodeMirror 6 + `@openuidev/*` + 图表/PPTX 预览）+ `packages/web`（Express 服务端 + PWA/SW、`mobile-main.tsx`、`mini-chat-main`）+ `packages/mobile`（Capacitor 8：推送/键盘/状态栏/安全存储/扫码）+ desktop + VS Code 扩展 + extensions | 强：Capacitor 原生壳 + PWA + 移动截图/文档；二维码配对 + 私有 relay；推送/键盘插件 | 功能 UX 最高：Leads、Session Goals、Multi-run、Fusion、Changes Walkthrough、Preview、GitHub/PR；MIT | **高**：强依赖 OpenCode Server（`@opencode/client`、`@opencode/schema`、`opencode>=2.2.4`，自带打包）；接 grok 要么做 OpenCode API 兼容层（§1.2 已判定过大），要么重写全量数据层 | **功能/UX 原型参照**；除非愿意做 OpenCode 兼容层 |
| **qwen-code web-shell**（★31.6k / Apache-2.0） | `packages/web-shell`（React 19 + Vite 5 + Tailwind 4 + CodeMirror 6 + TanStack React Virtual + xterm，134 个组件；本地快照 `client/App.tsx` 20,382 行单体）+ `qwen serve` daemon REST/SSE | **细**：`viewport-fit=cover` + `env(safe-area-inset-*)`、`interactive-widget=resizes-content` + iOS `visualViewport` 兜底、首帧前 theme-color、窄宿主强制 mobile drawer、最多 6 分屏；后台恢复批处理 | 中：React/Tailwind 主流、插件 shadow surfaces、50+ 设计文档与 e2e/perf/visual 测试；但 20k 行 `App.tsx` 与 qwen daemon SDK（`DaemonClient`/daemon-react-sdk）耦合 | 高：需拆单体并替换 daemon client/SSE 协议；较新上游（v0.29–0.30）新增 triage console、Live Monitor Wall（B，未在本地 clone） | **WebUI 功能与渲染优化首要原型**，不适合作底子 |
| **OpenCode app**（★236.7k / MIT） | `packages/app`（SolidJS + Vite 8 + Tailwind 4 + PWA `vite-plugin-pwa`）+ `packages/ui`、`session-ui`、`desktop`（Electron）、插件/扩展；`message-timeline.tsx` + `@tanstack/solid-virtual` 虚拟时间线、性能基准 | 中：响应式 CSS（`100dvh`、`env(safe-area-inset-*)`、`@media (hover:none)`、reduced-motion）+ PWA；monorepo 内无原生移动壳 | 高：性能/虚拟化与测试硬；SolidJS 生态较小；UI 绑定 OpenCode 同步协议（`packages/protocol`/Sync） | 高：换状态/同步层工作量大，移动端仍需另加原生适配 | **性能/时间线虚拟化参照**，不作首选 |
| **ZCode web**（★9.3k / Apache-2.0） | `packages/web`（React 19 + Vite 8）、`packages/ui`、`packages/desktop`（Electron）、`packages/rpc`、`packages/plugin-api`、`packages/android`；远控链路独立大量文档 | 中：mobile remote 文档有 safe-area/主题/重连设计；但手机专用任务首页 2026-10 已废弃，现与宽屏共用 `ProjectSidebar`；只覆盖 390px 测试口径 | 中高：插件 API、模块多；但 `@zcode/rpc`/bridge/Window Host 体系庞大 | 高：与 ZCode runtime/RPC/远控桥深耦合 | **移动远控/字节预算/replayable 渲染原型**，不作底子 |
| **goose desktop**（Apache-2.0） | `ui/desktop`：Electron + React + Radix UI + Tailwind；goose server 另仓内 crate | 弱：仅 `use-mobile.ts` 930px 断点与响应式 class，桌面打包为主 | 中：MCP/扩展/recipe 生态强在 agent 侧，UI 继承自桌面 | 高：Electron 绑定、Web 入口未做移动优先 | 只作审批/扩展 UX 参照 |
| **Happy**（★25.2k / MIT） | `packages/happy-ios`（Swift/UIKit）+ `happy-android`（Kotlin/Compose）+ CLI/daemon + server/relay；专用扁平 session protocol（9 类事件）+ Socket.IO；README 称可编排 Claude/Codex/Grok/Gemini、OpenCode/任意 ACP harness、复用订阅 | **原生强**：inverted 聊天列表、键盘稳定、全屏步骤固定锚线、扫码配对/emoji 校验、presence/推送、多人同看同 steer | 中高：`@slopus/happy-wire` 集中 schema、daemon/session 分层清晰；但客户端为两套原生、E2E relay/server 自有 | 高：接 grok 需改其 server/relay 与 harness 或做协议桥；非通用 ACP 客户端 | **移动交互/专用协议/加密同步/协作原型吸收源**，不作底子 |
| **HAPI**（★5.7k / AGPL-3.0） | Hub + PWA + 原生 App + Telegram；Web UI 体量较小 | 中：PWA/移动壳有，但需接受 AGPL | 小生态；与 fork 已有对接文档 | 中高 + **AGPL 网络传染** | 不作底子；许可可接受时作可选端 |

**为什么以 T3 Code 作裁剪扩展基座（而不是 OpenChamber / qwen web-shell / Happy）**：
1. **裁剪面干净**：Web、移动、桌面、连接运行时、契约、provider 适配器分在独立包；要保留的“会话工作台 + 审批 + diff + 移动布局”
   都在 `apps/web`、`apps/mobile`、`packages/client-runtime` 与 `contracts` 子集里，账号（Clerk）、issue tracker、office、语音、
   托管 relay 均可整包删掉。
2. **移动端是真适配**：不是只给 Web 加媒体查询——移动 App 是 Expo 原生，布局断点、safe area/bottom inset、route preset、
   键盘 inset、回前台探针都已有明确分层（`11_mobile-layout.md`、`09_connection-runtime.md`）。
3. **扩展路径与本方案一致**：provider 适配器 + 能力位纪律与本草案“不模拟能力、按 capability 降级”同路；之后把
   `client-runtime` 的传输换成 grok-gateway（WS/HTTP+SSE）即可沿用同一批视图组件与投影。
4. **许可与活跃度**：MIT、★113.7k、文档与测试密度最高；Paseo 不再作第二基座，转作**第一交互体验吸收源**（原生列表/底部
   sheet/原生 markdown/键盘与手势/自定义 ACP provider 交互），其余原型按 §3.6 逐条吸收。

**裁剪边界（以 T3 为基座，随 2026-12-27 拍板生效；落地时按 §4 验收）**：
- **保留**：`apps/web`、`apps/mobile`（可第二阶段）、`packages/client-runtime`、`packages/contracts` 子集、UI 组件/主题/i18n、
  session/thread shell、时间线虚拟化、composer/队列、审批卡、diff 查看器、设置（模型/权限/主题）、可选终端。
- **裁掉或后置**：Clerk/T3 Connect 账号与托管 relay、Linear/Jira/issue tracker、Office/PDF、语音、GitHub/GitLab 集成、
  SSH/Tailscale 多环境、Electron 桌面壳；多机能力按 §3.3 P2 再回接。
- **改造顺序**：① `session shell ← sessions-index`；② `thread detail ← session snapshot/delta + refs`；
  ③ `commands ← commandId + ACK`；④ `approvals ← approval.respond`；⑤ `tasks/agents ← task.*/agent.*`（P2 后）。
  共用 T3 的 `client-runtime` 做唯一重试 owner，不重写重连逻辑。

> 备注：T3 的 provider 适配器里“内置 Grok”现走 Cursor SDK（`providers-grok.md`），接入仍应走 **Local ACP command** 指到
> `grok2 agent stdio`（§1.1/§1.3）；T3 的 ACP 预览回退、Windows 启动与 `usage` 记账需在 P0 冒烟确认。
> Paseo/OpenChamber 的星标与许可见 §6；qwen 的 `App.tsx` 行数为本地 `85631a3d`（2026-09-14）快照，上游 12 月版本未重新量。

---

## 2. 目标状态：同一套协议要覆盖的三类需求

### 2.1 需求清单

| 域 | 跨端对话（P0/P1） | ADE 看板（P2） | 多会话 / 多 Agent 协作（P2） |
|---|---|---|---|
| 会话 | create/attach/load、snapshot+delta、cursor、历史分页 | 跨会话列表（活动/等待输入/完成/休眠/失败）、按工作区分组、排序搜索 | 父子会话关系、子代理树、后台任务归属 |
| 回合 | 异步 submit、cancel、steer/排队、队列可视化 | 运行时长、阶段（thinking/tool/等待审批）、最近摘要 | 任务级暂停/恢复/停止、goal/loop 状态 |
| 审批/交互 | 多端弹卡、first-writer-wins、过期/失效、断线重连补发 pending | 全局待办审批队列、风险/命令/diff 预览 | 审批路由回父会话/发起者、审计谁批准 |
| 工具/内容 | text/thinking/tool stream、工具结束状态、大输出折叠 | 工具时间线、diff/hunk、终端列表、文件变更 | 后台任务/子代理输出聚合、workflow 运行态 |
| 任务/调度 | — | todo/plan、background tasks、workflow runs、scheduler（下次触发/历史/失败） | 跨会话任务板、依赖/并发上限、报告回传 |
| 用量/成本 | usage 事件/查询 | 会话与全局 token/cost、上下文占用 | 子代理/后台消耗归属 |
| 多端/多机 | 设备配对、token、角色（controller/observer）、终端单写者 | 多设备同时看板；断线离线标记 | 跨 host/relay、工作区身份 |

### 2.2 专题目录 Agent WebUI 原型：功能设计 / 布局 / 移动端显示渲染优化 → 协议要求

> **口径（用户 2026-12-27 澄清）**：“看板 + 多会话 / 多 Agent 协作的底层接口要求”参照专题目录 agent 软件的 WebUI 特性——
> 即它们的**功能设计、布局、移动端显示与渲染优化**，而非 Paseo 的 ADE 产品或某家 daemon 内部实现。
> 来源：`docs-local/agent-cli-tracking/notes/{qwen-code-2026-12,qwen-code,zcode,crush,goose,opencode}.md`、
> `docs-local/agent-bot-design-survey-2026-12/{README,hapi-multi-device-addendum}.md`；本机 clone 的 qwen Web Shell 设计与
> ZCode web-remote-control 文档、OpenCode `packages/app` 源码；OpenChamber / T3 / Paseo 的公开文档。
> 左列是原型，右列是它倒逼出的 grok-gateway / 视图模型要求。

| 原型（来源 / 等级） | WebUI 功能设计 / 布局 / 移动端渲染优化 | 对底层协议 / 视图模型的要求 | 阶段 |
|---|---|---|---|
| **qwen Web Shell：工作台总览与监控墙**（B，2026-12 更新） | Session Overview 改为 **triage console**（error 排在 approval/input 提示之后）；**Live Monitor Wall** 同屏 12–20+ 会话；**子会话 fleet 面板**；workspace header 显示 waiting / in-flight / total 计数（截断页显示 `N+`，折叠后保留上次计数、展开再查） | `sessions-index` 要有 `rev` 增量、全局排序依据（`attention` 优先级与去重原因：阻塞/待审批/待输入/错误）、`inFlight`、按 workspace 的计数与 `truncated`、父子/fleet 聚合；折叠/不可见即退订；索引通道不混入 token 正文 | P2（计数/attention 基础 P1） |
| **qwen Web Shell：移动布局与系统适配**（A：`App.module.css`、`index.html`、设计文档） | `viewport-fit=cover` + 四边 `env(safe-area-inset-*)`；首帧前同步 `theme-color`（防白闪）；`interactive-widget=resizes-content` + iOS `visualViewport` 兜底；**按宿主容器宽度**强制 mobile drawer（不只媒体查询）；Split View 上限 `MAX_SPLIT_PANES=6`；浏览器回合通知只对当前 chat/split 且去重 | 多会话订阅可并存且各自游标；session detail 按需拉；`turn_id`/终态用于通知去重与深链；transport 状态（重连 banner）与业务事件分离；布局留在客户端，不由协议决定 | P2（UI 层） |
| **qwen Web Shell：长会话渲染与恢复**（A：`docs/design/web-shell/*`） | 大 transcript 在 tab 后台恢复时逐事件 dispatch 会 O(E×B) 卡死/OOM → **animation-frame 边界批处理**、SSE 恢复批量派发；只保留视口附近完整主回合 + live tail 的 **bounded transcript**；子代理折叠为一行，打开右栏才**按需拉全量**；旧历史 **latest-first 反向分页**（`beforeRecordId` 边界 + opaque cursor 兼容 + 保持 viewport）；虚拟滚动只管 DOM 不管内存 | 快照支持 `messageLimit` 与 `byteBudget`；`events.older(before, limit)` 反向游标（最新页先画，向前翻页保滚动位置）；`agent row + subagent.get` 按需详情；delta 可批处理且无逐条副作用；`turn.completed/failed` 等控制事件不可被正文流过滤/合并吞掉；按 `turn_id` 折叠 | P1 快照/分页；P2 子代理详情 |
| **ZCode：首屏字节预算 + `bodyRefs`**（A：`snapshot-byte-budget.md`） | 手机远控首屏 `messageLimit=10` + `byteBudget=200KB`；字段级裁剪 assistant `content/thought`、tool `input/output/raw`、file `before/after`；返回 `bodyRefs`（字段、hash、完整字节数、预览字节数、`refId`）与工具 `snapshotRefs`/文件 `contentRefs`；点“查看完整消息”调 `getTaskSnapshotBody({refId})`，hash 校验后替换本地预览，失败可重试；裁剪不写回持久化，`refId` 用持久化下标 | snapshot 接受字节预算与消息数上限；统一 `refs[]` 契约（`refId`+hash+size+preview）与 `refs.get` 补拉；预览态有明确 UI 语义；服务端只裁剪响应态、不改存储；运行中未落盘内容不生成 ref | P1 |
| **ZCode：replayable 单写者渲染**（A：`single-owner-stream-rendering.md`） | 桌面 `continuous` 消费完整流；手机等 `replayable` 订阅只有发送端渲染正文/工具流 ops，旁观端显示“另一台设备正在发送消息…”；`permission_request`、`elicitation_request`、`task_complete/task_error`、snapshot invalidation 必须对所有在线端可见；断线恢复以 snapshot 对齐；每轮带 `ownerClientId` | 事件分 `delta`（正文，可过滤/批处理）与 `control`（控制/审批/终态，必达）两类；订阅携带 `clientId`/`role`；支持 `ownerClientId` 标注或服务端订阅过滤；重连恢复先 snapshot 后 delta，不重放半截流 | P1 事件分类；P2 按端过滤 |
| **ZCode：多会话任务列表、设备切换与连接态**（A/B：`wide-screen-task-list.md`、`mobile-task-home-design.md` 已废弃） | 手机远控曾做独立任务首页，2026-10 已废弃并与宽屏共用 `ProjectSidebar`；侧栏顶部设备行切换电脑；`reconnecting` 顶部非阻塞浮动提示；手机与桌面选中态分离，手机操作不反向切桌面 tab | `sessions-index` 带 `origin{remote host}`/设备维度；列表客户端可按 `rev` 增量追平；连接/重连是本地 transport 状态，不写业务事件；多端各自选中态只需 `clientId` 本地状态 | P2 |
| **qwen Web Shell：队列 / 插话即时反馈**（B，2026-12 更新；A：`web-shell-composer-performance.md`） | 单条 queued mid-turn 显示 **Send now**，多条显示 **Send all now** + 计数；结构更新绕过节流即时显示；composer 只处理可见范围、补全最多先渲染 50 项、RAF 合并 streaming 通知、document 隐藏时暂停轮询 | `queue.updated` 事件给每条 `{id, state, canSteer}`；`turn.steer` / `queue.run_now` 是即时 ACK 的幂等命令（返回 `accepted_seq`），UI 乐观项与事件按 `commandId` 对齐；列表读接口支持 `notModified`/304 与 revision 保护 | P1 队列事件/命令；P2 UI |
| **多会话工作台功能面**（B：OpenChamber README；A：OpenCode `packages/app`；B：qwen/ZCode） | OpenChamber：Leads、Session Goals、Multi-run/Fusion、Changes Walkthrough、Preview、PWA/Capacitor；OpenCode app：多会话 tabs、虚拟时间线（`@tanstack/solid-virtual`）、PWA、dvh/safe-area/`hover:none`/reduced-motion；ZCode：任务首页/分组 | 功能对应协议对象：`goal` 状态；多 run 的关联组/并行 session；diff `stats` + hunk 按需；artifact/preview 走 ref；leads 走 agent/子会话树；tabs 只需多订阅并存。均为 **P2 可选**，v1 不背 | P2 可选 |
| **qwen / OpenChamber / ZCode：设备配对与认证**（B） | OpenChamber 一次性二维码配对 + 私有 relay + 可随时撤销；ZCode 设备行与 Relay V2 配对；qwen 远程 GitHub/OIDC OAuth、短时 HttpOnly Cookie、identity allowlist、同源图片代理；SSE 断开时对账已接受的权限投票 | `auth`：配对码/二维码 → 设备级 token（可撤销）、短时 Cookie/Bearer（SSE 可用）、能力协商；`commandId`/`clientNonce` 账本保证断线后权限投票重放可对账；不把长期 token 当时通道唯一身份 | P1 认证/账本；P2 设备管理 |
| **Codync / HAPI Addendum 的多端 UX 契约**（B：`agent-bot-design-survey-2026-12`） | Host 拥有逻辑，客户端只渲染/输入/动画/设备能力；“执行器失联”与“任务仍在跑”分开显示；全局 `rev` + `since` 追赶；任务盒/审批队列/看板视图；能力位控制新 UI | 看板视图由 index + 按需详情驱动；`host/executor` 健康状态独立于 task 状态；`since` 追赶与超窗全量回退；capability 未声明时隐藏而不模拟 | P2 |

**补充原型：Orca 与 Pi Roam（2026-12-27 用户追加）**

> **Orca**（`stablyai/orca`，MIT，★216,026，2026-12-27 仍日更）：读 README、`docs/ARCHITECTURE.md`、`docs/GLOSSARY.md` 与
> orca.dev 文档摘要（A/B）。它是运行在桌面、`orcad` headless runtime、SSH host、手机与其它电脑上的 **并行 agent IDE / fleet 控制面**。
> **Pi Roam**（Earendil，`earendil-works/pi` main `fb582c9f` 2027-01-01；最新 release `v1.12.0` 2026-12-25，文档仍自称
> experimental）：2027-01-02 读 `apps/roam/CHANGELOG.md`、`docs/{pi-roam,harness,performance}.md` 与提交记录（A；
> 视作能力/权限/插件模型与 harness 上下文的前瞻原型，不作稳定依赖）。

| 原型 | 特性 / 能力（证据） | 对 grok 的接口 / 视图模型要求 | 阶段 |
|---|---|---|---|
| **Orca：多机 runtime 与客户端拓扑** | 同一 `OrcaRuntimeService` 既嵌在 Electron 也由 `orcad` 独立运行；桌面/CLI/手机/其它电脑都是 RPC 客户端；手机可 LAN 直连 WS 或经 relay；terminal daemon + Rust PTY host 独立于窗口；`execution host id = local \| ssh:<target> \| runtime:<environment>`（A） | 会话/工作区带 `execution_host` 与持久化归属（客户端睡眠任务仍跑）；多机时 relay 只转发帧；终端与窗口进程解耦时按稳定 pane/incarnation 标识（对应 leader/PTY 重连）；单机 v1 先只做 `local`，字段预留 | P3（多机/远端运行时） |
| **Orca：编排看板与 agent 状态汇总** | coordinator 分派 worker（各自 workspace）；Lead / Child work（主代理有子任务在跑不算完成）/ Coordinator / Worker / Lane / Bot；Run inbox、Tasks、Dispatches、decision gates；board lanes（A/B） | `task.*`/`agent.*` 需父子 rollup（lead 完成后仍有 child work 时状态为 working）、decision gate 对象（等同审批/等待输入，带 id 与阻塞原因）、lane/队列归属；看板 lane 由 `attention/phase` 驱动而非客户端推断 | P2（rollup/gate 基础）；P3（完整 orchestration 产品面） |
| **Orca：Needs you / 手机伴侣 / 推送** | “Needs you” 聚合等待问题；手机配对后 agent 需要你时推送，可在聊天里回复并让工作继续；架构里每个 RPC 方法可声明 `callers.phone`，未声明则手机端拒绝调用；云端有 push gateway（A/B） | `attention.reasons` 必须能表示“等输入/等审批/等回答”；设备注册与推送 token、按方法/面的能力列（phone 只可调用白名单 RPC，其余拒绝）；推送载荷只带会话/原因/摘要引用，取正文走认证拉取 | P2（attention/推送载荷）；P3（配对与推送网关） |
| **Orca：diff 行内批注与回传** | Review AI Output：在 diff 精确行上留 note，作为聚焦反馈发回 agent；从 diff 生成 commit/PR，检查失败/PR 评论可发回 agent 修（B） | diff/hunk 视图要有稳定 `file + side + line/range + hunkRef`；新增 `review.annotate`（或 `turn.steer` 带 `annotationRef`）把批注作为当前回合结构化输入，不要求用户复制整段 diff；diff `stats`/hunks 按需获取 | P3（评审闭环） |
| **Orca：Chat 与 Terminal 同会话** | 同一个 agent 对话可在 Chat UI 或原始 CLI 中运行/切换且不丢上下文；Structured session 与 PTY surface 可并存（`surface = chat \| terminal`）（A） | `session` 可挂多个 surface；gateway 会话快照带 `surfaces[]` 与终端引用（`terminalId`），attach 时按 surface 恢复；不强求把 PTY 内容复制进 transcript；ACP 会话与 CLI resume 共用 `session/load` 游标 | P2 元数据预留；P3 终端切换 |
| **Orca：分屏/插件/Design Mode/CLI 对等** | Split Anything（agent/terminal/browser/diff 同屏分栏）；插件目录（主题/编辑器/语言/面板）；Design Mode 点元素复制 HTML/styles/selector 发给 agent；`orca` CLI 能做 UI 全部动作（建 worktree、起 worker、驱动浏览器、排 automation）；automations/triggers（A/B） | 任何 UI 动作都应有对应协议命令（供 CLI/agent 调用，受权限约束）；`context.capture` 类引用（元素 HTML/styles/selector、截图）走 `refs` 而非正文；分屏/插件是 T3 客户端产品层，按需吸收；automation 复用 P2 `schedule.*` | P3（UI/插件/评审/自动化） |
| **Pi Roam：自托管多人 + 层级角色** | 每人一个自托管 Pi（owner 机器，This device）；他人通过邀请加入、可分组；places（Global → workspace → session）与 things（插件种类：文档、指令、SSH 主机、模型登录等）；角色 Viewer/Participant/Editor/Admin/None 授在 place 或 thing 上并向下继承，**Private place 断继承**；每种 thing 有 Read/Write/Use 等 ticks；session 的 agents 是自己 session 的 Editor、对上层最多 Participant（B） | 角色不止 `controller/observer`：协议需预留 `subject(user/group/agent) + scope(place/thing) + role + capabilities[]`；agent/子代理权限 ≤ 发起者且只能操作被授予范围；单用户 v1 可先只发 owner 单角色，但鉴权检查必须在命令处理器按 scope/能力做，别把全局 controller 写死 | P3（多人/邀请/角色；v1 只预留字段） |
| **Pi Roam：places/things 配置继承 + 插件化一切** | 除小基座外全是插件（apps、thing 种类、工具与 prompt、machines、model providers）；`plugin.json` + README/docs；从 npm/git/目录安装并 `plugins.apply` 热加载；place 可 override/disable 上层配置；apps（Home/Coding/插件 app）与 app switcher；结构化 @ 提及 things/files/people；聊天旁并排文件/终端窗格；大多数工具在 code mode 后（B） | 工作区/会话设置要有继承/覆盖/禁用语义（不是全局单层配置）；插件/扩展目录与热加载接口留给 T3 插件层；`turn.submit` 接受结构化 `mentions[]`（thing/file/person ref）而不是纯文本 @；agents 工作机器（This device / SSH / Radius）与 Orca execution host 合流；code mode 与 fork 现有 codemode 对齐 | P3（配置继承/@ mentions 可 P2 小做） |
| **Pi Roam：模型与技能上下文、alpha 边界** | agent 工作在某机器某目录，prompt 携带生效的 instructions/AGENTS.md/skills；模型来自 owner 登录的 providers；Pi Roam 现为 release v1.12.0（main `fb582c9f`，2027-01-01），公告称 fully open source；文档仍自称 experimental（A/C） | 与 fork 现状（AGENTS.md/skills/MCP/codemode）相近，说明本 fork 的上下文层可复用；Pi Roam 只做权限/插件/place 模型与上下文检索的前瞻参考，**不进依赖** | 参考 |
| **Pi Roam：插件契约版本化与依赖解析**（A） | 插件契约按 devDependency 精确版本声明，旧版名以 `PluginManifestV1`/`ControlPluginsV1` 等区分；`requiresFrom` 可依赖 npm/git 分支并带 `atLeast` 版本；缺失依赖在 Install 提示中列 `lacking`；移除被依赖的插件源需显式 `anyway`/确认；宿主用 `useHeld({required:true})`/`useRegistryHold` 管理插件加载态 | 插件/扩展协议带 manifest 契约版本与依赖来源（npm/git + 最低版本），安装/升级/卸载做依赖图校验与二次确认；`lacking` 类错误结构化返回给 UI；T3 插件层按此预留 manifest 字段 | P3 |
| **Pi Roam：七组 per-place 工具集与 agent 管理权限**（A） | 七组 per-place 工具集（Document/Widget/Board/Session/Project/Instructions/MCP server tools）：Global 种子、每工具开关、place 可 override/disable；“Agents in here can change this” 控制 session defaults/AGENTS.md/skills/prompt templates/mcp.json/public address；agent 删除/移动工具集或设置需 Admin（agent 是 session 的 Editor）、不再创建 place 首个工具集/设置、需 `ask_elevation`；place 关闭 “Inherit things” 后不再继承工具与 `placeAtLeast` kind，仅 Agent to agent 受自身 kind 影响 | 工具集与配置按 place 层级继承/覆盖/禁用并逐工具开关；权限判定下沉到命令处理器（Admin/elevation），agent 权限受 session kind 与发起者约束；`ask_elevation` 映射为网关审批/提权事件；设置变更用 CAS/expectedVersion | P3（工具集继承与权限判定 P2 可先预留） |
| **Pi Roam：端口转发、分享/权限菜单与 UI 扩展点**（A） | 机器端口转发入口迁入 Settings，任何能看见开放转发/公开链接的人即可见其状态，端口转发工具开关只控制 agents；`ForwardsOn v2 {workspace,machine}`；Share…/Settings 菜单项按权限显示与排序；插件 UI 扩展点 `RunLine`/`RunHead`/`MessageFoot`/`TabMenuActions`/`WorkspaceChanges`/`Pane.shows`/`pi.download`，路由/地址 API `useRoute()`/`currentAddress()`，`pi:changelog` 供 agent 读取 | 端口转发/公开链接作为机器级资源投影（`workspace/machine` 维度），可见性按权限而非仅工具开关；菜单/操作项由能力位 + 权限驱动；薄前端为插件暴露稳定的行/消息脚/标签页/窗格扩展点与只读地址/路由 API，权限判断留在 daemon | P3 |
| **Pi Roam：PWA/主屏、插件 app 与移动/安全/性能**（A） | 支持 “Add to home screen”/“Open Pi as an app”，iPhone 主屏图标取自登录页（`HOME_SCREEN_PATH`/`HOME_SCREEN_START`/`AddToHomeScreen`）；Android app 迁到 `/pwa/`，插件可注册独立 app `/pwa/x/<plugin>/`，push worker scope；修复 Safari/iOS 滚动/跟随/短消息/输入延迟（`:has()` 性能）；安全修复 session system prompt 不再发给所有 Read 读者（`content` 置空、记 `emptied.chars`），仅 Configure 可见；Windows EPERM 修复、npm 内置 CLI/Mac 安装器、Radius/SSH 远端机器启动即读 AGENTS.md/mcp.json；模型含 Grok 5 Beta | 薄前端 PWA 安装/主屏图标/插件路由与 push scope 规范；移动端滚动与输入性能纳入验收；协议层读权限区分 Read 摘要与 Configure 全文（敏感 system prompt 不随消息快照外发）；远程机器上下文在会话启动时读取并纳入快照 | P2（PWA/权限分级字段预留）/ P3（插件 app、性能） |
| **Pi Roam：harness 上下文（handoff + 历史检索 + code mode 默认）**（A） | 大多数工具默认位于 code mode 之后（namespace 发现 `api(...)`）；`handoff({text})` 开新上下文并保留 transcript；context tools `search`/`read` 按 entry id/cursor/tail 检索上下文边界前原文（关键词 AND、引号/标点短语、`word*` 前缀、limit 默认 10/`searchLimit`、`incomplete` 标记、fork 读继承前缀）；`history` 提示段；脚本输出 40k 截断；模型请求标识为 Pi Roam | 上下文压缩/交接后保留可检索的原始历史（entry id/游标/邻接窗口），历史检索结果标注不完整与只读语义；code mode 作为默认工具面时保留 namespace 发现/权限；与 fork 现有 codemode、`.handoff` 索引和成本评估 D2/D3/D8 对齐 | P2（历史检索语义参考）/ P3 |

**补充原型：Happy（2026-12-27 用户追加）**

> **Happy**（`slopus/happy`，MIT，★25,208，2026-12-27 仍日更）：原 `happy-coder`；原生 iOS（Swift/UIKit）+ Android（Kotlin/Compose）+
> CLI/daemon + server/relay；README 宣称一个 app 编排 Claude/Codex/Grok/Gemini、复用订阅、OpenCode 或任意 ACP agent 可作 harness、
> 端到端加密手机同步、原生多人同看同 steer（B）。读 `docs/{protocol,session-protocol,encryption,realtime-sync-and-rpc,chat-list-scrolling,full-screen-steps,desktop-pairing,permission-resolution,roadmap}.md` 与客户端源码（A）。
> 定位：**不替换 T3 底子**；作为移动聊天渲染、专用会话协议、加密同步、配对/分享/多人/语音等能力的吸收原型。

| 原型（来源 / 等级） | 功能设计 / 移动端渲染优化 | 对 grok-gateway / 视图模型的要求 | 阶段 |
|---|---|---|---|
| **Happy：专用 session protocol（不走 ACP 渲染）**（A：`docs/session-protocol.md`） | 为“在手机/Web 渲染加密 agent 会话”自建 9 类扁平事件流：`text`、`service`、`tool-call-start/end`（含 title/description/args）、`file`（upload-first `ref` + 图片 `width/height/thumbhash`）、`turn-start/end`、`start/stop`；envelope `{id,time,role,turn,subagent,ev}`；子代理可嵌套、父未注册先缓冲 | 佐证领域协议路线（§3.8）：工具调用是一等可见内容；turn/subagent 生命周期字段稳定；附件走 ref、图片带占位元数据即时布局；事件种类少、客户端一个分发器即可；ACP 保留互操作不作主链路 | P1 |
| **Happy：同步 / 加密 / presence 分道**（A：`protocol.md`、`encryption.md`、`realtime-sync-and-rpc.md`、`multi-process.md`） | Socket.IO `/v1/updates` 三种连接 scope：`user-scoped` / `session-scoped` / `machine-scoped`；持久 `update` 带每用户单调 `seq`，`ephemeral` 承载 presence/activity/usage；元数据/状态/access key 带 `expectedVersion` 乐观并发；客户端 E2E（legacy NaCl 或 AES-256-GCM dataKey），服务端只存密文；重连重取；RPC 按注册房间路由 | 网关持久事件 `seq` 与 ephemeral 分道；订阅支持 user/session/machine 作用域；可编辑元数据/配置带 CAS；presence/使用量独立通道；多机/中继可选端到端加密与自托管，push 载荷不带正文 | S1 基础 / S4-5 加密 relay |
| **Happy：移动聊天列表与键盘**（A：`chat-list-scrolling.md`） | 聊天列表用 **inverted 列表**：最新消息在 offset 0（唯一稳定参照点），键盘改变视口高度、历史加载在远端都不推 viewport；替代 `maintainVisibleContentPosition`/FlashList 阈值 latch 的坑；分组展开时在内容上下两端放同高 header（“Hide”）固定锚点，避免被顶出屏幕；自研 near-edge 检测代替易失灵的 `onStartReached/onEndReached` | 移动时间线渲染规范：最新在零偏移/锚定底部、键盘 inset 变化零位移、上滚即退出 follow；分组展开保持 tapped row 位置；不要依赖库的自动滚底阈值或一次性 latch；配合 `events.older` 反向分页保滚动位置 | S2 Web 先验 / S3-4 |
| **Happy：配对、全屏步骤、分享链接**（A：`desktop-pairing.md`、`full-screen-steps.md`、`HappyShareLinks.kt`） | 手机扫桌面 QR：Local / Cloud 两种；direct 配对带 emoji 校验；登录类扫码须桌面确认账号/服务器才授权；**secret 只放在 URL fragment**（不发给 link 站点/日志/崩溃报告），一次性码重放失败；全屏步骤四模板 + 固定锚线（Hero/Form/List/Status），键盘弹出时表单块只移动一次，滚动内容压在顶栏玻璃下；分享链接为 canonical 实例链接（`happy://` 重建），可指向 agent/消息/文件/Space/Folder | 配对/设备认证：单次 + 过期 + 确认，二维码/深链 secret 不进 query/日志/分析，二次使用失败，取消不静默安装；移动 onboarding/pairing 采用固定锚线+键盘只移动一次；分享/深链必须严格解析并重建 canonical 地址（防开放跳转） | S2 规范 / S3-5 配对 / S4-5 分享 |
| **Happy：多人、分享、推送路由、语音、多模型**（A/B：README、`roadmap.md`、`agent-voice-call.md`、`voice-architecture.md`、`plans/generic-acp-runner.md`） | 原生多人：邀请同事/朋友进同一会话，两人同看且都能 steer；分享 sheet 把链接发到聊天/转发；推送 roadmap 按 presence 路由（抑制发起设备、web push、token 带平台/设备/最后活跃）；移动端语音与 agent 通话（`currentSessionId` 路由，上下文静默注入 vs 提示排队批量，含权限请求）；多模型 harness + 订阅复用 + 跨模型子代理 + 通用 ACP runner；权限模式 `default/acceptEdits/bypassPermissions/plan/read-only/safe-yolo/yolo`（sandbox 强制上限） | 可扩展对象：共享会话成员/角色/查看者 presence/操作归属；push token 设备元数据 + 按 presence 路由；语音只作薄输入面（生成 `turn.submit`/steer，不另起状态，提示在 agent 说话时排队）；`subagent.spawn` 可指定 harness/provider（P3）；权限模式词表与 sandbox 上限在网关裁决、客户端仅携带建议值 | 共享/语音/多 harness：S4-5（P3）；推送/权限：S3-5/6 |

**可直接照抄的“移动端显示 / 渲染优化”清单**（由上述原型与源码归纳）：
- **布局**：shell 层决定 compact/medium/expanded（T3 五层；<600pt / 600–720pt / 分栏）；手机单栏 + 底部/抽屉；safe-area 四边；
  分屏设上限（qwen 6）；窄宿主按容器宽度切 drawer（qwen 强制 drawer）；收起侧栏保留计数。
- **列表与时间线**：仅虚拟化视口附近 DOM，同时限制**内存**（只留视口附近完整回合 + live tail，旧回合可丢后按游标重取）；
  子代理显示一行摘要，详情按需进右侧面板；旧历史最新页先画、向前翻页保滚动位置；折叠分组保留上次计数；隐藏时暂停轮询。
  目录查询共享缓存（同请求去重、30s 保留、并发上限 2、revision 防旧包覆盖、失败保留旧页、显式刷新优先）。
  **最新消息固定为锚**（Happy inverted 列表：offset 0 = 最新，键盘/resize/历史加载都不推 viewport）；展开分组在内容上下放同高
  header 固定 tapped row；滚动贴边检测自行计算，不依赖易失灵的 `onStartReached/onEndReached` 或自动滚底 latch。
- **流式**：每帧合并（16ms / RAF）；tab 恢复时对回放事件批量派发，不逐条 reducer（避免 O(E×B)）；replayable 旁观端过滤正文流，
  只显示“另一台设备正在发送消息…”；控制事件始终可见；transport 状态与数据新鲜度分开。
- **字节**：首屏 200KB 软预算；字段级 `preview + ref`；`messageLimit`；索引通道不传 token/正文；附件/上传走独立 HTTP 请求，
  不绑 socket；`refs.get` 带 hash 校验与重试。
- **移动端 CSS/输入**：`viewport-fit=cover` + `env(safe-area-inset-*)`；`dvh`/底部 inset 处理；首帧前 theme-color；
  `interactive-widget=resizes-content` + iOS `visualViewport`；键盘 inset 让输入框上移；`@media (hover:none)` 常显操作；
  `prefers-reduced-motion`；手机 textarea intrinsic sizing；非阻塞重连提示；点击区与底部栏不重叠。
- **反馈**：队列行内 `Send now` / `Send all now` + 计数；发送失败保留草稿与重试入口；乐观提交按 `commandId` 对齐；
  浏览器通知仅在页面可见/后台且当前会话匹配时发，主/分屏去重；推送按设备 presence 路由、抑制发起端（Happy roadmap）。
- **认证与设备**：一次性二维码配对（单次 + 过期 + 确认，可选 emoji 校验）；secret 只进 URL fragment，不进 query/日志/分析或崩溃报告；
  设备级 token 与撤销；OAuth/OIDC + HttpOnly 短时 Cookie；`alwaysOn=false`（常离线笔记本）
  不阻塞其他设备的重连判断（T3 连接运行时）；配对/引导全屏步骤用固定锚线与键盘单次位移（Happy `full-screen-steps`）。

### 2.3 参考实现提炼（协议/架构层：ZCode、T3、Paseo、HAPI）（A/B）

**ZCode（`zai-org/ZCode`，本机 `D:\CODE\ai\zcode`，V4 协议）**：
- CLI 是 conversation 唯一事实源；`ConversationSnapshot`（session 元信息、rows.window、queue、pending interactions、config、usage、goal、background work、control availability）。
- 读路径：订阅 `conversation/<sessionId>`，`subscribe(topic, baseSeq, baseLogEpoch)`；可续接走 `delta(fromSeq,toSeq]`，base 失效走 `snapshot + delta`；
  `topic` 各自持有 seq/logEpoch 与恢复流程（另有 `sessions-index/<workspaceId>`、`workspace-config/<workspaceId>` 两个 conflated topic）。
- 写路径：所有意图 `v4/command`，带稳定 `commandId`、`clientId`、`sessionId`、`baseRevision`/`baseLogEpoch`；ACK =
  `accepted|rejected|stale|duplicate|noop|failed`（只表示裁决，最终状态等带 `sourceCommandId` 的投影回流）；重试复用 `commandId`；
  CLI 用 command inbox 做幂等、epoch、CAS 与 product guard；`commands/query`（≤64 条）用于 ACK 丢失后对账。
- 交付 profile：桌面 `desktop-continuous`，手机 `/remote` `web-remote-replayable`；手机只 attach 既有 Host/CLI，不另起 runtime；
  relay 只做鉴权、配对、心跳、frame 透传，不解析业务。
- 缓冲与恢复：每订阅 buffer `<=500 ops` 且 `<=1 MiB`，超限清空并标记 resync（下次只发最新 snapshot）；单物理帧含信封 `<=1 MiB`；
  大 snapshot 分片（16 MiB / 1024 片）；`toSeq <= localSeq` 丢弃；`fromSeq != localSeq` 发起单一 resync；
  首屏 snapshot 有 200KB 软预算 + `bodyRefs`/`refId` 按需补拉（`docs/web-remote-control/snapshot-byte-budget.md`）。
- 多设备：Relay V2 配对、设备级 token/撤销、心跳与 ACK；阻塞事件（permission/elicitation/terminal/snapshot invalidation）
  必须对同 task 在线订阅者可见；owner/lease/stale-run 只做路由。移动端原“独立任务首页 / 单栏两页 shell”已于 2026-10
  废弃（`mobile-task-home-design.md` 标注；手机与宽屏共用 `ProjectSidebar`），但 replayable 订阅、200KB 字节预算、
  单写者流渲染、390px 宽窄屏回归等约束继续有效（详见 §2.2 与 §6）。

**T3 Code（`pingdotgg/t3code`，读 `docs/internals`）**：
- 架构：Server 拥有 provider 进程/终端/Git/checkpoint/持久状态；`Orchestrator` 无 I/O 地串行裁决命令并产生事件；
  `EventSink` 在同一数据库事务提交 events + projections + command receipts + outbox effects；`EffectWorker` 在提交后执行副作用并回灌命令。
  → **命令 ACK 只代表意图已提交**，不代表副作用完成。
- 事件日志只保留有界回放窗口，投影是事实源；断线恢复用 `cursor = seq + eventLogId`，服务端不认该对就回 snapshot
  （数据库备份恢复会重用序号，所以必须带 `eventLogId`）。
- 订阅：thread shell 有意省略空闲子代理/旧线程，按需通过 family/shelf/search 查询补齐；shell 每行保留自己事件的 sequence；
  thread detail 把订阅生命周期与缓存生命周期分开（最后一个消费者离开即停流，短缓存保留游标）。
- 连接运行时（`packages/client-runtime`）：每环境一个连接 owner；重试唯一 owner、抖动退避、更好路由并行连接后再切；
  移动端后台/恢复用探针替代盲目重连；缓存离线可读但不假装在线，不用旧缓存覆盖新实时数据。
- 移动端 5 层布局（router / workspace shell / feature screens / design system / native），compact/medium/expanded 分栏规则在 shell 层决定。
- 多 Agent：`task` 子代理显示为只读子线程；fork 走 portable handoff 开新会话；peer link 让一台环境的 agent 通过目标 `/mcp`
  以 OAuth 客户端身份操作另一台（`linkOrigin` 围栏 + mode 只可向下取交集 + 幂等键带调用方命名空间）；`T3-Mode-Limit` 传递模式上限。
- Provider 纪律：只声明真实支持的 capability，不模拟缺的权限模式；startupPhase 只来自真实信号；失败副作用不盲目重放。

**Paseo（`getpaseo/paseo`，读 `docs/architecture.md` / `protocol-compatibility.md`）**：
- daemon-owned：Node daemon 管 agent 生命周期、timeline、订阅、终端 worker（独立进程，daemon 重启/崩溃不丢 PTY）、
  directory-sync（项目/工作区/agent 的最新状态 sequence）；WebSocket 消息；`packages/protocol` 是 wire schema 唯一来源。
- 协议兼容契约：双向向后兼容（新字段 optional；不翻 required、不收窄类型；未知键忽略；数组内未知 variant 跳过单条）；
  capability 在 `server_info.features` 声明，不做降级模拟；订阅由客户端 capability 显式持有（重连后恢复，取消即释放）。
- ACP 目录（Grok = `grok agent stdio`）+ 自定义 provider + 插件；多 agent 编排（agent 可创建 worktree、起别的 agent、互发消息）、
  schedule、hub、MCP 工具面、可选自托管 relay。

**HAPI 多端对照（已有文档 `docs-local/agent-bot-design-survey-2026-12/hapi-multi-device-addendum.md`）**：
- 需补进契约的状态机：审批 turn epoch / CAS / 结算幂等（B2）；发送 nonce 账本 + digest mismatch + 退化窗口（B3）；
  全局 rev/since 追赶 + 能力位 + 设备配对逐设备撤权（B7）；终端单写者租约 + 未确认输入不自动重放；host 看门狗。
- 这些结论与 ZCode/T3 的机制一致，可直接沿用到本 fork，不另起响应码。

### 2.4 本 fork 现状对照（A，读码）

| 目标能力 | 现有实现 | 缺口 |
|---|---|---|
| 多客户端 daemon | `grok agent serve`（axum WS + bearer secret，状态跨重连保留，`agent/server.rs`）；`leader`（Unix socket / Windows named pipe，多客户端路由，`leader/server.rs`） | 无 HTTP POST + SSE；无客户端角色（controller/observer）；无设备配对 |
| 会话列表 | ACP `session/list`（分页 `next_cursor`）、`x.ai/session/list`；dashboard roster `x.ai/sessions/list`（`RosterEntry`：activity、session_kind、model/effort、yolo、title、last_turn_summary、resident、last_change、origin）+ 广播 `x.ai/sessions/changed {upserted, removed}` | roster 自述“current-state only；snapshot deferred”；**无 rev/序号、无增量游标、无分页/排序协议**；`RosterActivity` 注释明言缺 background/subagent/scheduler 细分 |
| 会话事件游标 | `_meta.eventId = "{sessionId}-{counter}"`（进程全局原子计数，resume 时按回放 max 重新垫高，`xai-grok-shell-base/src/util/event_id.rs`）；持久化在 `updates.jsonl`；`session/load` 支持 `_meta.cursor` 跳过已见前缀并回放尾部；leader 对 in-flight load 缓冲 live 再按 `event_seq` 去重 | `eventId` 稀疏且跨会话共享计数，**不能做 `seq > local+1 → gap` 规则**；没有统一“快照+增量”投影；生命周期遥测 `events.jsonl`（`xai-grok-session-events`）与 ACP transcript 两套日志不统一 |
| 历史/分页拉取 | `x.ai/session/updates`：`offset/limit`、负数尾部、`turnIndex`、`stream` 分块通知 | 无 `from_seq` 续读语义、无 snapshot 字节预算/`bodyRefs` |
| 审批/多端同步 | ACP 反向请求 `session/request_permission` + `x.ai/ask_user_question|exit_plan_mode|mcp/elicit`；leader 广播共享交互、按 `tool_call_id` 缓存 pending 并在 attach 时重放；first-answer-wins（agent 端 oneshot + `interaction_resolved` 广播） | 落败响应无显式错误码；无 turn epoch / 过期 / 结算幂等；pending 仅内存（设计如此）；无全局审批队列投影 |
| 命令幂等 | 无 `commandId`/`clientNonce` 账本；ACP `session/prompt` 阻塞至回合结束 | 无异步 `turn.submit` ack、无 CAS `baseRevision`、无 `commands/query` 对账 |
| 多会话/多 Agent 查询面 | `x.ai/task/list|kill`（含 `TaskSnapshot`）、`x.ai/subagent/{list_running,get,cancel,message}`、子会话 spawn/finished 通知、`x.ai/workflows/list`、`x.ai/scheduler/*`、`x.ai/session/usage`、`x.ai/session/state`、`x.ai/terminal/*`、`x.ai/git*`、`x.ai/hunk_tracker`、`x.ai/rewind/*`、`x.ai/fs_notify`、`x.ai/interject` | 散落为按需查询，**没有面向看板的聚合快照/增量事件**；无父子会话树投影接口；调度 Tier B（`grok schedule`）状态未进会话协议 |
| 多会话/多 Agent 写操作 | `send_subagent_message`（queue/steer）、`xai-prompt-queue`、`xai-interjection-core`、`xai-message-delivery-core`、interjection、worktree/fork/rewind、background tasks | 缺统一命令面 + 幂等入账；缺跨端可调用的 spawn/kill/steer 协议命令（现在很多是模型工具） |
| 传输 | stdio / WS（serve）/ 本地 IPC（leader）/ WS relay（headless） | 无 HTTP POST RPC + SSE（WebUI/PWA 取向）；无 ConnectRPC（不建议加） |
| 多机 | `active_sessions.json`；roster `origin: Remote{host}` 已预留 | 无跨机 hub/relay 协议；workspace daemon 是另一套本地服务 |
| 事件总线 | `xai_acp_lib` gateway（`AcpAgentGatewayReceiver/Sender`）是 ACP 出站咽喉；`leader/server.rs` 做独立解析/路由 | 没有单一“seq 铸造 + 统一 envelope 映射”层 |

---

## 3. 最适宜的改造途径（推荐方案）

### 3.1 总原则

1. **ACP 保持为基线**：`grok agent stdio|serve`、leader 内部协议、现有 TUI/IDE 客户端全部不动；
   新协议以 **网关（facade）** 形态出现，消费同一 runtime/事件流，不维护第二份 conversation 状态。
2. **单一事件咽喉**：所有对外事件（ACP `session/update` + `x.ai/*` 通知 + 生命周期）在 session actor 出站处（或 leader gateway）
   汇入一条总线，由总线**统一分配 dense `seq`**、映射为统一 envelope、写入回放缓冲/落盘。
3. **事件溯源 + 快照**：任何客户端都可按 `(seq, logEpoch)` 续接增量；失效/超窗回落完整 snapshot；
   快照与回放同源（`updates.jsonl` + 内存 live buffer + pending interactions），不建第二份 transcript 存储。
4. **命令入账**：写命令带 `commandId`（幂等）与可选 `baseRevision`（CAS），ACK 只表示“已接受/裁决”，
   最终状态以投影事件回流为准；账本有界并暴露退化窗口。
5. **fork 自有新增放新 crate**：建议 `crates/codegen/xai-grok-gateway`（或 shell 内新模块），复用 `xai-grok-shell` 公开类型与
   `MvpAgent`/leader client；`xai-acp-lib`、`xai-grok-shell` 只做最小接线（记 `docs-local/PATCHES.md`），降低上游同步成本。
6. **薄前端 + daemon 专用协议**：前端只做渲染、输入、临时视图缓存与乐观项；会话/队列/审批/任务/索引/预算裁剪均由 daemon 侧网关产出。
   P0 让 T3 / Paseo / HAPI 直接走 ACP 过渡；P1 起 WebUI / 移动 / mygo / nsgo / 自研 GUI / CLI 统一消费 `grok-gateway` 领域协议
   （网关同时保留 ACP 互操作面；传输见 §3.2），T3 子集只作可替换的薄渲染壳原型（§3.6、§3.8）。

### 3.2 目标架构

```text
跨端前端
  ├─ P0 现成：Paseo / T3 Code / HAPI（ACP over stdio 子进程，或 WS）
  ├─ P1 WebUI/PWA：HTTP POST /v1/rpc/{method} + GET /v1/sessions/{id}/events (SSE, Last-Event-ID)
  └─ P1 GUI/CLI：JSON-RPC 2.0 over WS / stdio（notification = session.event）
        │
grok-gateway（新 crate；进程内嵌或独立 `grok gateway` 子命令）
  ├─ Command handler：commandId 幂等账本 + CAS(baseRevision) + 路由到 ACP/x.ai/leader
  ├─ Event bus：出站事件 → 统一 envelope（dense seq, logEpoch）→ 回放缓冲/持久化 → 订阅扇出
  ├─ Projections：session topic（对话）、sessions-index（看板 roster）、tasks/agents/usage 增量
  ├─ Approval 状态机：pending 表 + turn epoch + first-answer-wins + 显式冲突错误 + resolved 广播
  └─ Transport adapters：WS JSON-RPC / HTTP+SSE / (可选) stdio & relay；认证/会话角色
        │  同进程共享 gateway / leader IPC
现有 runtime（不改状态机）
  ├─ MvpAgent（session actor / ACP + x.ai/* 扩展 / pending_interaction / events）
  ├─ leader（多客户端路由、session_subscribers、interaction cache、eventId 缓冲）
  └─ 存储：updates.jsonl（回放源）、session summary、scheduler 台账、worktree……
```

### 3.3 分期路线

#### P0：跨端先通（不改协议，约 1～2 天 + 最小补丁）

- 并行冒烟 Paseo（`grok agent stdio` 目录项/自定义 provider）与 T3 Code（Local ACP command 指到 `grok2.exe`），
  按 §1.3 过验收；HAPI 作为 AGPL 备选。
- 补丁面预计只有：`_x.ai/*` 统一别名（如 HAPI 需要）、必要的 `PromptResponse.usage` 每轮计数校验、Windows 启动细节。
- 产出：能用手机/浏览器控制本机 grok2 会话（看流、审批、续聊、断线恢复）。**跨端目标在此阶段已交付**。

#### P1：协议内核（约 2～4 周，新 crate）

1. **统一事件总线与 envelope**
   - `session/spawn` 时建立会话 topic；出站 ACP 通知与 `x.ai/*` 通知在同一咽喉处分配 dense `seq`（每会话从 1 递增，`logEpoch` 随进程/恢复递增），
     envelope 沿用草案字段：`{event_id, session_id, seq, ts, type, payload}`，并带 `log_epoch`。
   - `event_id` 可继续使用现有 `{sessionId}-{counter}`（客户端去重），`seq` 为新增 dense 锚点；二者并存避免动 `updates.jsonl` 现有格式。
   - 事件类型映射：`text.delta ← agent_message_chunk`、`thinking.delta ← agent_thought_chunk`、`tool.call.start/output/end ← tool_call/tool_call_update`
     （大输出走引用）、`turn.started/completed`、`session.state_changed`、`approval.required/resolved`、
     `queue.updated`、`agent.*`、`task.*`（后续 P2 再加细分）。
   - 回放缓冲按订阅/会话有界（参照 ZCode：`<=500 ops && <=1 MiB`，超限清空并标记 resync），服务端总缓冲按会话 LRU。
2. **快照与游标**
   - `session.attach(session_id, last_seq?, log_epoch?, messageLimit?, byteBudget?)`：`log_epoch` 不符或缺口超窗 → 发 snapshot（当前消息/工具/队列/pending approvals/会话状态）；
     缺口在窗内 → 按序补发 `(last_seq, latest_seq]` 再切实时流。
   - snapshot 源：现有 `session/load` 回放（rewind 过滤）+ live buffer 去重（`eventId`）+ pending_interaction 快照；不新建 transcript。
   - **移动端首屏预算（§2.2）**：snapshot 默认 `messageLimit=10`、软预算 `200KB`；超预算只裁剪响应态（assistant `content/thought`、tool
     `input/output/raw`、file `before/after`），返回 `refs[]`（字段、hash、完整字节、预览字节、`refId`，`refId` 取持久化下标）；客户端用
     `refs.get({refId})` 带 hash 校验补拉；运行中未落盘内容不生成 ref。
   - `events.pull(session_id, from_seq, limit)` → 复用 `x.ai/session/updates` 的读取逻辑，按 `seq` 切片（改造 `session_updates.rs` 或其上层）。
   - **旧历史反向分页**：`events.older(session_id, before_seq|before_record_id, limit)` 最新页先画、向前翻页保滚动位置，并兼容 opaque cursor 兜底。
   - 断线自动恢复语义按客户端区分：桌面/本地 `continuous`（流式续接），Web/移动 `replayable`（缺口→resync/snapshot），与 ZCode 一致。
3. **命令与幂等**
   - `commandId`（客户端生成/重试复用）+ 可选 `baseRevision`（队列/编辑类命令）→ 内存+落盘有界账本（如 256 条/会话，暴露 eviction horizon）；
     同 key 同 canonical digest = 幂等 no-op/coalesce；不同 digest → `digest_mismatch`。
   - 方法集：`session.create|attach|list|rename|fork`、`turn.submit`（**立即返回** `{turn_id, accepted_seq}`；
     内部走现有 async `session/prompt`/prompt queue）、`turn.cancel`、`turn.steer`、`queue.run_now`（单条 “Send now”）、
     `queue.run_all`（多条 “Send all now”）、`events.pull|older`、`refs.get`、`approval.respond`、
     以及 P2 的 `task.*`/`subagent.*`/`workflow.*`。
   - 复用现有队列语义：`xai-prompt-queue`（combine）、`xai-interjection-core`（steer）、`xai-message-delivery-core`；
     不重造队列。队列变化发 `queue.updated`（每条 `{id, state, canSteer}`），UI 乐观项与事件按 `commandId` 对齐。
4. **多端审批状态机**
   - 审批键 = `tool_call_id`（现有 pending 表键 + transcript 稳定键）；`approval_id` 可由 `session_id + tool_call_id` 派生。
   - 广播 `approval.required`（含 `turn_id`/`turn_epoch`、risk/action/args、`expires_at`）；首个 `approval.respond` 原子结算并广播
     `approval.resolved`（含 `resolved_by`）；后续响应返回显式 `APPROVAL_ALREADY_RESOLVED`（带胜者与当前状态）。
   - 接入 B2 语义：新用户消息/steer 使上一轮 pending 过期（`expired`）；`always` 授权只覆盖之后的新请求；
     结算记录有界 LRU 让旧卡重点击返回 `gone/settled`；TTL 小于工具超时。
   - 复用 `session/pending_interaction.rs` 的 `PendingInteractions` 与 `interaction_resolved` 广播；leader 的 attach 重放逻辑保留。
5. **传输与认证**
   - WS JSON-RPC（`session.event` notification；request/response 关联 `id`）；HTTP `POST /v1/rpc/{method}` + `GET /v1/sessions/{id}/events`（SSE，
     `id: <seq>`、`event: <type>`、`data: <envelope>`，支持 `Last-Event-ID`；配合 `log_epoch` 查询参数）。
   - 默认 `127.0.0.1`；bearer secret 复用 `--secret` 模式；WebUI 跨源需显式配置 allowlist/CSRF 策略；不默认开 LAN。
   - 角色：`controller`（可发命令）/`observer`（只订阅）；连接携带 `client_id`/`role`/capabilities（含是否支持 v2 能力位）。
   - 事件分 `delta`（正文/工具流，可批处理、可按 `ownerClientId` 给 replayable 旁观端过滤）与 `control`
     （permission/elicitation、turn 终态、snapshot invalidation，必须对所有在线订阅者可见）；每帧 ≤1MiB。
   - 认证在 P1 只需本机 token；设备配对码、设备级 token/撤销、OAuth/OIDC + HttpOnly 短时 Cookie 留到 P2（多机时）。
6. **多端看板基础（为 P2 铺路，可同批做）**
   - `sessions-index` topic：把现有 `x.ai/sessions/changed` 升级为带 `rev` 的增量流（`{rev, upserted, removed}` + `x.ai/sessions/list` 全量带 `rev`）；
     补齐 `RosterActivity` 的细分（working/waiting_approval/waiting_input/error/background/subagent/scheduler）与等待原因字段；
     增加 `attention{rank, reasons[]}`（阻塞 > 待审批/待输入 > 失败 > 进行中；去重原因）、`inFlight`、按 workspace 的计数 + `truncated`、
     `pin/archived`、`schedule{nextRunAt, lastRunAt, failed}`、`hiddenUntilFirstRun`，并预留多机 `origin: remote{host}`。
     折叠/不可见即可退订；索引通道只发状态变化，不混入 token 正文。
   - 统一 `session snapshot` 结构（P2 填充）：`session{status, model, effort, mode, usage, goal, queue}`、
     `pendingApprovals[]`、`tasks{background[], scheduler[]}`、`agents{tree}`、`terminals[]`、`filesChanged[]`。
   - 列表读接口带 `revision`/`notModified`（条件请求）语义：客户端目录查询共享缓存、并发上限、旧响应不得覆盖新状态。

#### P2：ADE 看板与多会话 / 多 Agent 协作（约 3～6 周）

> 本阶段直接按 §2.2 的“原型 → 协议/视图模型要求”表实现；看板是 `sessions-index` + 按需快照/详情，不是把全部 transcript 塞进列表。

1. **看板数据面（只读投影）**
   - 跨会话看板：基于升级后的 sessions-index + `x.ai/task/list`、`x.ai/subagent/list_running`、`x.ai/workflows/list`、
     `x.ai/scheduler/*`、`x.ai/session/usage`、`x.ai/session/state`、`x.ai/terminal/*`、`x.ai/git`/`hunk_tracker`，聚合为
     “项目/工作区 → 会话 → 任务/子代理/待审批”的树；按需拉取详情，列表只带摘要（参照 T3 shell 的部分快照 + 按需补齐，
     ZCode `sessions-index` + `tasks-index`）。
   - **排序与计数照抄 qwen triage console / workspace overview**：`attention.rank` 排序（阻塞 > 待审批/待输入 > 失败 > 运行中），
     workspace/分组头部给 waiting / in-flight / total 计数与 `truncated`；折叠行保留上次计数、不继续查；Live Monitor Wall
     场景下 12–20+ 会话只靠 index 增量刷新。
   - **调度展示字段照抄 qwen 定时任务会话规则**：未首次运行调度的会话在普通列表/看板默认隐藏（`hiddenUntilFirstRun`），任务卡可按
     `scheduleId` 打开；调度行显示 `nextRunAt/lastRunAt/failed`，`run_now` 后以事件更新。
   - 后端做事件合并/去抖：沉默的会话不必逐 token 推到看板；看板订阅只收 `rev` 增量与状态变化，避免把流式 token 塞进索引通道。
   - 快照字节预算与引用：首屏 200KB 软预算、`messageLimit`、字段级 preview、`refs[]`/`refs.get`；旧历史 `events.older` 反向分页
     （latest-first、保滚动位置）；子代理在父 transcript 只留一行摘要，打开面板时 `subagent.get` 拉全量（参照 qwen bounded
     transcript + ZCode `bodyRefs`）。
   - **ADE 多视图由同一投影派生（§3.8、S3-8）**：**Inbox 收件箱** = `attention.rank/reasons[]` + 待审批/提问/阻塞/失败/刚完成项
     （`inbox.query`/`inbox.updated` 轻投影，可批量审批/重试/归档）；**泳道看板** = lanes（agent/worker/workflow/workspace）×
     columns（phase/状态）+ 卡片父子 rollup/decision gates，拖拽只映射真实命令（`approval.respond`/`queue.run_now`/`task.kill`/
     `subagent.spawn`）；视图列/筛选/排序可保存，与列表共用 `sessions-index`/`task.*`/`approval.*`/`subagent.*`，后端不建第二套状态。
2. **多 Agent 协作命令面**
   - 把模型工具能力提升为协议命令（供看板/手机直接操作）：`subagent.spawn`（可带 prompt/agent 类型/worktree）、
     `subagent.message`（queue/steer）、`subagent.cancel`、`task.kill`、`workflow.list|pause|resume|stop`、`schedule.list|run_now|pause`。
   - 父子会话路由：子会话事件按父会话订阅者扇出（leader 已有 `child_sessions`/`session_subscribers` 重父化逻辑），
     看板可按树聚合；子代理审批默认回父会话审批队列并在事件里带 `parent_session_id`/`origin`。
   - 任务/工作流投影：把 `background_tasks` 快照、`task_backgrounded/task_completed` 通知、workflow 运行态统一成 `task.*`/
     `workflow.*` 事件；带 `quiet_origin`（后台/自动化来源）便于移动端降噪；看板区分“执行器失联”与“任务仍在跑”（Codync
     watchdog / HAPI addendum），两者状态位分开。
   - 复用而非重写：`xai-workflow`、`xai-fast-worktree`、`xai-grok-tools`（task/scheduler/send_subagent_message）、
     `xai-message-delivery-core`、`xai-interjection-core`、`xai-prompt-queue`。
   - 队列/插话命令与事件：`queue.updated {items:[{id,state,canSteer}]}` + `queue.run_now` / `queue.run_all`（单条 Send now / 多条
     Send all now + 计数），立即 ACK，按 `commandId` 对齐乐观项（qwen Web Shell / crush AcceptedRun）。
3. **多机 / 远程（可选，按需）**
   - 单机 daemon 先做（Paseo/T3 已验证的单 host + 客户端模型）；跨机沿用“relay 只透传、不持有业务状态”，
     设备配对（二维码/一次性码）+ 每设备 token/撤销 + 心跳；不做多租户。
   - 认证补充：OAuth/OIDC 可选 + 短时 HttpOnly Cookie（SSE 可用）+ allowlist（qwen）；一次性二维码配对 + 单次/过期/确认 +
     secret 仅 URL fragment（Happy）+ 私有 relay + 撤销（OpenChamber）；设备行切换与 `origin`（ZCode）；push token 带设备元数据，
     按 presence 路由并抑制发起端（Happy roadmap）。
   - 参照 T3 peer link（`linkOrigin` 围栏、mode 上限向下取交集、幂等键命名空间）与 ZCode relay V2（`rpc-frame` 分片/ACK）。
4. **移动端体验（裁剪底子或自研 UI 共用；照 §2.2 清单验收）**
   - 任务首页/侧栏：状态分组（待处理/运行中/完成/失败）+ attention 排序 + 计数；设备行切换其他机器；`reconnecting` 非阻塞提示。
   - 会话页：latest-first 首屏 ≤200KB；向上滚动 `events.older` 补历史并保 viewport；子代理行点开按需拉详情；视口外回合可丢内存；
     最新消息锚定（offset 0 / inverted，Happy）、键盘与 resize 不跳、展开分组双端 header 固定锚点、自研 near-edge 滚动检测。
   - 断线恢复先取事件缺口再补消息；replayable 旁观端在他人发送时显示占位而不重复渲染正文流；不自动重放不确定操作；
     队列行内 `Send now` / `Send all now`；审批跨端 first-writer-wins 并回显 resolved；终端单写者租约与占用提示。
   - 视觉/交互：五层移动布局断点（T3）、safe-area + dvh + 键盘 inset、`@media(hover:none)` 常显操作、首帧前 theme-color。

#### P3：T3 Code 裁剪薄渲染壳 + 吸收体验改善（2026-12-27 已拍板；协议在 daemon，§3.8；与 P1 后半并行，详见 §3.6 / §3.7）

- **基座 = T3 Code 子集**（MIT）：fork 后裁掉账号（Clerk/T3 Connect）、托管 relay、issue tracker、office、语音、GitHub/GitLab、
  SSH/Tailscale、桌面壳；保留 `apps/web`、`apps/mobile`、`packages/client-runtime`、`contracts` 子集、UI/主题/i18n、时间线虚拟化、
  composer、审批、diff；传输适配到 grok-gateway（`session shell ← sessions-index`、`thread detail ← snapshot/delta + refs`、
  `commands ← commandId + ACK`、`approvals ← approval.respond`、`tasks/agents ← task.*/agent.*`）。
- **薄前端边界**：T3 子集只保留渲染/交互/通用传输缓存；不放 conversation/队列/审批/任务状态机与 provider 适配器（§3.8）；
  列表 / Inbox / 泳道看板都是可切换的薄视图，共用 gateway 投影。
- **体验吸收而不是换底子**：Paseo（原生移动交互：列表/底部 sheet/原生 markdown/键盘手势/自定义 ACP provider 交互）、
  qwen Web Shell（移动安全区与键盘、队列 Send now / Send all now、bounded transcript、最新页反向分页、triage/attention）、
  ZCode（200KB 预算 + refs 补拉、replayable 单写者占位、设备行、非阻塞重连）、OpenChamber（QR 配对/撤销、Goals/Leads 等
  P3 产品面）、OpenCode（PWA/虚拟时间线基准）、Codync/HAPI（执行器失联 vs 任务运行分离）、Happy（inverted 列表/键盘锚定、
  配对 fragment 秘密/emoji 校验、E2E 同步/presence、多人同看同 steer、语音、多模型 harness）逐条并入 §3.6 吸收表 A1–A18。
- **不作基座**：OpenChamber（需 OpenCode API 兼容层）、qwen web-shell（20k 行 `App.tsx` 单体 + qwen daemon SDK）、OpenCode app
  （SolidJS + OpenCode 同步层、无原生移动壳）、ZCode（RPC/bridge 重耦合）、Happy（原生 Swift/Kotlin 双栈 + 自有 E2E server/relay，
  无共享移动 TS 层）；继续作为功能、布局、协议、渲染优化参考（§2.2）。
- 裁剪分支保留上游基线 commit 与抽取清单（`docs-local/cross-device-protocol-2026-12/ui-fork.md`），保留 MIT 版权/NOTICE；
  不做双写同步，P0 可直接用未裁剪 T3 走 ACP 以提前拿反馈。
- 若后续想试 OpenChamber/pi-web 某套 UX，可在 P1 网关之上另写适配前端，不再做后端兼容层。

### 3.4 对原始协议草案的逐条修订建议

| 草案条目 | 建议 | 原因（对照现状/参照） |
|---|---|---|
| `seq` 每会话从 1 严格递增，缺口 `seq > local+1` 即 `events.pull` | **由网关统一铸造 dense seq**；客户端仍可用 `eventId` 去重；游标携带 `(seq, logEpoch)`；缺口/epoch 不符直接 snapshot | 现有 `eventId` 是进程全局稀疏计数（`{sid}-{counter}`），没有连续 +1，也不能区分“数据库/进程世代”；ZCode 用 `seq+logEpoch`，T3 用 `seq+eventLogId` |
| `session.attach` 按缺口大小决定回放或快照 | 保留，但明确阈值（如 500 条/1MiB）；快照带 `messageLimit`/`byteBudget` 与 `refs[]`，包含“当前消息/队列/pending 审批/会话状态”，不承诺已死进程的 pending | 现有 `session/load` + `_meta.cursor` 已实现“游标命中→尾部、未命中→全量回放”；pending interaction 从不落盘（`pending_interaction.rs`），重启即随 turn 消失；qwen/ZCode 长会话首屏实测需预算裁剪 |
| `approval.respond` 返回显式冲突 | 保留并补齐：`APPROVAL_ALREADY_RESOLVED`（带 `resolved_by`/状态）、`APPROVAL_EXPIRED`/`gone`；加 `turn_epoch`、`expires_at` | leader 现在是“广播 + 第一回答命中 oneshot”，落败方无错误码；缺 epoch/过期（见 B2 调研） |
| `turn.submit` 立即返回 | 保留；返回值加 `accepted_seq`（投影里可见接受的 turn）与 `idempotency_key` 去重语义 | ACP `session/prompt` 阻塞到回合结束，HTTP+SSE 下会挂住 POST |
| 写操作 `idempotency_key` | 保留；实现为 `commandId` 账本（有界 + 退化窗口 + digest mismatch），并复用客户端 ACK 丢失后的 `commands/query` 对账 | ZCode/T3/Grok Bot B3 均为这套；只靠内存去重跨重启不可靠 |
| 事件类型（AG-UI 五类） | 保留五类 + 增加 `queue.updated`、`session.state_changed`、`agent.*`、`task.*`、`workflow.*`、`schedule.*`、`usage.updated` | 看板与多 agent 协作需要这些域；生命周期可复用 `xai-grok-session-events` 的分类 |
| 传输：UDS/Named Pipe JSON-RPC + HTTP/SSE + ConnectRPC | WS/stdio JSON-RPC + HTTP POST/SSE 即可；**不引入 ConnectRPC**；本地 IPC 已有 leader（UDS/named pipe） | 避免为多语言客户端额外拉 protobuf 栈；现有 JS/TS 客户端生态都是 JSON |
| `approval_id` 独立主键 | 用 `tool_call_id` 作稳定键（`approval_id` 可派生） | pending 表与 transcript 都以 `tool_call_id` 关联；新 id 会破坏回放/重连对齐 |
| 多端 `role`（controller/observer） | 保留；另加能力位（capabilities）与设备 token；终端输入单写者租约 | 参照 T3/Paseo/ZCode；审批 first-writer-wins 之外，终端写入需 lease |
| 事件中包含大内容（tool output 等） | 统一走 `refId`/按需补拉；单物理帧 ≤1MiB；慢消费者超窗即 resync | ZCode 实测：大 snapshot/大消息是移动端首屏主要瓶颈；OpenCode SSE 直接断流是反例 |
| 历史只有“向前/从头”分页 | 增加 `events.older` 反向游标（latest-first 首屏、`beforeRecordId` 边界、opaque cursor 兜底、保 viewport）；子代理全量走 `subagent.get` | qwen Web Shell history pagination / bounded transcript；T3 shell 部分快照按需补齐 |
| 正文 delta 与控制事件同流同语义 | 事件分 `delta`（可批处理/可按 `ownerClientId` 过滤）与 `control`（审批/选择/终态/snapshot invalidation 必达）；订阅带 `clientId`/`role` | ZCode `single-owner-stream-rendering`；qwen SSE 恢复按帧批处理 |
| 会话列表无增量 rev / 排序依据 | `sessions-index` 带 `rev`、`attention{rank,reasons[]}`、`inFlight`、计数 + `truncated`、`schedule{nextRunAt,lastRunAt,failed}`、`hiddenUntilFirstRun`、`pin/archived`；读接口支持 `notModified` | qwen triage console / workspace overview / 定时任务展示；ZCode wide-screen task list |
| 队列无事件、无立即反馈 | `queue.updated`（items `{id,state,canSteer}`）+ `queue.run_now` / `queue.run_all` 立即 ACK；UI 乐观项按 `commandId` 对齐 | qwen `Send now` / `Send all now` + 计数；crush prompt queue / AcceptedRun |
| 多端只认单一 bearer token | 设备配对码/二维码 → 设备级 token 与撤销；可选 OAuth/OIDC + 短时 HttpOnly Cookie；断线后权限投票用账本对账 | OpenChamber QR/Private Relay；ZCode relay v2 pairing；qwen OAuth/OIDC 与 SSE 断开对账 |
| 重连/离线状态混入业务事件 | transport 状态单独暴露（重连提示本地派生）；缓存离线可读、不冒充在线、不用旧缓存覆盖新事件；`alwaysOn:false` 不阻塞其他环境判断 | T3 `09_connection-runtime`；ZCode 顶部非阻塞重连提示；OpenCode SSE volatile 反例 |

### 3.5 代码落点（建议，具体命名可调）

| 位置 | 改动 | 同步面/风险 |
|---|---|---|
| **新 crate** `crates/codegen/xai-grok-gateway` | 事件总线、envelope、seq/logEpoch、snapshot/attach/pull、命令账本、审批状态机、HTTP+SSE/WS 适配、sessions-index、投影 | fork 自有，无上游冲突；依赖 `xai-grok-shell` 公开面 |
| `xai-grok-shell/src/agent/mvp_agent/acp_agent.rs` | 扩展分发统一 `_x.ai/*` 别名；必要时在 initialize 声明网关能力位；确认 `PromptResponse.usage` 每轮计数 | 同步面，记 `PATCHES.md`（别名补丁同类于现有 `_x.ai/session/update`） |
| `xai-grok-shell/src/agent/roster.rs` | `RosterEntry` 增补细分 activity / 等待原因 / rev 字段；`sessions/changed` 升级增量 | 同步面小改；现有字段保持兼容 |
| `xai-grok-shell/src/leader/server.rs` | 复用订阅/重放/交互缓存；如按网关方式接 leader，补 rev/since 或把网关放到 agent 侧 | 同步面，尽量只读复用 |
| `xai-grok-shell/src/session/pending_interaction.rs` | 可选：输出 turn_epoch/过期/结算结果给网关；保留 `interaction_resolved` 广播 | 同步面小改 |
| `xai-grok-shell/src/session/acp_session_impl/updates.rs` + `xai-grok-shell-base/src/util/event_id.rs` | 仅在选择“落盘 dense seq”方案时动；否则网关内存+回放缓冲独立维护 | 同步面；建议先不动，用网关侧 log.jsonl（如需跨重启续接） |
| `xai-grok-shell/src/extensions/session_updates.rs` | 增加按 `seq`/游标的读取接口（或由网关复用其读取逻辑） | 复用为主 |
| `xai-grok-shell/src/tools/notification_bridge.rs` / session actor 出站 | 网关总线挂接点（若网关与 agent 同进程） | 需确认单一咽喉：`MvpAgent` gateway sender 层 |
| `xai-grok-shell/src/agent/server.rs` | 保留为 ACP WS；如网关独立进程，可复用其认证/监听模式 | 轻 |

> 同步面策略：优先把逻辑放进新 crate；对 shell 只做“挂接点 + 别名 + 小字段”，全部登记 `PATCHES.md`。

### 3.6 T3 Code 裁剪薄前端原型与体验吸收清单（2026-12-27 已拍板；协议与职责见 §3.8）

**定位**：T3 子集是可选、可替换的**薄渲染壳原型**（Web/移动 UI + 通用传输/缓存库）；协议与业务语义在 daemon 侧 `grok-gateway`。
下列裁剪/删除清单对任何自研薄前端同样适用。

**基线工作包（在 T3 fork 内落地，目录名以届时 pin 的 commit 为准）**
- **保留**：`apps/web`（先行）、`apps/mobile`（第二阶段）、`packages/client-runtime`、`packages/contracts` 子集、UI/主题/i18n、
  session/thread shell、时间线虚拟化、composer/队列、审批卡、diff 查看器、可选终端、设置（模型/权限/主题）。
- **首轮删除 / 后置**：Clerk/T3 Connect 账号与托管 relay、Linear/Jira issue tracker、Office/PDF、语音、GitHub/GitLab 集成、
  SSH/Tailscale 多环境、Electron 桌面壳；provider 适配器只保留通用 ACP（Grok 走 Local ACP command 指 `grok2 agent stdio`）。
- **接口对接**：`session shell ← sessions-index`、`thread detail ← snapshot/delta + refs`、`commands ← commandId + ACK`、
  `approvals ← approval.respond`、`tasks/agents ← task.*/agent.*`；沿用 T3 `client-runtime` 作唯一重试 owner。
- **许可与记录**：保留 T3 MIT 版权/NOTICE；pin commit + 裁剪清单写 `docs-local/cross-device-protocol-2026-12/ui-fork.md`（待建）；
  上游不做双写同步。

**体验吸收表**（Paseo 为第一吸收源，其余按 §2.2 原型）

| # | 来源原型（等级） | 吸收的交互 / 体验改善 | 落到 T3 的哪里 | 依赖的网关能力 | 阶段 / 优先级 |
|---|---|---|---|---|---|
| A1 | **Paseo**（A/B） | 原生移动交互：`@legendapp/list` 高性能列表、底部 sheet 承载 composer/审批/选择、原生 enriched markdown（长按选择/代码块复制）、硬件键盘与手势、拖拽排序 | `apps/mobile` 列表/时间线/审批 sheet、markdown 组件；Web 端沿用 T3 组件 | 无（本地 UI） | S2 起 / P1–P2 |
| A2 | **qwen Web Shell**（A） | 移动安全区与键盘：`viewport-fit=cover`、`env(safe-area-inset-*)`、`dvh`、`interactive-widget=resizes-content` + `visualViewport`、首帧前 theme-color、窄容器强制 drawer；分屏上限 6 | `apps/web` 移动样式与壳层；`apps/mobile` 键盘/安全区核对 | 无 | S2 / P1 |
| A3 | **qwen Web Shell**（B/A） | 队列即时反馈：queued 行内 `Send now` / `Send all now` + 计数、结构更新绕过节流、乐观项按 `commandId` 对齐 | T3 composer queue UI | `queue.updated` + `queue.run_now|run_all` + ACK `accepted_seq`（S1-3） | S2 / P1 |
| A4 | **qwen Web Shell**（A） | 长会话：视口外回合可丢（bounded transcript）、子代理一行摘要 + 右栏按需详情、最新页先画 + `beforeRecordId` 反向分页保滚动位置、RAF 合并 + 恢复批量派发 | T3 timeline/虚拟化、子代理/侧栏面板、runtime 批处理边界 | snapshot `messageLimit/byteBudget/refs`、`events.older`、`subagent.get`（S1-2/S3-3） | S2 基础 / S3 完整；P1–P2 |
| A5 | **ZCode**（A） | 200KB 首屏软预算 + 字段级 preview + `bodyRefs` + “查看完整消息”按 ref 补拉（hash 校验/重试/预览态复制禁用） | T3 snapshot 合并器、消息/工具/文件组件 | S1-2 `refs[]` / `refs.get` | S2 / P1 |
| A6 | **ZCode**（A） | replayable 单写者流渲染：旁观端只显示“另一台设备正在发送消息…”，控制事件必达，最终以 snapshot 对齐 | T3 client-runtime 订阅过滤 + 会话占位态 | S1-5/6 `ownerClientId` + delta/control 分类 + 每端 `clientId` | S3 / P2 |
| A7 | **ZCode**（B/A） | 顶部非阻塞重连提示、设备行切换、手机与桌面选中态分离 | T3 mobile shell / sidebar / transport 状态条 | S1-5 transport 状态；S3-5 设备（跨机时） | S2 提示 / S3 设备；P1–P2 |
| A8 | **qwen Web Shell**（B） | triage console 排序（阻塞/待审批/待输入/失败）、workspace 计数 `N+`、Live Monitor Wall / 子会话 fleet 面板 | T3 session/sidebar 分组与筛选；fleet 面板（看板页） | S1-6 + S3-1 sessions-index `attention/inFlight/truncated/fleet` | S3；P2（wall 后置 P3） |
| A9 | **Paseo**（A/B） | 自定义 ACP provider 表单/目录、插件式入口、多 agent 编排与 schedule 的简洁入口 | T3 设置/Providers、扩展入口 | P0 现有 ACP；P2 后端新增 list/configure 能力 | S2 表单 / S4 生态；P2–P3 |
| A10 | **OpenChamber**（B） | 一次性二维码配对 + 可撤销设备 + 私有 relay 流程；Session Goals / Leads / Multi-run / Walkthrough / Preview | T3 设置/设备配对页；产品面 backlog | S3-5 设备 token/二维码/撤销；其他需 P2 业务对象 | S3 配对 / S4 产品面；P2–P3 |
| A11 | **OpenCode / Codync / HAPI**（A/B） | PWA 安装与离线提示、长会话虚拟时间线性能基准、看板区分“执行器失联 / 任务仍在跑”、watchdog 任务卡 | T3 PWA 配置、性能测试夹具、task 视图 | transport 状态 + task.* 状态位（S3-2） | S3 / P2（PWA 基准 S4 / P3） |
| A12 | **Orca**（A/B） | “Needs you” 聚合 + 手机推送/回复；按方法 `callers.phone` 门控手机可调 RPC | T3 attention 视图、移动端通知入口；gateway 推送载荷与 caller 能力列 | S3-1/5 attention + 推送载荷；P2–P3 |
| A13 | **Orca**（B） | diff 行内批注回传 agent；从 diff 提交/PR、检查失败/PR 评论回传 | T3 diff 查看器 → `review.annotate` / 带 annotationRef 的 steer | S4 / P3 |
| A14 | **Orca**（A/B） | coordinator/worker rollup、decision gates、Run inbox/Tasks/Dispatches；CLI 与 UI 同一命令面；Chat/Terminal 同会话（surface） | T3 tasks/agents 面板；gateway `task.*`/gate 对象/CLI 对等、session `surfaces[]` | S3-2/S3-3；P2–P3 |
| A15 | **Pi Roam**（A） | places/things 配置继承与七组 per-place 工具集（每工具开关/override/disable）、scoped 角色（Viewer/Participant/Editor/Admin；Private 断继承；agent 权限上限/Admin/elevation）、结构化 @ mentions、插件契约版本化与 `requiresFrom` 依赖解析、端口转发 Settings/公开链接可见性、PWA/主屏/插件 app 与 UI 扩展点、`handoff` + 历史检索 + code mode 默认 | gateway 鉴权 scope/capability 字段（v1 单用户预留）、`turn.submit` `mentions[]`、插件 manifest/依赖与配置继承、权限驱动的菜单与读分级（P3）；历史检索语义供 `.handoff` 召回参考 | S1-5 预留 / S4 P3 |
| A16 | **Happy**（A） | 移动聊天列表稳定性：inverted 列表（最新在 offset 0）、键盘改变高度不跳、历史加载在远端不推 viewport；分组展开用两端同高 header 固定锚点；自研 near-edge 滚动检测（不用易失灵的 latch） | T3 mobile/web 时间线组件、`apps/mobile` 键盘/safe-area 协调；与 A4 bounded transcript/latest-first 兼容 | S2（Web 先验）/ S3-4 | P1–P2 |
| A17 | **Happy**（A/B） | 持久 `update`（用户级单调 `seq`）与 `ephemeral`（presence/activity/usage）分道；`user/session/machine` 三种连接 scope；元数据 `expectedVersion` 乐观并发；客户端 E2E（服务端只存密文/不解析）+ 自托管 relay；重连后重取 | gateway 事件分 `seq` 持久 vs ephemeral；`user/session/machine` 订阅 scope；元数据/配置 CAS；可选端到端加密与 push 载荷脱敏（P3） | S1-1/5；E2E 与 relay S4-5 / P3 |
| A18 | **Happy**（A/B） | 设备配对 QR（单次码 + 过期 + 确认，可选 emoji 校验；secret 只在 URL fragment，不进 query/日志/崩溃报告）；全屏步骤固定锚线与键盘只移动一次；分享链接 canonical 实例链接；多人同看同 steer；presence 感知推送路由（抑制发起设备）；移动端语音控制 agent；多模型 harness/订阅复用/跨模型委派 | 配对/设备 token 协议与移动 pairing 步骤规范；`auth`/deep link 校验；共享会话成员与角色、查看者 presence、归属标注；push token 设备元数据与路由；语音作为薄输入面；`subagent.spawn` provider 选择（P3） | S2（步骤规范）/ S3-5/S3-6（配对/推送）/ S4-5（共享、语音、多 harness） | P1–P3 |

**T3 Code 社区诟病 → 裁剪处置（S2-1 硬项；证据 A=GitHub issue，B=公开报道）**

> 说明：T3 迭代很快，部分 issue 已 closed/修复；这里按“机制是否还存在”决定裁剪删除还是整改，不按 issue 状态。
> 目标是把“要不要背这些包袱”变成裁剪清单，而不是逐条给上游报错。

| 社区诟病（证据） | 影响 | 裁剪处置（S2-1 直接执行） | 验收 |
|---|---|---|---|
| **默认 telemetry / 隐私争议**（#4123 r46；#1397；B：媒体/社区追踪称 3 月 PR 起默认开启、首页曾承诺“不 opt-in 不遥测”、曾对其他 CLI 登录文件做无盐 hash，后续版本移除） | 信任、合规、离线洁癖 | 删除 `telemetry/analytics`（PostHog/Axiom 等）、自动错误上报、设备/账号指纹；不保留任何默认出网遥测；将来若做必须显式 opt-in 且默认关；不读其它工具登录凭据 | 断网/抓包零外联；设置里不存在默认遥测；无 `telemetry` 依赖 |
| **`statev2.sqlite` 无界增长与巨量磁盘写**（#44317：30 天写 ~2TB、`statev2.sqlite` 40GB；#24789：17GB；#28903：33GB；orchestration events 无 retention） | SSD 寿命、磁盘/IO 拖垮 | 不把 T3 server 当长期控制面（P0 仅临时评估）；裁剪版无 orchestration 事件 SQLite、无 V1/V2 迁移；网关回放缓冲有界（≤500 ops/1MiB），可选持久日志带 retention 与体积上限；空闲不写盘 | 空置 1h 磁盘写入≈0；日志/缓冲有硬上限；无 `statev2.sqlite` |
| **后台资源空转 / 重组件**（#11222：`t3-resource-monitor` 无订阅仍每 5s 枚举全机进程；#18165：headless Chromium GPU 忙转数核数小时；#16827：远程预览 JPEG 串流 CPU 高；#3884：diff worker ~600% CPU；#2646：高 CPU；#42123：2 分钟 idle release 让长会话首轮 20–60s；#4198：reaper 杀带后台任务的会话） | CPU/电量/温升、恢复延迟、杀后台工作 | 删除 resource-monitor、内置预览浏览器/server-browser（不内置 Chromium）、重型 diff worker（改普通懒加载高亮/按需受限 worker）；无订阅不采样；不做 2 分钟 idle release；不按空闲回收带后台任务的会话；只在页面可见且有订阅时轮询 | 空会话静置 CPU≈0；无 headless chrome、无全机进程枚举；长会话停 10 分钟后继续无明显重建；后台任务不被回收 |
| **账号 / 托管 relay / 配对摩擦**（#16810 relay 504；#50657 relay 10s 超时手机不可连；#26840 LAN `t3 pair` 只给 `http://` 且 Link 拒 http；#14070 Windows provisioning 失败；#37602 登录卡住；#8341 safeStorage 损坏导致 catalog 不可解） | 自托管/离线不可用、排障困难 | 删除 Clerk / T3 Connect 账号、托管 relay 与云端环境签名；首期只本机 token；P2 如做多机，自建配对（LAN 私有地址显式确认或 SSH/Tailscale 优先，不把托管 relay 当唯一通路）；凭据损坏可重建而非锁死 | 不登录即可全功能；断网无阻塞；删除凭据后能重新配对/初始化 |
| **provider / 集成扩张与迁移噪音**（#14871 V1→V2 大迁移；#41973/#50247/#43955/#47957 Antigravity、#41929 Cursor、#11458/#11790 OpenCode、#29992 Codex 等 provider 专属 bug 族；issue tracker/office 等） | bug 面、维护/迁移成本 | 只留通用 ACP 一条主链（指到 `grok2 agent stdio`）；删其它 provider 适配器、issue tracker、office、语音等集成；不承接 T3 orchestration V1/V2 数据迁移，新 UI 直读网关 | 依赖树无其它 provider SDK；无迁移代码；冷启动/构建体积下降（C，未实测） |
| **时间线 UX 回归**（#20366 回合运行中上滚被拉回底部；#3925 请求“读历史时停止自动滚动”；#8879 Grok 经 ACP 多段消息时 turn folding 藏掉实质回答；#27443 空 thread；#1048 waiting 卡住） | 阅读被打断、答案被吞、状态错 | 简化/重写 timeline 策略：用户上滚即退出 follow 并出现“回到底部”按钮；**不采用“每回合只留最后一条 assistant”折叠**（Grok 分段末条可能是进度 note），只折工具/思考或全留；空态/等待/错误由 gateway 状态驱动；并入 latest-first 分页 + 200KB 预算 + bounded transcript | Grok 多段回答全部可见；上滚阅读不被打断；新/恢复会话不空挂 |
| **慢 / 用量偏高报告**（#695：同任务 15+ min vs 4m35s；#7338：报告约 3–5× 用量；均旧版已 closed） | 感知性能与成本 | 去掉 T3 Orchestrator 多层包装直连 ACP；核对 `PromptResponse.usage` 每轮计数，避免累计/重复放大；首期不做 Electron 桌面壳与多 provider 路由；建立 time-to-first-token / 单回合时长基线 | 同模型同任务与原生 grok CLI 对照不劣化；usage 不重复计 |

**明确不吸收 / 不做**：OpenCode 服务端 API 兼容层、OpenChamber 整体迁移、Pi runtime 绑定、群聊/记忆 UI、ConnectRPC、托管 relay、
桌面壳/voice/office 强绑（均为 S4 之后或不做）。

### 3.7 多阶段任务优先级规划

> 阶段 S0–S4 是执行顺序；优先级标签 **P0**（闸门/阻断）、**P1**（MVP 必达）、**P2**（看板/多 Agent/移动）、
> **P3**（增益/后续）。S1 ≈ §3.3 P1；S2 = T3 Web 裁剪接入（与 S1 后半并行）；S3 ≈ §3.3 P2；S4 ≈ §3.3 P3 剩余。
> 估算为 C（未做实现测算）。

**阶段总表**

| 阶段（估算） | 目标 / 出口 | 最高优先级任务 | 依赖 | 可并行轨 |
|---|---|---|---|---|
| **S0 基线闸门**（1–3 天） | T3 原版 + `grok2 agent stdio` 在 Windows 冒烟通过；pin commit、裁剪清单、许可记录完成；跨端可用 | `S0-1` T3 握手/ ACP 回退 / `usage` / Windows 路径；`S0-2` 基线与 `ui-fork.md`；`S0-3` 必要 `_x.ai/*` 补丁 | 无 | S1-1 接口草案 / gateway crate 骨架 |
| **S1 协议内核 MVP**（2–4 周） | grok-gateway 提供 dense seq + snapshot/delta + 命令幂等 + 审批 + WS/HTTP+SSE；验收 §4 P1 | `S1-1` 事件总线/envelope；`S1-2` 快照/预算/refs/反向分页；`S1-3` 命令账本 + 队列；`S1-4` 审批状态机；`S1-5` 传输/鉴权；`S1-6` sessions-index 基础 | S0 | S2 裁剪与 transport 骨架可并行 |
| **S2 T3 Web 裁剪接入**（2–3 周） | T3 子集 Web 版经 gateway 完成：列表、流式对话、审批、队列、断线恢复；移动视口可验收；T3 社区诟病裁剪整改逐项过关 | `S2-1` fork/裁剪与 T3 诟病整改；`S2-2` gateway transport adapter；`S2-3` 列表/时间线/refs；`S2-4` 写路径；`S2-5` 吸收 A2/A3/A5/A7/A16 与时间线 UX 整改；`S2-6` Web 验收；`S2-7` 诟病整改验收 | S0-2；接口面由 S1-1/2/5 冻结 | 验收/文档并行 |
| **S3 看板 / 多 Agent / 移动 App**（3–6 周） | 10+ 会话看板（列表/Inbox/泳道看板多视图）、任务/子代理/调度、T3 移动 App 接 gateway、多端认证；验收 §4 P2 | `S3-1` sessions-index 完整；`S3-2` task/workflow/schedule/ADE 投影与命令；`S3-3` 子代理按需/审批回父；`S3-4` mobile 接网关 + A1；`S3-5` 设备/配对；`S3-6` 吸收 A6/A7/A8/A11/A17/A18；`S3-7` 看板验收；`S3-8` Inbox/泳道多视图 | S1 + S2 | 跨机可选 |
| **S4 增益 / 按需**（逐项立项） | 产品面与体验增益（不阻塞跨端/看板交付） | `S4-1` Goals/Leads/Multi-run/Walkthrough/Preview；`S4-2` Live Monitor Wall / split view；`S4-3` PWA 推送/主题/插件/桌面壳；`S4-4` 群聊房间等 | S3 | — |

**任务清单（按阶段优先级；[P*] 为优先级）**

*S0 基线闸门（P0：不过不接线）*
- `S0-1` [P0] T3 原版（pin commit）在 Windows 启动；Local ACP command 指 `grok2 agent stdio`，冒烟建会话/流式/审批/cancel/切端恢复；
  记录 T3 内置 Grok（Cursor SDK）不用、ACP v2→v1 回退、`PromptResponse.usage`、`_x.ai/*` 缺口。验收 §4 P0。
- `S0-2` [P0] 确认 T3 fork commit、裁剪边界（§1.5/§3.6）、MIT 版权/NOTICE 与记录文件 `ui-fork.md`。
- `S0-3` [P0] 最小兼容补丁（如 `_x.ai/*` 统一别名、Windows 细节），记 `PATCHES.md`；无缺口则空过。
- `S0-4` [P1] Paseo、Happy 与专题原型交互对照清单（不集成 Paseo/Happy），确认吸收表 A1–A18 的优先级与取舍。

*S1 协议内核 MVP（P1：先事件/快照/命令/审批，后看板）*
- `S1-1` [P1] 新 crate `crates/codegen/xai-grok-gateway`：单一出站事件总线；dense `seq`/`logEpoch` envelope（保留 `event_id` 去重）；
  有界回放缓冲（≤500 ops/1MiB，超限 resync）；`delta`/`control` 分类；持久 `seq` 事件与 `ephemeral`（presence/activity/usage）分道。依赖 S0-2。
- `S1-2` [P1] `session.attach` 快照：`messageLimit`/`byteBudget`/`refs[]`、`refs.get`、`events.pull`、`events.older`（反向游标）；
  文件/附件事件带 ref（图片含宽高/thumbhash 占位）。依赖 S1-1；验收 §4 P1 大快照/补拉/旧历史。
- `S1-3` [P1] 命令账本与队列：`commandId` 幂等/`digest_mismatch`/退化窗口；`turn.submit` 异步 ACK `{turn_id, accepted_seq}`；
  `turn.steer`、`queue.updated`、`queue.run_now|run_all`；可编辑元数据/配置带 `expectedVersion`。依赖 S1-1/2。
- `S1-4` [P1] 多端审批状态机：`tool_call_id` 主键、turn epoch/CAS/过期、first-writer-wins、`APPROVAL_ALREADY_RESOLVED`、
  `approval.resolved` 广播；复用 leader pending 重放。依赖 S1-1；验收双端同审批。
- `S1-5` [P1] 传输与基础鉴权：WS JSON-RPC + HTTP POST RPC + SSE（`Last-Event-ID` + `log_epoch`）；`clientId`/role/capabilities；
  连接 scope 对齐 `user/session/machine`；帧 ≤1MiB；`ownerClientId` 字段预留。依赖 S1-1。
- `S1-6` [P1] sessions-index 基础：`rev` 增量、细分 activity、`attention` 基础排序（同一投影供列表/Inbox 消费）、`inFlight`、
  workspace 计数/`truncated`、`pin/archived`；保留旧 `x.ai/sessions/changed` 字段兼容。依赖 S1-1。
- `S1-7` [P1] 网关 API 文档、错误码表、测试夹具与 `PATCHES.md` 记录（伴随各任务，随里程碑补齐）。

*S2 T3 Web 裁剪接入（P1：跨端可用并接自家网关）*
- `S2-1` [P1] fork/pin T3 子集并执行裁剪（薄渲染壳原型）：删 Clerk/托管 relay/issue tracker/office/语音/GitHub/SSH/桌面壳；
  同时删/整改 T3 诟病项（§3.6 表）：默认 telemetry/analytics、`statev2.sqlite` 编排事件与 V1→V2 迁移、resource-monitor、
  内置预览浏览器/headless Chromium、重型 diff worker、2 分钟 idle release/reaper、多余 provider 适配器（只留通用 ACP 外壳）；
  保留 web + client-runtime（薄传输/缓存库）+ contracts 子集 + UI/主题/i18n + timeline/composer/approval/diff。依赖 S0-2。
  验收：裁剪后 Web 构建通过、依赖树无上述模块、无越界依赖（需用户授权构建时在 CI/本地跑）。
- `S2-2` [P1] gateway transport adapter：把 T3 client-runtime 传输换到 grok-gateway（HTTP POST RPC + SSE + WS）；
  保留唯一重试 owner、抖动退避、回前台探针；presence/ephemeral 状态与持久 `seq` 事件分开。依赖 S1-1/5 接口冻结。
- `S2-3` [P1] 读路径映射：thread shell ← sessions-index(`rev`)；timeline ← snapshot/delta + refs；`events.older` 向上翻页保 viewport；
  `refs.get`；控制事件必达不丢；时间线采用“上滚即退出 follow + 回到底部”与稳定折叠/展开锚点（不采用只留最后一条 assistant）。依赖 S1-2/6、S2-2。
- `S2-4` [P1] 写路径：composer submit（异步 ACK + 乐观项）、cancel、queue.updated / Send now / steer、
  `approval.respond` + resolved/冲突错误回显。依赖 S1-3/4、S2-2。
- `S2-5` [P1] 吸收 A2/A3/A5/A7(提示)/A16：移动安全区/键盘/dvh/theme-color/窄容器 drawer；队列 `Send now/Send all now` + 计数；
  预算预览 + “查看完整消息”；非阻塞重连提示；Inverted/锚定时间线与键盘 inset 稳定（Happy 滚动经验）。依赖 S2-3/4。
- `S2-6` [P1] Web 验收：桌面 1440 + 手机 390/768 视口；断线 30s 重连；后台标签恢复长会话；跨设备审批；`Last-Event-ID` 补齐；
  记录浏览器实测证据。依赖 S2-3/4/5。
- `S2-7` [P1] T3 诟病裁剪整改验收（§3.6 表逐项）：断网/抓包零外联、无 telemetry 依赖；空会话静置 CPU≈0、磁盘写入≈0；
  无 headless Chromium/全机进程枚举/重型 diff worker、无 `statev2.sqlite`；长会话停 10 分钟后继续无明显重建、后台任务不被回收；
  Grok 多段回答全可见、上滚读取不被拉回、空/等待态由网关状态驱动；同模型同任务相对原生 grok CLI 不劣化、usage 不重复计。
  依赖 S2-1/5；证据并入 §4 S2 验收。

*S3 看板 / 多 Agent / 移动 App（P2：规模看板与原生移动）*
- `S3-1` [P2] sessions-index 完整：`attention{rank,reasons[]}` 去重排序、fleet/父子聚合、schedule 字段、`hiddenUntilFirstRun`、
  `notModified`/304 条件读。依赖 S1-6。
- `S3-2` [P2] task/workflow/schedule/ADE 投影与命令：`task.*`/`workflow.*`/`schedule.*`、`subagent.spawn|message|cancel`、`task.kill`、
  `schedule.list|run_now|pause`、`quiet_origin`、lane/phase/rollup 字段、“执行器失联 vs 任务运行”分离状态位。依赖 S1-3/S3-1。
- `S3-3` [P2] 子代理按需详情 + 审批回父会话：`subagent.get` 全量 transcript、父会话路由策略、右栏按需面板。依赖 S1-4/S3-2。
- `S3-4` [P2] T3 `apps/mobile`（Expo）接 gateway + 吸收 Paseo A1 与 Happy 滚动/键盘锚定经验（列表/底部 sheet/原生 markdown/手势）。
  依赖 S2-2/3。
- `S3-5` [P2] 多端认证与设备（如做跨机）：配对码/二维码（单次 + 过期 + 确认，secret 不进 URL query/日志；可选 emoji 校验）、
  设备 token/撤销、presence 与推送 token 设备元数据、可选 OAuth/OIDC + HttpOnly 短时 Cookie、relay 透传；设备行切换。
  依赖 S1-5；单机先只做本机 token。
- `S3-6` [P2] 吸收 A6/A7/A8/A11/A17/A18：replayable 单写者占位 + 控制事件必达；设备行/选中态分离；triage 排序/计数/fleet 面板；
  “执行器失联”健康提示；推送按 presence 路由（抑制发起端）；共享会话/查看者角色、语音控制、多 harness 委派放到 S4。依赖 S3-1/2。
- `S3-7` [P2] 看板验收：10+ 并发会话 + 子代理 + 后台任务；索引不随 token 抖动，状态变化 1s 内可见；移动首屏 ≤200KB、
  按需详情/历史；§4 P2 逐项过。依赖 S3-1..6。
- `S3-8` [P2] ADE 多视图扩展（同一投影驱动，不建第二套状态）：
  **Inbox 收件箱**（`inbox.query`/`inbox.updated` 或由 `sessions-index` + `attention` + `approval.*` + `task.*` 派生）：
  等待你（审批/提问/计划确认）、阻塞、失败、刚完成，按 `attention.rank` 排序，支持批量审批/重试/归档；
  **泳道看板**（lanes = agent/worker/workflow/workspace，columns = phase/状态，卡片 = 会话/任务/子代理 rollup）：
  卡片移动只映射为真实命令（`approval.respond`、`queue.run_now`、`task.kill`、`subagent.spawn` 等），拖动不被当作状态写；
  另保留列表/控制台视图与可保存过滤条件。依赖 S3-1/2；验收 §4 P2。

*S4 增益 / 按需（P3：逐项立项，不阻塞主线）*
- `S4-1` [P3] 产品面：Session Goals / Leads / Multi-run / Fusion / Changes Walkthrough / Preview（OpenChamber 参照；需新增业务对象）。
- `S4-2` [P3] Live Monitor Wall 多屏网格与 fleet 视图。
- `S4-3` [P3] PWA 安装/离线提示/推送、主题/插件生态、桌面壳（Electron）、终端面板深化。
- `S4-4` [P3] 其他：OpenChamber/pi-web 前端试验、群聊房间（B8，可选）、多机 relay 完整化（可选端到端加密；Happy 参照）。
- `S4-5` [P3] Happy 式协作与效率增益：会话邀请/多人同看同 steer（成员角色、查看者、归属标注）、分享链接（canonical 实例链接 + 片段携带、
  secret 不入 query/日志）、移动端语音指令（作为薄输入面，不另起状态）、跨 harness/模型子代理委派（订阅复用）、自托管加密 relay。

**排序规则 / 关键路径**
1. **P0 闸门优先**：`S0-1`/`S0-2` 不过（T3 握手、Windows、许可）不开始接线；先打最小补丁，仍不行才回到 §1.5 重选底子。
2. **关键路径**：S0 → S1-1 → S1-2 → S1-3/S1-4 → S1-5/6 → S2-2 → S2-3 → S2-4 → S2-6/S2-7；S3 只消费冻结后的 S1/S2 契约。
3. **体验吸收不单独排期**，随依赖点并入：A2/A3/A5/A7(提示)/A16 在 S2；A4 基础在 S2、完整在 S3；A6/A7/A8/A11/A17 在 S3；
   A18 随 S3-5/6 与 S4-5；A10 配对接 S3-5、产品面接 S4；A1/A9 原生交互与 provider 表单随 S2/S3。
4. **先 Web 后原生**：S2 只验 `apps/web`；`apps/mobile` 放 S3-4；裁剪时保留或显式排除移动工程，避免编译面烂掉。
5. **每阶段 gate 用 §4 对应验收**，不达标不推进依赖任务；T3 上游用 pin commit 冻结，不在阶段中追更。
6. **不做/后置**：OpenCode API 兼容层、Pi UI 绑定、OpenChamber 整体迁入、ConnectRPC、托管 relay、群聊/记忆 UI（S4 之后单独立项）。
7. **ADE 视图是投影不是新后端**：Inbox / 泳道看板 / 列表 / 控制台均消费同一 `sessions-index`、`task.*`、`approval.*`、`subagent.*`；
   新风格只加薄前端视图与过滤/排序参数，业务状态和命令仍走网关（§3.8）。

**首两周 Sprint 建议（C）**
- D1–D2：`S0-1`/`S0-2`/`S0-3`（T3 原版冒烟、pin commit、`ui-fork.md`、必要 `_x.ai/*` 补丁）；同时写 `S1-1` 接口草案与 crate 骨架。
- D3–D5：`S1-1`/`S1-2` 最小事件总线 + snapshot 可手工回放（curl/WS）；启动 `S2-1` 裁剪（删模块、保留编译面）。
- D6–D10：`S1-3`/`S1-4` 命令/审批；`S2-2`/`S2-3` 首个 Web 会话打通（列表、发送、流式、审批）；按 §4 P1 逐条收证据。
- D11–D14：`S2-4`/`S2-5` 队列反馈/预算预览/移动样式；`S2-6`/`S2-7` 浏览器验收与裁剪整改抽检（断网无外联、空闲 CPU/磁盘、上滚与多段回答）；未达项转入下轮 backlog。

### 3.8 薄前端与 daemon 专用协议：体验为何能强于通用 ACP / A2UI（2026-12-27 追加口径）

**定位**：目标产品是**薄前端**（WebUI / PWA / 手机 / 桌面 / CLI / mygo·nsgo 等），通过 grok build 专用的双向协议
（`grok-gateway` 领域协议）对接 daemon；T3 子集只是可替换的薄渲染壳原型。开源 agent 提供交互与机制原型，我们做深度定制：
把“好用的交互”固化为协议能力，而不是让每个 GUI 从 ACP 原始事件或通用 UI 树自行推导。

> 佐证（A）：**Happy** 的 `docs/session-protocol.md` 也明确“为什么不直接用 ACP”——它要解决的是在手机/Web 上渲染 agent 会话，
> 因此自建了 9 类扁平事件流（`text`/`service`/`tool-call-start`/`tool-call-end`/`file`/`turn-start`/`turn-end`/`start`/`stop`），
> 理由包括端到端加密、工具调用必须 UI 可见、图片 `width/height/thumbhash` 即时占位、客户端一个 `switch` 即可实现；
> 这与本方案“领域协议做主链路、ACP 做互操作”的判断一致（§2.2：Happy 原型）。

**职责边界（薄前端的硬约束）**

| 层 | 归属 | 负责 | 不负责 |
|---|---|---|---|
| 薄前端 | 各 GUI / 壳 | 渲染领域投影、输入与乐观草稿、本地视图缓存、布局/主题/safe-area/键盘/手势/通知；按 `commandId` 对齐乐观项；切换列表/Inbox/泳道看板等视图 | 不持有 conversation/队列/审批/任务状态机；不解析 ACP/工具输出推导状态；不落长期业务状态 |
| 客户端 SDK（可复用库） | 前端公共层 | 传输、重连、订阅缓存、`seq/logEpoch` 游标、`events.pull/older` 批处理与 RAF 合并、presence 展示、能力协商降级 | 不决定业务语义，不做多 provider 适配 |
| daemon / grok-gateway | 唯一事实源 | 会话状态机、dense `seq`、快照/字节预算/`refs`、命令账本/CAS、审批裁决、队列/插话、attention/索引、任务/子代理/调度投影、持久化与回放 | — |

**协议分层（兼容面 vs 主协议）**

| 协议 | 定位 | 长处 | 作为主协议的短板 | 在本方案中的位置 |
|---|---|---|---|---|
| ACP | agent↔客户端通用互操作 | 工具/权限/会话标准，现成客户端多 | 只有回合/工具/审批的通用面；无跨会话看板、`rev` 索引、字节预算/`refs`、队列即时反馈、attention、子代理 rollup、surface/评审批注；直连需前端自己补全状态与分页（Happy 结论一致） | **保留为互操作基线与 P0 过渡**；网关内部复用 ACP 语义，不是体验上限 |
| A2UI（通用 agent→UI 声明式协议，C：本轮未做源码评测） | 让 agent 生成/驱动任意 UI 表面 | 适合动态小组件/生成式面板 | 工作台主体是固定领域视图（时间线、工具卡、diff、审批、任务树）；通用 UI 树每次重传/解释成本高、缺领域语义与稳定 ID，移动预算与乐观交互难控 | **可选的插件/生成式小组件补充通道**，不进主链路 |
| **grok-gateway 领域协议** | grok build 专用双向事件+命令协议 | 直接输出领域投影与语义状态；移动优先经济性；交互即时反馈；可承载多种 ADE 视图；按开源原型逐项深定 | 需自建 crate / 文档 / 测试，新客户端要按协议实现 | **主协议**（WebUI / 移动 / GUI / CLI / 自动化共用） |

**比 ACP / A2UI 更友好的具体落点（定制点 → 协议字段/命令）**

| 体验诉求 | 开源原型依据（§2.2/§3.6） | 协议能力 |
|---|---|---|
| 首屏快、流量省、长会话不卡 | qwen bounded transcript / latest-first；ZCode 200KB + `bodyRefs`；T3 虚拟化；Happy inverted 列表/图片占位 | snapshot `messageLimit`/`byteBudget`/`refs[]`、`refs.get`、`events.older` 反向分页、`delta/control` 分类、RAF 批量提示、索引不混正文、图片宽高/thumbhash 可选元数据 |
| 发消息/插话/队列即时反馈 | qwen `Send now`/`Send all now`；ZCode/T3 command ACK | `turn.submit` 异步 ACK `{turn_id, accepted_seq}`、`queue.updated {id,state,canSteer}`、`queue.run_now` / `queue.run_all`、`commandId` 幂等/对账 |
| 多端审批不打架 | HAPI/Grok Bot B2、T3/ZCode | `approval.required`/`approval.respond`/`approval.resolved`、`turn_epoch`、first-writer-wins、`APPROVAL_ALREADY_RESOLVED/EXPIRED/gone` |
| 看板/多会话一眼看清 | qwen triage/Live Monitor Wall；Orca Needs you / rollup；T3 board lanes | `sessions-index` `rev` 增量、`attention{rank,reasons[]}`、`inFlight`、workspace 计数 + `truncated`、`schedule.*`/`hiddenUntilFirstRun`、父子 rollup/decision gates |
| 子代理/任务/终端同会话 | qwen 子代理按需；Orca surface/CLI 对等；T3 子线程；Happy 嵌套 `subagent` | `subagent.get` 按需全量、`task.*`/`workflow.*`/`schedule.*`、`surfaces[]`、稳定 `turn_id`/`file+line`/`hunkRef`、子代理 envelope 可嵌套且父先于子 |
| 评审/批注/自动化直连 | Orca diff 行内批注、CLI 对等；Pi Roam 结构化 @ / 插件扩展点 | `review.annotate`/`annotationRef`、结构化 `mentions[]`、命令面与内部工具一一对应、权限/能力位门控 |
| 断线/多端/多机可恢复 | T3 client-runtime；ZCode relay 只透传；OpenChamber/Happy 配对；Orca `callers.phone`；Happy `update`/`ephemeral` + scope | `(seq, logEpoch)` + `Last-Event-ID`、`resync` + snapshot、presence/activity/usage 走 ephemeral 不占 `seq`、user/session/machine 订阅 scope、设备 token/撤销、角色+scope/capabilities、推送只带摘要/ref |
| 协议演进不破坏旧前端 | Paseo 兼容契约、T3 能力位、Happy `@slopus/happy-wire` 集中 schema | 字段可选扩展、未知键忽略、能力位声明、schema 版本、单帧 ≤1MiB、回放有界（≤500 ops/1MiB） |

**ADE 扩展风格：泳道看板与 Inbox 收件箱（WebUI 可扩展，后端同一投影）**

用户口径（2026-12-27）：泳道看板式和 Inbox 收件箱式 ADE 风格都可作为扩展风格，WebUI 好扩展。协议据此**不写死单一工作台布局**，
只提供可组合的领域投影；同一份状态可同时驱动多种视图（不是每套 UI 一套后端）：

| 视图风格 | 原型依据 | 布局 / 交互 | 依赖的同一协议投影 |
|---|---|---|---|
| **Inbox 收件箱** | Orca Run inbox / Needs you；Happy 分享未读 + 推送；qwen triage console；T3 attention | 单列按优先级排：等待你（审批/提问/计划确认）→ 阻塞/失联 → 运行中 → 刚完成/失败；每条带会话/任务/子代理摘要、等待原因、到期；支持滑删/批量审批/一键重跑/归档；移动首屏即收件箱 | `sessions-index`（`attention.rank/reasons[]`、`rev`）、`approval.*`、`question.*`/`elicitation.*`、`task.*`/`subagent.*`、`inbox.query`/`inbox.updated`（可由前者派生或增量缓存） |
| **泳道看板** | Orca board lanes / Run inbox/Tasks/Dispatches；T3 family/shelf；qwen Live Monitor Wall / fleet；OpenChamber Leads/Multi-run | 横向泳道 = agent / worker / workflow / workspace（可按项目/机器切换），列 = phase（排队/进行/待审批/待输入/阻塞/完成/失败）；卡片 = 会话/任务/子代理 rollup，可拖拽排序（仅作 UI/队列重排，不直接改任务状态）；卡片打开按需拉 snapshot/详情 | `task.*`/`agent.*`/`workflow.*`/`subagent.*` 带 `laneKey`、`phase`、父子 rollup、decision gate；`sessions-index` 计数与 `attention`；真实动作仍走命令（`approval.respond`、`queue.run_now`、`task.kill`、`subagent.spawn`） |
| **列表 / 控制台** | T3 sidebar / Paseo lists / ZCode ProjectSidebar；qwen triage | 项目分组 + 状态筛选 + 搜索 + pin/archive，窄屏自动变抽屉 | `sessions-index`、`notModified`/`rev`、`pin/archived` |

**约束**：视图层允许自定义 lane/列、筛选、排序与卡片密度（可保存为本地/同步视图配置），但不能发明新状态：卡片“移列”必须映射到已有命令，
失败回显以网关投影为准；子代理/任务 rollup 由后端计算，前端不做状态推断。新增视图只加薄 UI + 查询参数/`inbox.*` 轻投影，不改控制面（§3.7 规则 7）。

**验收口径**：任何新前端（含 WebUI/mygo/nsgo）只接协议就能实现“列表/Inbox/泳道看板、流式对话、工具与 diff、审批、队列、
子代理按需、断线恢复、移动适配”；若某项体验需要前端读原始 transcript 或自行推算状态才能实现，视为协议缺口（补投影/事件/命令，不在 UI 里堆逻辑）。

---

## 4. 验收建议

**P0（现成 UI 冒烟，C）**
- Paseo/T3 通过 `grok2 agent stdio` 连上；完成 §1.3 验收链路；HAPI 若试，确认 `hapi grok` 能起且 rewind/fork 探测不报错。
- T3 原版（pin commit）Windows：走通用 Local ACP command 指 `grok2 agent stdio`（不走内置 Grok/Cursor SDK）；建会话、流式、
  审批、cancel、切端 `session/load` 恢复；记录 ACP v2 预览回退 v1、`PromptResponse.usage` 每轮计数、`_x.ai/*` 缺口；
  pin commit、裁剪清单、MIT 版权/NOTICE 写入 `ui-fork.md`（需用户授权构建时在 CI/本地跑）。
- Windows 上 daemon 启动、`PATH`/绝对路径 provider 配置、重连后 `session/load` 恢复一致。

**P1（协议内核）**
- 断线 30 秒/切后台重连：窗口内精确补齐，超窗收到 `resync` + snapshot；`seq <= local` 重复事件被丢弃且不重复渲染。
- 同 `commandId` 重发只产生一次 turn；同 key 不同 payload 返回 `digest_mismatch`；账本满后返回退化窗口信息；
  `turn.submit` 立即返回 `{turn_id, accepted_seq}`（不阻塞到回合结束），`queue.updated`/`queue.run_now`/`queue.run_all` 即时反馈，
  UI 乐观项按 `commandId` 对齐（单条 Send now、多条 Send all now + 计数）。
- 两设备同时弹同一审批：一端处理后另一端收到 `approval.resolved` 自动关闭；另一端再点返回 `APPROVAL_ALREADY_RESOLVED`；
  新用户消息到达后 pending 变 `expired`，再点不执行动作；`resolved_by`/过期可查。
- 快照与预算：`messageLimit`/`byteBudget` 200KB 裁剪响应态并返回 `refs[]`（hash/完整字节/预览），`refs.get` 校验补拉成功；
  运行中未落盘内容不生成 ref；`events.older` 最新页先画、向前翻页保 viewport；`delta` 与控制事件（审批/终态/resolved）分类，
  控制事件不被批量合并吞掉；`ephemeral`（presence/activity/usage）不占 `seq`、不影响游标。
- HTTP POST+SSE 与 WS 两个通道看到同一 `seq` 序列；SSE 带 `Last-Event-ID` 重连补齐（配 `log_epoch`）；订阅 scope
  `user/session/machine` 隔离；大输出/大快照单帧 ≤1MiB，慢消费者不拖垮其他订阅者（持久桌面连接不受手机慢订阅影响）；
  可编辑元数据/配置带 `expectedVersion`，过期写被拒。

**S2（T3 Web 裁剪接入与诟病整改，C）**
- 裁剪后 `apps/web` 构建通过；依赖树/产物中不存在 telemetry/analytics、Clerk/T3 Connect、resource-monitor、内置预览浏览器/
  headless Chromium、重型 diff worker、多余 provider 适配器、orchestration SQLite/`statev2.sqlite` 与 V1→V2 迁移代码；
  `ui-fork.md` 记录 pin commit、裁剪清单、MIT 版权/NOTICE。
- 桌面 1440 + 手机 390/768 视口跑通：会话列表、流式对话、工具/diff、审批、队列 Send now / Send all now、cancel、断线 30s 重连、
  后台标签恢复长会话、跨设备审批、`Last-Event-ID` 补齐；记录浏览器实测证据。
- 体验吸收 A2/A3/A5/A7(提示)/A16：safe-area/dvh/键盘/theme-color/窄容器 drawer；队列即时反馈；预算预览 + “查看完整消息”；
  非阻塞重连提示；Inverted/锚定时间线（最新在 offset 0、键盘/resize 不跳、上滚退出 follow + 回到底部、展开分组双端同高 header
  锚定、near-edge 自研检测）。
- T3 诟病整改：断网/抓包零外联且无默认遥测；空会话静置 CPU≈0、1h 磁盘写入≈0；无 headless Chromium/全机进程枚举/重型 diff worker；
  长会话停 10 分钟后继续无明显重建、后台任务不被回收；Grok 多段回答全部可见（不折叠只留最后一条 assistant）、上滚读取不被拉回、
  空/等待/错误态由网关状态驱动；同模型同任务相对原生 grok CLI 时长/usage 不劣化、不重复计。

**P2（看板/多 Agent/多视图/移动，C）**
- 10+ 并发会话 + 子代理 + 后台任务：手机首页只凭 index/topic 就能看到状态分组、阻塞原因、待审批数量；
  点开按需拉 snapshot；不用加载完整历史；看板期间工具流仍在跑，索引 topic 不因 token 流抖动，状态变化去抖后 1s 内反映。
- **ADE 多视图同源**：列表 / Inbox / 泳道看板可由同一 `sessions-index`+`task.*`+`approval.*` 驱动；Inbox 按 `attention.rank` 展示
  等审批/等输入/阻塞/失败/刚完成并支持批量操作；泳道看板 lane/phase 与卡片 rollup、decision gate 正确；拖拽只发真实命令，
  服务端拒绝时卡片回弹，不产生第二套状态；任一视图处理审批后其他视图 1s 内消失/更新。
- 子代理树：父会话 attach 后能看到已有子会话及后续 spawn/finish；子会话审批回父会话队列并可多端处理；
  卡片/列表只显示摘要，打开按需 `subagent.get`；“执行器失联”与“任务仍在跑”分开显示。
- 移动与断线：首屏 ≤200KB；子代理按需详情；replayable 旁观端在他人发送时显示占位、控制事件必达；终端单写者租约提示；
  草稿保留与失败重试；冷启动/切后台恢复符合 §2.2 清单。
- 多机/设备（如启用）：配对单次 + 过期 + 确认，secret 只在 fragment 不进 query/日志；二次使用失败、可取消、可撤销；
  relay 断开不丢本机任务；非授权设备/角色不能发写命令；`callers.phone` 类方法白名单与 scope/capability 门控生效；
  推送载荷只带会话/任务/原因/引用，不带正文；presence 路由抑制发起端（如实现）；权限模式不得被客户端放大越过 sandbox 上限。

**S4/P3（按项立项的增益，验收随立项）**
- Orca：diff 行内批注以 `review.annotate`/结构化 `annotationRef` 回传，不要求复制整段 diff；decision gates/rollup/CLI 对等生效。
- Happy/多人/语音/多模型：受邀成员同看同 steer 有归属与角色（查看者/参与者），可撤销；分享链接重建 canonical 地址；
  语音指令落为 `turn.submit`/steer 且有排队/去重；`subagent.spawn` 指定 harness/provider 时父会话仍可审批；
  可选 E2E relay 下服务端不解析正文、推送脱敏；自托管可替换。

---

## 5. 风险与未决问题

1. **ACP 兼容漂移**：T3 先协商 ACP v2 预览再回退 v1；Paseo 的 ACP 目录按版本钉死（Grok 条目 0.2.11）并会提示版本漂移；
   HAPI 依赖 `_x.ai/*`。P0 冒烟要记录每个客户端的完成度与不支持项，避免“能连上”误判为“全功能”。
2. **客户端内置入口变化**：T3 内置 “Grok Build” 已改 Cursor SDK（`providers-grok.md`），将来可能改回或彻底移除；应使用通用 ACP 入口，
   不依赖其 Grok 专属路径。
3. **许可证**：HAPI 为 AGPL-3.0（网络使用触发源码义务）；如需魔改或分发，先定策略。Paseo Apache-2.0、T3 MIT 更适合直接集成/二次开发。
4. **第三方账号/中继**：T3 Connect / Paseo Relay 会经过账号服务；自托管优先（LAN/Tailscale/SSH/自建 relay），
   文档已明确手机端/桌面端安全边界（T3 route 不可信提示、ZCode relay 不解析业务、HAPI WireGuard+TLS）。
5. **事件 fallback 与 rewound transcript**：`updates.jsonl` 会被 rewind 过滤；网关回放/snapshot 必须复用同一过滤与 `eventId` 去重，
   否则会出现“快照含被撤回内容”。（现有 `leader/server.rs` 的 `buffer_flush_drops_replay_overlap_by_event_seq` 可参考。）
6. **网关与 leader 的生命周期**：`grok agent serve` 与 `leader` 已有不同进程模型；需明确网关挂在 agent 进程内还是独立进程，
   避免双写会话存储/双事件源。建议先与 agent 同进程（单一 event bus）或作为 leader 之上的薄层。
7. **未能实测项**：所有 UI 与 grok2 的真实握手、Windows 下 Paseo/T3 daemon 行为、T3 的 ACP v1 回退是否覆盖 fork 的能力集，
   Happy/Orca 的界面与协议细节（仅读文档/源码摘要）、Pi Roam 工作区（2027-01-02 已按 main `fb582c9f` 源码/CHANGELOG 复核，仍未实机运行），均需在 P0 冒烟或原型验证中确认。
8. **T3 上游高速迭代与裁剪 rebase**：T3 迭代快、V1→V2 迁移与 provider/UI 重构频繁；fork 以 pin commit 冻结、不做双写同步，
   但安全修复需手工回灌，裁剪清单在每次 rebase 后要复核（MIT 保留版权/NOTICE）。**传递依赖风险**：删掉顶层包仍可能被 UI 组件
   间接拉回 telemetry/预览浏览器/diff worker/provider SDK；S2-1/S2-7 必须检查依赖图与运行时外联，不只删目录。
9. **T3 社区 issue 证据会过期**：表中引用的 issue 部分已 closed/修复（如 #695/#7338 为旧版报告），我们按“机制是否仍存在”决定
   裁剪/整改；fork pin 后需按该 commit 抽检，不把已修问题当现存缺陷，也不因已关闭就默认机制消失。
10. **Happy / Orca / Pi Roam 仅作原型参照**：Happy（MIT）是原生 Swift/Kotlin 双栈 + 自有 server/relay/E2E 会话协议，接入 grok 需改
    其后端或做桥；README 称多模型（含 Grok）/ACP harness 复用订阅等为 B 级，未逐项核源码；其语音方案使用构建期注入的
    ElevenLabs public agent ID，自述“不是鉴权、计费归 owner、本地限额可重置”，如吸收语音须换成短时 token 服务，不能照抄该信任模型。
    Pi Roam 已复核 2027-01-01 main `fb582c9f`（release `v1.12.0`，2026-12-25），文档仍自称 experimental；Orca 形态重；均不作为依赖。
11. **薄前端漂移风险**：T3 子集仍带 client-runtime/store，容易把队列、审批、任务 rollup 或状态推断写回前端；需以 §3.8 职责边界
    和 §4 验收约束（前端只渲染投影/乐观项，状态由 gateway 驱动）；新视图（Inbox/泳道）不得另建状态源。
12. **E2E 与 daemon 侧投影的边界**：若做 Happy 式服务端不可见加密，gateway 的搜索/attention/usage 聚合/推送摘要只能基于密文或
    受限索引，可能与看板能力冲突；因此 E2E 仅作为可选多机 relay（S4-5）设计，默认本机 daemon 明文运行，推送只带元数据/引用。
13. **工作场景偏好排序**：Happy 的共享/语音/多 harness 等按“可能适合”列入 S4-5，优先级需用户按实际工作流拍板；
    短期主线仍按 S0–S2（跨端薄前端 + 协议）推进。

---

## 6. 参考来源

**本仓库（读码/文档，A）**
- 对外协议与 ACP：`crates/codegen/xai-grok-shell/src/agent/mvp_agent/acp_agent.rs`（initialize/扩展分发/usage）、
  `crates/codegen/xai-grok-shell/src/agent/server.rs`（WS serve）、`crates/codegen/xai-grok-shell/src/leader/{server,protocol,transport}.rs`
  （多客户端扇出、交互缓存、eventId 缓冲、UDS/named pipe）。
- 会话与重放：`crates/codegen/xai-grok-shell/src/session/storage/replay.rs`、`.../agent/mvp_agent/replay.rs`、
  `.../agent/mvp_agent/session_setup.rs`（`_meta.cursor`）、`crates/codegen/xai-grok-shell-base/src/util/event_id.rs`。
- 审批：`crates/codegen/xai-grok-shell/src/session/pending_interaction.rs`、`.../leader/server.rs`（interaction broadcast/replay/first-answer）。
- 看板/roster：`crates/codegen/xai-grok-shell/src/agent/roster.rs`、`.../agent/handlers/session.rs`（`x.ai/sessions/list`、`x.ai/session/list`）。
- 查询面：`.../extensions/{session_updates,session_state,usage,task,background_task,subagent_message,terminal,worktree}.rs`、
  `crates/codegen/xai-grok-session-events/src/types.rs`（`events.jsonl` 生命周期事件）。
- 文档：`docs-local/dsh-desktop-architecture.md`、`docs-local/agent-bot-design-survey-2026-12/README.md` 与
  `hapi-multi-device-addendum.md`、`docs-local/scheduled-headless-runner.md`、
  `D:\CODE\ai\agent-teams-docs\hapi-grok-build-web-shell-task-gui-architecture.md`（HAPI × grok 设计，v1.0）、
  用户提供的协议草案 `markDown1798363160486.md.txt`。

**参照项目（本机仓库或远端官方文档）**
- ZCode（`zai-org/ZCode`，本机 `D:\CODE\ai\zcode`）：`docs/zcode-protocol.md`、`docs/conversation-product-protocol.md`、
  `docs/architecture/{architecture,communication-protocol-layers,rpc,zcode-code-architecture-overview}.md`、
  `docs/web-remote-control/{web-remote-control-architecture,task-realtime-sync,snapshot-byte-budget,mobile-task-home-design}.md`、
  `docs/mobile-remote-control-android.md`。
- T3 Code（`pingdotgg/t3code`，2026-12-27 读）：`docs/internals/{00_glossary,01_architecture,03_providers,05_remote,09_connection-runtime,11_mobile-layout}.md`、
  `docs/user/{remote-access,providers-acp,providers-grok}.md`（GitHub raw 读取）。
- T3 Code 社区 issue（`https://github.com/pingdotgg/t3code/issues/<n>`，2026-12-27 经 `gh api search/issues` 查；状态会变）：
  遥测/隐私 #4123 #1397；`statev2.sqlite`/磁盘 #44317 #24789 #28903；后台资源 #11222 #18165 #16827 #3884 #2646 #42123 #4198；
  账号/relay/配对 #16810 #50657 #26840 #14070 #37602 #8341；provider/迁移 #14871 #41973 #50247 #43955 #47957 #41929 #11458 #11790 #29992；
  时间线 UX #20366 #3925 #8879 #27443 #1048；慢/用量 #695 #7338（部分已 closed/修复，按机制复核）。
- Paseo（`getpaseo/paseo`，2026-12-27 读）：README、`docs/architecture.md`、`docs/protocol-compatibility.md`、
  `docs/custom-providers.md`、`public-docs/providers/index.md`、`packages/app/src/data/acp-provider-catalog.ts`（Grok 条目）。
- HAPI（`tiann/hapi`，2026-12-27 读）：README、`docs/guide/{how-it-works,agents}.md`、
  `cli/src/agent/agentLaunchCommand.ts`、`cli/src/grok/{grokLocal,grokLocalLauncher,runGrok}.ts`、`LICENSE`。
- OpenChamber（`openchamber/openchamber`）：README、`packages/docs/content/docs/integrations.mdx`、`connect-devices.mdx`。
- OpenCode（`anomalyco/opencode`，本机 `D:\CODE\ai\opencode`）：`packages/server/src/handlers/event.ts`、
  `packages/protocol/src/groups/*`、`packages/server/src/handlers/*`。
- qwen Web Shell（本机 `D:\CODE\ai\qwen-code` @ `85631a3d`）：`docs/design/web-shell/*`、`packages/web-shell`（`client/App.tsx` 20,382 行）；
  `docs-local/agent-cli-tracking/notes/{qwen-code-2026-12,qwen-code}.md`。
- Orca（`stablyai/orca`，MIT，★216,026，2026-12-27 读）：`README.md`、`docs/ARCHITECTURE.md`、`docs/GLOSSARY.md`、
  orca.dev 文档摘要（`OrcaRuntimeService`/`orcad`、execution host id、`callers.phone`、Needs you、diff 批注、surfaces、CLI 对等）。
- Happy（`slopus/happy`，MIT，★25,208，2026-12-27 读）：`README.md`、`docs/{protocol,session-protocol,encryption,realtime-sync-and-rpc,multi-process,cli-architecture,api,permission-resolution,chat-list-scrolling,layout-core,full-screen-steps,desktop-pairing,agent-voice-call,voice-architecture,roadmap}.md`、
  `docs/plans/generic-acp-runner.md`、`packages/happy-android/.../shares/Shares.kt` 与 `agent/HappyShareLinks.kt`、`packages/happy-wire`（B：README 多模型/多人宣称未逐项核源码）。
- Pi Roam（Earendil，`earendil-works/pi` main `fb582c9f`，2027-01-01；release `v1.12.0` 2026-12-25，2027-01-02 读）：`apps/roam/CHANGELOG.md`（Unreleased）、`docs/{pi-roam,harness,performance}.md`、提交记录（A；仍 experimental，不作依赖）。2026-12-27 旧读为 `docs.earendil.com/pi/latest/roam.md` 与发布公告（B）。
- Pi 生态：`agegr/pi-web` README、`jmfederico/pi-web` README、`BlackBeltTechnology/pi-agent-dashboard` README（2026-12-27 读）。

**局限**：未运行任何候选 UI（含 Happy/Orca/Pi Roam/T3/Paseo/HAPI）；星标、许可、issue 状态与 README 描述随时间变化；
T3/Paseo 对 ACP 的具体能力要求需按 P0 冒烟逐项核实；A2UI 仅按通用“agent→UI 声明式协议”类别对照（C，未做源码评测）。
