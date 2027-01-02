# 项目工作规则（LOCAL fork）

> **订阅约束（2027-01-01，用户要求）：** 不购买 xAI 订阅；依赖 xAI 订阅/服务端付费能力的功能（如 hosted `code_interpreter`、`service_tier=priority`）后续不再考虑。

> **本地构建/检查禁令（2026-11-28，用户拍板）：** 本机禁止运行
> `cargo build` / `cargo check` / `cargo test`、`scripts-local/ctest.sh` 或
> 等价编译命令，除非用户当次明确授权。构建会占用用户的存储与时间；
> 验证一律走 CI 或只读代码审查（`rg`/读文件/脚本分析）。

## 🔄 Handoff 摘要

### fork-harness-efficiency-special — active（H1 v1.0.89 已发）
- **状态：** 账本 v2 随 v1.0.88 发版；H1（队列行 Send now → 插话）随 v1.0.89 发版；P2 因 97% 缓存命中暂缓，P3 转 code mode（参考 OpenCode/pi/psychoscript；运行时候选见 `docs-local/codemode-port/pi-and-runtime-2026-12-11.md`）。见 `docs-local/harness-efficiency-special-2026-12/README.md`。

### harness-cost-p0-p1 — in-progress（长程观察）
- **当前状态：** P0~P1、replay diet、冷窗口 microcompaction 已发版；v1.0.89 已部署（`grok 1.0.89 (32343bbc96d8)`），运行中 TUI 仍为 1.0.88，重启后生效。
- **关键证据：** `docs-local/token-economy-port/p1-observation-2026-11-26.md`（首阶段：长回合输入成本 -9~-27%，命中中位 99%）；`replay-diet-2026-11-21.md`；release 46120857404 双绿，v1.0.86 Windows zip sha256 `18589be8…` 已核对；PATCHES 七十九~八十二期。
- **验收标准：** 长程会话 `shell.relay_compact.relay_summary_verbatim_missing`、`shell.idle_wait_compact.fired/skipped` 与 `shell.idle_microcompact.fired/skipped` 可观测；P1 按 §3.5 验收；replay diet A/B 用 `[compaction] replay_diet` 开关。
- **详情指针：** [`.handoff/harness-cost-p0-p1.md`](.handoff/harness-cost-p0-p1.md)

### llm-protocol-compat — active（真实端点待 key）
- **当前状态：** v1.0.87 已提交、CI 双绿、发版、三处部署；本地 mock 的流式 Responses+Chat 均 PASS；`apikey.casa` 返回 `API_KEY_DISABLED`。
- **关键证据：** build `46920607378`、release `46926313546`；zip sha256 `20a2c47f…`、binary `ce59a6b2…`；PATCHES 八十三期。
- **验收标准：** 未知非终止帧不再终止回合；换可用 key 后复跑 `apikey.casa/v1`。
- **详情指针：** [`.handoff/llm-protocol-compat.md`](.handoff/llm-protocol-compat.md)

### scheduled-headless-runner — active（S1–S3 随 v1.0.99 发版部署，S4/偏差待续）
- **当前状态：** `grok schedule` S1–S3 随 v1.0.99（`4bbc1aed`）发版并部署；S4（`/schedule` 页面、通知、TUI inbox 认领、三平台 timer 冒烟）与偏差（DPAPI、trial run、gate 首错投递、`keep_sessions` 裁剪）待续。
- **关键证据：** build `49955621649` 双绿；release `49960097142` 4 资产；exe sha256 `0341e6c8…`；PATCHES v1.0.99 节。
- **详情指针：** `docs-local/scheduled-headless-runner.md` §13、`docs-local/PATCHES.md` v1.0.99 节。

### codemode-m3 — active（v1.0.105 已发并部署，含 v1.0.98/104 内容，待活体验收）
- **当前状态：** M1/M2 随 v1.0.91；M3 随 v1.0.92；`[codemode] enabled` 随 v1.0.93；P0/P1/P2 随 v1.0.95 与 v1.0.96 声明发现/参数别名/详细 help/排序 search、Skill/后台任务脚本化；v1.0.97 账本+/stats 汇总、按次 `timeout_ms`/`max_output_bytes`、cell 上限/空闲回收；v1.0.98 BM25 搜索排序、单工具声明 1 KiB 上限、首行 pragma 限额；v1.0.104 压缩后 store 键摘要提醒（`CodeModeStoreIndex` + `## Code Mode Store`）、`store(..., desc)` 可选描述、超限返回值结构化缩短 + 完整 JSON 落盘 `tool-outputs/codemode-*.json` 随 v1.0.104（`6791f26c`）发版，v1.0.105 已三处部署（含上述内容）；用户级 `GROK_CODEMODE=1` 仍在。
- **关键证据：** v1.0.104 build `51958878909` 双绿（含 v1.0.98 的 `39da6f01` 修复）、release `51967627083` 4 资产，zip sha256 `7d3f190e…`、exe sha256 `e7a96a57…`；v1.0.98 build `49794206273` 双绿、release `49800336197` 4 资产；PATCHES v1.0.98/v1.0.104 节。
- **验收标准：** 脚本可读/写/编辑/终端/MCP、取消不悬挂；hook/permission/plan 拒绝可见；`grep` 别名与 `**{"-i":...}`、`help("name")`/`search(query, limit=10)` 排序、direct-only 标记、Skill/后台任务脚本化、合成 ACP 进度行、exposure/model gating、cells/store、同步/异步互操作待活体验收；v1.0.98 BM25 排序、单工具声明 ≤1 KiB 截断提示、首行 `# @codemode:`/`# @options:` 限额与非法 pragma 报错待活体验收；v1.0.104 压缩后 store 摘要、desc 覆盖/None 保留、超限返回值结构化缩短与 `tool-outputs/` 落盘续读、落盘失败只报告待活体验收。
- **Friction 记录：** 使用 `codemode` 时遇到违反直觉的描述/schema/错误文案，追加到 `.grok/skills/codemode-friction/references/friction-log.md`（skill `codemode-friction`）。
- **详情指针：** [`.handoff/codemode-m3-2026-12-13.md`](.handoff/codemode-m3-2026-12-13.md)、`docs-local/codemode-port/adoption-2026-12-15.md` §6–§9、`docs-local/minimax-code-2026-12/README.md` §1.4/§6、`docs-local/PATCHES.md` v1.0.104 节。

### compaction-handoff-2026-12-13 — active（v1.0.91 已发）
- **状态：** 有界交接卡 + `.handoff` 全量历史/索引 + zcode 式 21k–32k token 硬帽随 v1.0.91 发版并部署（binary `3e264af5…`）；输入裁剪按缓存净收益暂不做。详情：`docs-local/compaction-handoff-2026-12-13.md`。

### tool-call-accuracy — active（v1.0.100 已发并部署，待活体验收）
- **当前状态：** `run_command`/`run_terminal_cmd` 别名 → `run_terminal_command`（静默、exact-first、不广告）、未知工具大小写/近似拼写提示、`read_file` 参数别名 `file_path`/`filePath`/`path`、已知工具非法 JSON 明确归因随 v1.0.100（`c6660ed6`）发版并三处部署（binary `02cd43dc…`）；运行中 TUI 重启后生效。
- **关键证据：** build `50308629248` 双绿；release `50314588911` 4 资产；PATCHES v1.0.100 节。
- **验收标准：** 活体会话 `run_command` 别名命中（`resolved tool name alias` 日志）、`read_file` 参数别名成功、未知工具提示、截断 JSON 语法错提示；暂缓 `use_tool` 平铺参数重包。
- **详情指针：** `docs-local/tool-call-accuracy-2026-12.md`、PATCHES v1.0.100 节。

### pi-fff-adoption — active（v1.0.102 已发并包含在已部署 v1.0.105，待活体验收）
- **当前状态：** P1 四项随 v1.0.101 发版；`path_not_found_hints` 默认开启与一期 grep `exclude`/多 glob 随 v1.0.102（`42eb4bfa`）发版；本机已部署 v1.0.105（含 v1.0.102 全部修复，binary `6e9cb5b8…`），运行中 TUI 仍为旧映像，重启后生效待活体验收。
- **关键证据：** build `50791831195` 双绿；release `50802035462` 4 资产；Windows zip `f08d1b76…`、exe `1d3ae0b4…`；v1.0.103 build `51788560220`/release `51794700344`；PATCHES v1.0.102/v1.0.103 节。
- **验收标准：** 重启 TUI 后验路径错误 `Similar paths in repository`（≤3 条）、grep `glob` 数组/exclude 生效且单字符串兼容、空/`.*` 拦截与 Content footer 不回归；用例见 handoff。
- **详情指针：** [`.handoff/pi-fff-adoption.md`](.handoff/pi-fff-adoption.md)、`docs-local/pi-fff-adoption-2026-12.md` §3.2/§3.3、PATCHES v1.0.102 节。

### domestic-cli-absorption-2026-12 — active（v1.0.107 已发并部署，第 1–7/9/10 项完成，第 8 项条件挂起，待活体验收）
- **当前状态：** 第 1 项流内回复循环守卫（record-only）随 v1.0.103；第 2 项 codemode 压缩后 store 键摘要 + 超限返回值落盘随 v1.0.104；第 3 项工具结果 `is_error` 贯通、第 5 项循环检测同错族 + Code Mode 子调用投影，以及穿插小件（R6 `[skills]` 热重载、R7 前台长 `sleep` 拦截、MiniMax §2.5 编辑行号前缀重试）随 v1.0.105；第 4 项推理投影卫生 + 400 一次性修复重试（`reasoning_reset` 持久化）、第 6 项 Kimi 压缩链路与缓存 P1/P2 随 v1.0.106；第 7 项后台 subagent 停滞提醒（`shell.subagent_stall.*`）、第 9 项压缩后文件正文回补（read ledger + `## Restored Files`）、第 10 项 `search_tool` 查询面 + MCP `pending/needsAuth/failed` 状态事实与 grace 量测日志（`shell.mcp_startup_grace.done`）随 v1.0.107（`7b5876a1`）发版并三处部署；第 8 项维持条件项（前缀指纹审计 + grace 命中率量测）。
- **关键证据：** 第 1 项 build `51788560220`/release `51794700344`；第 2 项 build `51958878909`/release `51967627083`；第 3/5 项与小件 build `51979779305`/release `51984929892`；第 4/6 项与缓存 P1/P2 build `52054109157`/release `52057661176`；第 7 项（`52071805519` 修复 `b5be16d5`）与第 9/10 项 build `52075499972` 双绿（head `7b5876a1`）/release `52079957691` 4 资产、exe sha256 `bb0e0709…`，`--version` = `grok2 1.0.107 (7b5876a1424e)`；PATCHES v1.0.103–v1.0.107 节。
- **验收标准：** 重启 TUI 后验 v1.0.107：第 7 项无进展 15 分钟提醒/等审批暂停/投递前复验与日志；第 9 项压缩后 `## Restored Files`（5 文件/5k/50k/deny/删除/冷恢复）；第 10 项 `search_tool` 查询语法与 `pending`/`needsAuth`/`failed`、`next_offset`、`oversized`、空命中 `available_servers`，并看 `shell.mcp_startup_grace.done` 命中率；并续验 v1.0.106 与 v1.0.103–v1.0.105 未验项（详见 PATCHES 各节）；10 项顺序与后续任务单见 handoff。
- **详情指针：** [`.handoff/domestic-cli-absorption-2026-12.md`](.handoff/domestic-cli-absorption-2026-12.md)

### cache-strategy-p1p2 — active（v1.0.108 已发并部署，待活体验收）
- **当前状态：** P1 完整历史单 pass 优先、P2 账本加固随 v1.0.106（`ad018bff`）；v1.0.108（`38d149ab`，含 `72ab1dd8`）修复 v1.0.106 单 pass 用保守估算裁历史导致前缀断裂的回归（实测放得下即保留完整 `Verbatim` 历史），并完成同类缓存前缀对齐审计：纯读 `get_wire_conversation()`（in-history 冻结头 + 按历史长度锚定快照、跨轮重建）、compaction/prefire/pass2/overflow/`/btw`/title 改读 wire 视图、`effective_turn_tool_specs()` 统一主请求/压缩/`/btw` 的 forked/子代理工具投影；余 pass2 前缀复用、前缀指纹关联与 P3 provider miss 定位待后续。
- **关键证据：** v1.0.108 build `52121226486` 双绿/release `52130820026` 4 资产；PATCHES v1.0.108 节；`docs-local/cache-strategy-port/ledger-cache-breaks-2026-12-27.md` §5.1–§5.2 审计与教训。
- **验收标准：** 重启 TUI 后 400k 窗口压缩请求 `cached_prompt_tokens` 回到 ~99%（非 12,032）且 `two_pass_used=false`；提示/记忆变更后主回合与 `/btw`/title/压缩请求前缀保持一致；`cache-breaks.jsonl` 新行带 `cachedDropTokens`，`prompt_tokens=0` 不写行/不覆盖锚点，`cachedAfter >= cachedBefore` 记 `dilution` 且 `/stats` 不计。

### oppi-pi-rich-p1 — active（v1.0.109 已发并部署，待活体验收）
- **当前状态：** P1 五项随 v1.0.109（`23508dc5`）发版并三处部署：编辑 diff + write 计数；bash `\r` 折叠、1/3 头+2/3 尾行边界截断与行号 marker、`.full.log` 快照与续读提示、超时/`[took X]` 提示；图像结果带路径；参数别名补齐与缺参全量提示。P2-2（`service_tier=priority`）与 P2-3（hosted `code_interpreter`）按订阅约束放弃；P2-1（`edits[]`）与 P2-4（事实优先级提示句）待拍板。
- **关键证据：** build `53153288443` 双绿（head `23508dc5`）；release `53158159622` 4 资产，Windows zip sha256 `4f0cfa5f…`，exe sha256 `52af204f…`，`--version` = `grok2 1.0.109 (23508dc5cba7)`；PATCHES v1.0.109 节。
- **验收标准：** 重启 TUI 后验 `search_replace` diff/截断提示与 `replace_all` 次数、`write` 行列计数、图像 `Image <path> [<mime>]`、bash 进度折叠/行号范围/快照续读/超时文案/`[took X]`、全部参数别名与缺参缺失+未知+期望清单；并观察编辑后紧邻 `read_file` 重读是否减少。
- **详情指针：** `docs-local/oppi-pi-rich-adoption-2027-01.md`、PATCHES v1.0.109 节。

### webui-lan-m1 — active（v1.0.110 已发并三处部署，M1 LAN 网关 + 看板/Inbox/Outbox；待活体验收）
- **当前状态：** 新 crate `xai-grok-gateway`（`grok-gateway/1` 领域协议 + ACP stdio 子进程桥接 + 原生 ES module 薄壳 WebUI 嵌入）与 `grok agent gateway` CLI 接线随 v1.0.110（复用 tag 指向修复提交 `1b25bbfd`，含启动死锁修复）发版并三处部署；本机实机冒烟与浏览器 E2E（配对、建会话、发消息 `pong`、看板/收件箱/发件箱、刷新重连、390 移动视口）通过；TCS Debian 薄桥接层本轮只写契约（不透明信封缓冲 + 游标/ACK + RPC 透传，不持业务状态机），T3 Code fork 保留为后续可选渲染层。
- **关键证据：** build `53306038574` 双绿（head `1b25bbfd`）；release `53312601537` 4 资产（旧 tag/release 已替换），Windows zip sha256 `859a0f2f…`、exe sha256 `38123d3e…`、`--version` = `grok2 1.0.110 (1b25bbfda17e)`；首次 tag `edc0faef` 实测 `initialize` 30s 超时死锁已由 `1b25bbfd` 修复；PATCHES v1.0.110 节。
- **验收标准：** 启动/配对/CSP/同源基础、建会话、发消息流式（思考折叠）、看板/收件箱/发件箱渲染、刷新重连与 390 视口已实测；余：收件箱四类交互（权限/提问/计划/elicitation）经真实 agent 回包与跨端 1s 内移除、TTL 清扫、跨源 Origin 拒绝；会话详情 refs 懒加载/older 保滚动/插话（`_x.ai/interject`）/队列立即发送/停止；弱网重连/resync/agent 退出；移动端真机；详见 PATCHES v1.0.110 节。
- **详情指针：** `docs-local/cross-device-protocol-2026-12/webui-lan-m1.md`、`ui-fork.md`、PATCHES v1.0.110 节。

### 未验证事项
- [ ] v1.0.110 活体验收：启动/配对/CSP/同源基础、建会话、发消息流式（含思考折叠）、看板/收件箱/发件箱渲染、刷新重连、390 视口已由本机浏览器 E2E 通过；余四类交互回包与 TTL、跨源 Origin 拒绝、refs 懒加载/older 保滚动/插话/队列/停止、弱网重连/resync/agent 退出（详见 PATCHES v1.0.110 节）
- [ ] v1.0.109 活体验收：编辑 diff/截断提示与 `replace_all` 次数、`write` 行列计数、图像路径文案、bash `\r` 折叠与 1/3-2/3 行号 marker/`.full.log` 快照续读/超时与 `[took X]`、参数别名（含秒→毫秒）与缺参全量提示（详见 PATCHES v1.0.109 节）
- [ ] v1.0.108 活体验收：压缩请求 `cached ~99%`/`two_pass_used=false`（不再 12,032）、提示变更与 `/btw`/title/压缩前缀对齐、promptId 回显与插话幂等认领（详见 PATCHES v1.0.108 节）
- [ ] v1.0.107 活体验收：第 7 项停滞提醒（`shell.subagent_stall.reminder_enqueued`/`dropped`；等审批暂停、结束/新进展不投递）、第 9 项压缩后 `## Restored Files`（≤5 文件/单文件 5k/2000 行/总量 50k/deny 不弹窗/已删跳过/冷恢复不读盘）、第 10 项 `search_tool` 查询语法与 `pending`/`needsAuth`/`failed`/`next_offset`/`oversized`/`available_servers` 及 `shell.mcp_startup_grace.done`（详见 PATCHES v1.0.107 节）
- [ ] v1.0.106 活体验收：推理投影卫生/400 剥离重试与 `reasoning_reset`；压缩首条用户消息/窗口挤压收缩占位/实测计数；缓存 P1 单 pass 命中与 P2 账本字段（详见 PATCHES v1.0.106 节）
- [ ] 连续压缩交接卡验收：多代后 `summary_raw_chars` 稳定、`summary_capped` 仅超预算；`.index.jsonl` 行区间可定位；压缩请求 `cached_prompt_tokens > 0`
- [ ] `/stats` 行抽样（composition 字段已落盘）
- [ ] replay diet A/B：默认开（7d 20 次事件）；显式设 true/false 后用新会话对照
- [ ] relay 已见 2 次（24 条缺 1）；idle-wait 0 fired 根因=outstanding_tasks 门控；冷窗口 diet 已部署
- [ ] 冷窗口 microcompact 后续：16 fired/27 skipped 已见；看下一条 prompt 是否新增 cache 未命中
- [ ] `apikey.casa/v1` 真实端点验证 — key 返回 `API_KEY_DISABLED`；本地 mock 流式 Responses/Chat 已 PASS，换 key 后复跑 `D:\tmp\verify_grok_protocol.py`

## 代码理解（2026-10-03）

优先 cbm（`codebase-memory-mcp cli`，项目 `D-CODE-ai-grok-build-proxy`）：进入陌生子系统先
`get_architecture` 或 `query_graph` 拿结构地图，再读代码；grep/Read 补充。
codegraph 全量索引在本机（HDD）试跑过慢、已清理；需要时按 crate 临时建
scoped 索引。用法与陷阱：`~/.zcode/skills/cbm/SKILL.md`、
`docs-local/code-index-setup.md`。

## 分支与推送（MANDATORY）

- 直接在 `main` 施工，不开新分支：功能/修复/重构都提交 main，CI 绿后按 `vX.Y.Z` 打 tag。
- 一次推送一批：攒改动 → 一次 push → 红就修完再推；禁止一个提交一次 build。
  docs-only 改动被 `build.yml` 的 `paths-ignore` 跳过，不触发 CI。
- main 红了当班修：拿失败日志先分族（下节），修完连同原因再推。
- 历史 `feat/local-*` 分支只作考古；不再新增，存量 PR 按原样验收。

## 调试时间成本（MANDATORY）

一切调试先算时间账，优先长期时效：

1. **先分族再动手**。失败常成族（几十个同根因），按报错分族、一族一策，禁止逐个盲修。
   先读码、grep、看既有 CI 日志；确需运行时证据时先向用户申请，不要自行开构建。
2. **一次批量收集信息**。禁止"改一行→全量→再改一行"；一轮改完再交 CI。
   构建/测试输出不接 `tail`/`head` 管道，完整落盘后再检索。
3. **临时目录不走 C 盘**。需要落盘时用 `D:\tmp` / `D:\cargo-tmp`，用完即删。
4. **上游同步会覆盖同步文件**。对同步文件打的 LOCAL 补丁（cfg 门控等）必须在
   `docs-local/PATCHES.md` 有据可查，便于同步后重放。
5. **A/B 先算成本**。优先零编译证据（读码、既有 CI 日志、grep）；确需运行时对照时
   用已构建产物或并入唯一一轮 CI，禁止为对照单独多烧一轮构建。
6. **已验证的主题立刻提交**。失败重试与提交推送解耦，绿一块走一块。
7. **清理**。用户要求或收口时，删除本轮 `target/debug` 对应产物与
   `D:\cargo-tmp`，保留 `target/release` 与用户备份。历史 Windows 测试门禁/
   `win-skip.txt` 规则见 `docs-local/WIN-TEST-GATE.md`，仅在用户授权构建时使用。
8. **缓存前缀对齐（MANDATORY）**。与主请求共享缓存的请求（compaction / two-pass /
   prefire / btw / title）必须复用主请求形状：`get_wire_conversation()`（in-history
   冻结头 + 锚定快照）与 `effective_turn_tool_specs()`（forked/子代理投影）；
   “完整历史放得下”的实测判定与裁剪输入的保守估算必须同源，实测放得下不得再裁
   前缀。教训与审计见 `docs-local/cache-strategy-port/ledger-cache-breaks-2026-12-27.md`
   §5.1–§5.2。

## 记录与归档

本文件只放仍生效的规则与一行式活跃待办；过程记录、发版流水、已完成事项进
`docs-local/` 专题或 `docs-local/archive/`。

- 新待办一行：`- 主题 — 状态；指针`；完成后当轮删除，详情归档。
- 一次性记录收口当天移入 archive，索引只追加。
- 引用文件/链接前先核对存在。
- 预算：本文件 ≤10 KB、待办 ≤50 条；超了做治理并留快照。
- 治理前快照：`docs-local/archive/agents-md-snapshot-2026-11-20.md`（本次）；
  历史：`agents-md-snapshot-2026-11-16.md`、`agents-md-todo-handoff-snapshot-2026-11-13.md`。

## 活跃待办（2026-11-20）

### 施工中
- webui-lan-m1 — v1.0.110 已发并三处部署（复用 tag，含网关启动死锁修复）；实机网关冒烟与浏览器 E2E 通过，余交互/TTL/弱网/插话/队列验收；TCS 薄桥接契约已留、T3 fork 保留；`docs-local/cross-device-protocol-2026-12/webui-lan-m1.md`、PATCHES v1.0.110 节。
- domestic-cli-absorption — v1.0.107 已发第 7/9/10 项（subagent 停滞提醒、压缩后文件正文回补、`search_tool` 查询面 + MCP 状态事实）；第 1–7/9/10 项全部完成，第 8 项条件挂起（前缀指纹审计 + grace 命中率量测），见 [`.handoff/domestic-cli-absorption-2026-12.md`](.handoff/domestic-cli-absorption-2026-12.md)。
- codemode 落地 — M1/M2 随 v1.0.91、M3 随 v1.0.92、`[codemode] enabled` 随 v1.0.93、P0/P1/P2 随 v1.0.95（`93e969f9`）、声明/别名/help/search 随 v1.0.96（`07f82d4d`）、账本+`/stats`/按次限额/cell 治理随 v1.0.97（`c2b58606`）、BM25/1 KiB 声明上限/首行 pragma 随 v1.0.98（`39da6f01`）、压缩后 store 摘要+超限返回值落盘随 v1.0.104（`6791f26c`）；余活体验收、worker 子进程隔离；`codemode-port/adoption-2026-12-15.md` §6–§9。
- 订阅到期体验 + 启动/退出 span — v1.0.80 已部署，待活体验收；PATCHES 76、`startup-perf/span-plan.md` §10。
- 启动 500ms 目标 — v1.0.82：首帧 193/203ms、session 304ms；余 `tool_registry` 130–151ms、`skills` 42–63ms；PATCHES 78、`startup-perf/README.md` §5。
- 客户端循环检测后续 — MiMo 跨 turn `ignored` 裁剪、请求级修复持久化等 dump；B/C 组未开工；PATCHES 75、`agent-cli-tracking/TODO.md` ①。
- token 经济二轮 — P1 首阶段台账（11-22–26）已出：长回合输入成本 -9~-27%、命中中位 99%；idle-wait 0 fired 已定位为 outstanding_tasks 门控，冷窗口 diet 已部署待验收；待 12-10 或 10 个长会话续观；`token-economy-port/p1-observation-2026-11-26.md`。
- 冷窗口 microcompaction — v1.0.86 已发版，v1.0.91 已部署；验收 `shell.idle_microcompact.fired/skipped`；PATCHES 八十二期。
- replay diet — v1.0.85 开关已发；本机未设该键（默认开，7d 20 次事件）；A/B 仍待新会话对照；PATCHES 八十一期。
- IP 端点自签证书放行 — `feat/local-insecure-tls-ip-hosts` 待合；`[network] insecure_tls_hosts`。

### 待活体验证
- 循环检测（`/loop-detect abort|record`、`/stats` 汇总行、`~/.grok/cache/loop-detect.jsonl`）。
- 视觉桥、空闲自动压缩、cache P1/P2 触发后首轮命中、`/usage` 额度估算口径。
- `/stats` 的 `g` 分组与断崖汇总行；`/compress-fast` 在 append 模型上的失效标记。
- LSP 四项（诊断/懒启动/rename/面板）、`[api_dump]` 落盘、09-29 同步抽查、`/usage` 套餐块。
- `/compact <instructions>`（v1.0.75 已部署）。
- 压缩完成行修复（issue `2026-12-14-compaction-post-handoff-94k`）随 v1.0.93 发版、v1.0.94 已部署：deferred 完成行改用 shell `tokens_after`；待重启后活体复核。
- 定时任务 immediate fire 修复 — v1.0.94 已部署：重启后新建带 `fire_immediately` 的任务验一次触发且 pending 清零（当前无任务）。
- `/loop` 墙钟日程 — v1.0.90 已发、v1.0.94 已部署，重启 TUI 后验收 `weekdays 19:00`；host 定时器 S1–S3 随 v1.0.99 发版部署（见 `scheduled-headless-runner.md` §13）。
- 定时任务 host S1–S3（v1.0.99）：重启 TUI 后验 `grok schedule add/list/status/run-now`、timer 状态与 headless/inbox 路径；偏差与 S4 清单见 PATCHES v1.0.99 节。
- codemode v1.0.96：重启 TUI 后验 grep 别名（`_i` / `**{"-i":...}`）、`help("name")` 详情、`search(query, limit=10)` 排序、direct-only 标记、Skill/后台任务脚本化；并续验 v1.0.95 的读写/终端/MCP、`[codemode]` exposure/models、cells/store、asyncio、`shell.codemode.*` 日志与合成 ACP 进度行。
- codemode v1.0.97：重启 TUI 后验 `/stats` codemode 汇总行、`timeout_ms`/`max_output_bytes` 长任务、`codemode_cell_limit` 与 `cell_idle_timeout_ms` 回收、`~/.grok/cache/codemode-usage.jsonl` 落盘。
- codemode v1.0.98：重启 TUI 后验 `search()`/`help(topic)` BM25 排序、超大 schema 单条 ≤1 KiB 并提示 `help("name")`、首行 `# @codemode:`/`# @options:` 限额（显式字段优先、非法 pragma 报 `codemode_invalid_input`）。
- 工具调用准确率（v1.0.100）：重启 TUI 后观察 `run_command` 别名、`read_file` 参数别名（`file_path`/`path`）、未知工具大小写/拼写建议、已知工具截断 JSON 语法错误提示；见 PATCHES v1.0.100 节。
- pi-fff v1.0.102（已包含在已部署 v1.0.106，待重启 TUI）：验路径错误 `Similar paths in repository` 全仓候选、grep `glob` 数组/exclude 与单字符串兼容、拦截/footer 不回归；见 PATCHES v1.0.102 节。
- v1.0.105（已包含在已部署 v1.0.106）：重启 TUI 后验 `is_error`（Anthropic body、`PostToolUseFailure` 不重复、grep exit1 不置错、旧会话冷恢复）、同错族 4 提醒/8 停与 `loop-detect.jsonl` `kind=same_error_family`（含 codemode 子调用投影）、`[skills]` 配置热重载、长 `sleep` 拦截与放行边界、`search_replace` 行号前缀重试；并续验 v1.0.103 流内回复守卫与 v1.0.104 codemode 压缩摘要/落盘；见 PATCHES v1.0.105 节。
- v1.0.106（已部署）：重启 TUI 后验推理投影卫生与 400 一次性剥离重试（`reasoning_reset` 落盘/冷恢复）、压缩首条用户消息逐字保留与超长消息整条取舍、窗口挤压 empty_response/thinking-only 收缩重试与 `[Tool result omitted for compaction]` 占位成对、压缩起止计数接近实测；缓存 P1 压缩请求 `two_pass_used=false` 且命中 ~99%，缓存 P2 `cache-breaks.jsonl` 新行 `cachedDropTokens`/`dilution`/`prompt_tokens=0` 跳过与 `/stats` 排除 dilution；见 PATCHES v1.0.106 节。
- v1.0.107（已部署）：重启 TUI 后验后台 subagent 停滞提醒（`shell.subagent_stall.reminder_enqueued`/`dropped`；等审批暂停、结束/新进展不投递）、压缩后 `## Restored Files`（≤5 文件、单文件 5k/2000 行、总量 50k、deny 不弹窗、已删跳过、冷恢复不读盘）、`search_tool` 的 `select:`/`mcp__<server>`/中文 BM25/`regex`/`namespace` 分页/32 KiB `oversized`/空命中 `available_servers` 与 `pending`/`needsAuth`/`failed`，并记 `shell.mcp_startup_grace.done`；见 PATCHES v1.0.107 节。

### 未开工 / 待拍板
- fork-harness-efficiency-special — H1 已发 v1.0.89；P2 暂缓（缓存命中）；P3 走 code mode，下个会话开始落地；见 `docs-local/harness-efficiency-special-2026-12/README.md` §5。
- workflow-pi-port P2 T2；kimicode T2b；step-code P3/P4；dsh-port P1。
- zcode 3.17.2 P1；opencode diff；webdav sync；`/dump`；startup-perf 缓解；21 套主题；harness-model-fit；agent-cli-refresh P3。
- zcode v4.0.0 增补 — R1–R7 已随 v1.0.105–v1.0.107 发版（R1 v1.0.106、R2 v1.0.105、R3/R4/R5 v1.0.107、R6/R7 v1.0.105）；R5 首提示 grace 仍待按 `shell.mcp_startup_grace.done` 量测（日志已加），R8（先量 token）/R9–R11 待续；见 `docs-local/zcode-v4-port/README.md`。
- qwen 1.0 增补 — idle cost（P0 余项）、microcompaction 规格（并入 P1）、调度闸门 Tier A 已随 v1.0.93 发版并部署（待活体验收）、Tier B 设计已定稿；`agent-cli-tracking/notes/qwen-code-1.0-2026-11.md`。

### 长期挂起
- Ctrl+Enter 幽灵气球（P2）；quota 他机对账；limit-probe T3；dump 自动清理；model-picker T2。

## 当前版本

- 本机标准 v1.0.110 `38123d3e…` 三处部署：`D:\tool-cli\grok2\grok2.exe`、`C:\Users\panda\.grok\bin\grok.exe`、`C:\Users\panda\.grok\bin\agent.exe`；argv0 输出 `grok2`/`grok`/`agent 1.0.110 (1b25bbfda17e)`。用户级 `GROK_CODEMODE=1` 仍在。运行中 TUI（PID 16792，部署前启动）仍为 v1.0.109 映像，重启后加载 v1.0.110；旧损坏构建备份 `D:\tool-cli\grok2\grok2.exe.prev-1.0.110-edc0faef`（启动死锁版；旧 v1.0.109 备份已删）。
- 发版详情与 sha256：`docs-local/PATCHES.md`（最新「v1.0.110」节，同日修复后复用 tag）。最近：v1.0.110 WebUI 多端适配 M1（`xai-grok-gateway` crate + `grok agent gateway` + 原生薄壳 WebUI：看板/收件箱/发件箱/会话详情、`grok-gateway/1` 协议与 TCS 薄桥接契约）；首次 tag `edc0faef` 网关启动死锁，已按用户要求删除旧 release/tag 并重新指向 `1b25bbfd` 重发。

## 文档地图（docs-local）

- 经济性/缓存：`token-economy-audit-2026-11/`、`token-economy-port/`（路线/下钻/TTL）、`minimax-harness-efficiency-2026-12/`、`zcode-harness-efficiency-2026-12/`（两家 harness 成本/效率）、`harness-efficiency-special-2026-12/`（立项评估）、`cache-strategy-port/`、`status-line-perf-wiki.md`、`limit-inference.md`、`usage/`、`usage-quota-estimate-todo.md`。
- harness/模型：`harness-model-fit/`、`agent-cli-refresh-2026-11/`、`agent-cli-tracking/`、`model-limits-config.md`、`dsh-port/`。
- 多端/网关：`cross-device-protocol-2026-12/`（README、webui-lan-m1.md、ui-fork.md）。
- 移植/特性：`workflow-pi-port/`、`kimicode-port/`、`step-code-port/`、`opencode-port/`、`lsp-port/`、`vision-bridge/`、`subagent-model-group-todo.md`、`port-roadmap.md`、`fork-feature-inventory.md`。
- 上游/兼容：`sync-upstream-2026-09-29.md`、`sync-upstream-2026-09-23.md`、`upstream-responses-event-compat.md`、`PATCHES.md`。
- 运维/取证：`startup-perf/`、`code-index-setup.md`、`stats-modal-todo.md`、`webdav-sync-todo.md`、`quota-pct-jump-audit.md`、`compaction-failure-rca.md`、`inspect-config-keys-todo.md`、`issues/`、`archive/`。
