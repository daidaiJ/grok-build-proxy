# pi-fff 系列插件吸收评估与 P1 实现规格（2026-12-20）

**状态：** P1 四项已实现并随 v1.0.101（`54317e84`）发版部署（2026-12-20）；build `50631752675` 与 release `50636705941` 双绿；待活体验收。P2 待用户拍板。
**来源：** `@ff-labs/pi-fff` 0.12.1（`dmtrKovalenko/fff` 的 `packages/pi-fff`）、`ShpetimA/pi-fff` 0.1.14、`@nklisch/pi-fff-compat` 0.1.3；`@sakyvo/pi-fff`（quiet 渲染 fork）与 `@t50-systems/pi-fff-plus`（Windows/多根）仅作旁证。
**命名说明：** 公开 npm/GitHub 未找到名为 `pi-fff-compact` 的包；与 `pi-fff` 常成对讨论、语义最接近的是 `@nklisch/pi-fff-compat`（精确 find/grep 语义），本规格按 compat 对照。若用户指的是另一个私有 fork，需要补其仓库地址再核对。

## 1. 结论（先读）

- 吸收**行为层**（路径解析体验、grep 防误用、结果引导、少量 prompt 引导）；保留现有 Rust 搜索栈。
- **P1 四项：** 全仓路径建议、通配符 grep 拦截、grep 下一步阅读提示（footer）、工具描述短引导。
- **P2 候选：** `find_files` 延迟工具、frecency + git-dirty 排序、grep `exclude`/多 glob、索引/daemon 卫生清单；等 P1 落地并看数据后再定。
- **明确不做：** 引入 FFF 引擎或常驻内容索引、grep fuzzy 回退/自动放宽、`definitions_only` 多轮启发式、`multi_grep` 工具、grep cursor 分页、`override` 模式/`/fff-*` 命令、quiet/compact TUI 渲染。

## 2. 为什么不搬 FFF 引擎

- **rg 输出契约：** `crates/codegen/xai-grok-tools/src/computer/content_search.rs` 要求后端 served 结果与 `rg 15` 逐行等价（文件顺序、二进制文件、失败回落），FFF 的排序/模糊语义与此冲突。
- **启动与资源：** 常驻索引 + watcher 与启动 500ms 目标冲突；Linux 每文件 inotify watch 预算、Windows 目录 watcher 都是额外运维面。
- **平台风险：** FFF core 有非 UTF-8 文件名 panic 的社区案例（`eiei114/pi-fff-non-ascii-guard`）；本机有中文路径/文档，风险不值得为搜索体验承担。
- **已有底座：** `xai-fuzzy-file-search`（ignore + nucleo）、`xai-fsnotify`、`rg`、`xai-grok-workspace` 的文件系统/索引模块已足够支撑要吸收的行为。

## 3. P1 实现规格

### P1-1 全仓路径建议（read_file / list_dir / grep / search_replace / hashline_edit）

**现状锚点**

- `crates/codegen/xai-grok-tools/src/util/path_suggestions.rs`
  - `HINT_TIMEOUT = 100ms`、`MAX_SIMILAR = 3`
  - `path_not_found_hint`（在 `spawn_blocking` + timeout 内跑 `collect_hints`）
  - `collect_hints` 先 `try_suggest_under_cwd`（漏写仓库目录修正），再 `find_similar_entries`（只扫父目录，大小写不敏感子串/反向子串）
  - `format_not_found_error` 输出 `Error: <path> does not exist.` + 候选 + CWD note
- 共用调用点：`grok_build/grep/mod.rs`（`prepare_grep` 路径未命中预检）、`read_file/mod.rs`、`list_dir/mod.rs`、`search_replace/mod.rs`、`grok_build_hashline/edit/mod.rs`。改 helper 即覆盖五个工具。
- 现有测试：本文件单测 + `crates/codegen/xai-grok-tools/tests/path_suggestions_production.rs`。

**做法**

1. 保留 fast path：`try_suggest_under_cwd` 与父目录 `find_similar_entries` 优先、行为不变。
2. 父目录无有效候选时追加**全仓模糊候选**（最多 3 条）：对缺失路径的 basename/query 做 ignore-aware 遍历或复用现有 fuzzy matcher，匹配文件名或相对路径；输出尽量保持模型可见的 `display_cwd` 相对路径，不泄漏 worktree 内部真实路径（沿用现有 strip/remap 逻辑）。
3. 依赖选择（注意无环）：
   - `xai-grok-tools` 目前已有 `ignore`，**不能**依赖 `xai-grok-workspace`（workspace 依赖 tools，会成环）。
   - 可选 A：在 `crates/codegen/xai-grok-tools/Cargo.toml` 增加 `xai-fuzzy-file-search = { workspace = true }`（该 crate 只依赖 ignore/nucleo/serde/tracing；根 `Cargo.toml` 已有 workspace dep），用一次性 matcher/walk 取候选。
   - 可选 B：在 `path_suggestions.rs` 内用 `ignore` 写一个时间/数量受限的轻量路径匹配器，避免每次错误新起 nucleo 线程池。
   - 推荐优先 B 或对 A 做一次性有限预算封装；关键是错误路径的延迟不得超过 `HINT_TIMEOUT` 量级。
4. 首期**只给建议，不自动改路径**。如果后续要自动纠正，按 ShpetimA 规则：精确匹配、唯一候选、第一名分数 > 第二名 2 倍时自动解析，并加配置开关；本批不做。
5. `hints_enabled == false` 时继续返回裸错误；全局遍历超时/失败时静默退回原提示，不改变退出码/错误结构；建议文案保持英文。

**验收 / 测试**

- [x] 现有 `path_suggestions` 单测与 `tests/path_suggestions_production.rs` 全过。
- [x] 新增跨目录 typo 案例：请求 `crates/.../wrong/mod.rs` 或写错 basename，能在全仓范围返回正确候选（最多 3 条）。
- [x] 父目录相似、dropped-repo-folder 修正、`hints_enabled=false`、timeout/失败降级不回归。
- [x] 不返回 gitignored 之外的意外路径（与 walk/ignore 规则一致）；Windows 反斜杠、盘符路径显示正常。

### P1-2 通配符型 grep 拦截

**来源：** `@ff-labs/pi-fff` 的 wildcard-only guard（`index.ts` grep execute 开头）。

**做法**

- 在 `crates/codegen/xai-grok-tools/src/implementations/grok_build/grep/mod.rs` 的 `prepare_grep` 最前面校验（blocking `run` 与 streaming 共用），早于 metadata/offer/rg：
  - 拦截 trim 后为空字符串，以及匹配一切的常见模式：`.*`、`.+`、`.*?`、`.+?`、`^.*$`、`^.+$`、`.`、`*`、`?`、空白串。
  - 保守为原则：`^$`（只匹配空行）、含具体字面量的 `foo.*` 等不拦截。
- 早退返回 `GrepSearchOutput`（stdout 为一句英文纠正文案，stderr 空，exit_code 沿用现有没有匹配/早退路径的约定），不进入 offered search 或 rg 子进程。
- 文案建议：`Pattern '<pattern>' matches every line. Pass a concrete substring or identifier (e.g. 'ReadFile'), or use read_file/list_dir to inspect a file.`

**验收 / 测试**

- [x] 单测覆盖 blocking 与 streaming 两条路径都直接早退且不触达 rg/offer。
- [x] 空串与上述通配模式被拦截；`foo.*bar`、`^$`、普通标识符不拦截。
- [x] 早退 span/日志字段（`wall_ms`、`early_kill` 等）与现有 `GrepStep::Early` 约定一致。

### P1-3 grep 结果尾部“下一步阅读”提示（footer）

**来源：** ShpetimA `pi-fff` 的 `isLikelyDefinitionLine` / `pickSuggestedReadPath` / `buildContentLines` / `formatGrepText`。

**做法**

1. 只在 `OutputMode::Content` 且有匹配时触发；`files_with_matches`/`count` 本批不加。
2. 数据来源：`GrepSearchOutput.file_matches`（`grep/card.rs` 的 `finalize_grep` 已从 rg heading 输出解析，字段含 path、line_number、content）。不要改 rg 正文行序。
3. 选择规则：
   - 在 matches 中找声明行（正则启发式：`function/class/interface/type/enum/const ... = (async)? (function|\(|<)`，Rust `pub? fn/struct/enum/trait/impl`，Python `def/class`，允许 `export/async/pub` 前缀）；
   - 找到则选它；否则选首条匹配；
   - reason：仅涉及一个文件 → `only match`；命中声明行 → `definition found`；否则 `best match`。
4. 输出：在 `</workspace_result>` **之后**追加一行 `→ Read <path>:<line> (<reason>)`；保持 `<workspace_result>` wrapper 与 body 字节不变。确保：
   - streaming 终止 card 与 blocking 输出一致（`BodyStreamer` 仍为 body 前缀）；
   - `grok_build_hashline/grep.rs` 的 `rfind("\n</workspace_result>")` 后处理能保留尾部 footer；
   - `GrepSearchOutput.file_matches` 不被 footer 污染。
5. 注意 token 增量：最多一行；若后续发现噪声/收益不足，可加开关或限触发条件（多文件、命中数 > N）。

**验收 / 测试**

- [x] 单测：声明行优先、单文件 `only match`、普通 `best match`、无匹配/截断/超时路径不输出错误 footer。
- [x] streaming terminal 与 blocking card 一致；`hashline_grep` 现有测试不回归。
- [x] footer 位于 wrapper 外侧且不改变 `match_count` / 解析行为。

### P1-4 工具描述短引导

- `grep` description（`grep/mod.rs` `description_template`）补少量规则：
  - 优先具体子串/标识符，别用 `.*` 之类匹配一切的模式；
  - 多别名/重命名符号可用 regex 交替 `a|b`；
  - grep 已返回的源码行不必重复 `read_file`（除非需要更多上下文）。
- `read_file` description 补一句：路径未命中时查看 `Did you mean` / Similar paths 候选。
- 保持每处只加一两句，控制常驻 schema/description token；如存在 description 快照/渲染测试同步更新。

## 3.1 P1 实现与验证（2026-12-20）

- 提交：`7e95955a`（P1 实现 + CI 测试步骤）、`54317e84`（Windows 可移植性修复：rooted 路径不触发全仓猜测、测试分隔符归一化）。
- 实现落点：`util/path_suggestions.rs`（`repo_similar` + 80ms/25k 条目有界 ignore walk + 叶名/父路径打分）；`grep/mod.rs`（`reject_match_all_pattern` 早退 + 描述）；`grep/card.rs`（`read_next_footer` 与声明行启发式，partial timeout 关闭）；`read_file/mod.rs`（描述）。
- CI：build `50631752675` 双绿（Linux + Windows）；release `50636705941` 4 资产；本机三处部署 v1.0.101 `5c7ee998…`。详见 `docs-local/PATCHES.md` v1.0.101 节。
- 待办：活体 TUI 重启验收；P2 候选（`find_files` 延迟工具、frecency/git 排序、grep `exclude`/多 glob、索引/daemon 卫生）开工前先问用户。

### 3.2 活体验收（v1.0.101，2026-12-21）

- **版本确认：** `grok2 --version` = `grok2 1.0.101 (54317e844b81)`；运行中 TUI 进程 PID 3736/14092，路径 `D:\tool\cli\grok2.exe`（新会话已加载 v1.0.101）。
- **通过：**
  - `grep` 空串与 `.*` 均在进入路径检查/`rg` 前被拦截，返回 `Pattern '…' matches every line. Pass a concrete substring or identifier...`。
  - Content 模式 footer 生效：单文件返回 `→ Read …/path_suggestions.rs:74 (only match)`；多文件声明行返回 `→ Read …/spawn.rs:15 (definition found)`，位于 `</workspace_result>` 之后。
  - `grep` 描述含具体子串/交替/footer 引导；`read_file` 描述含路径候选引导。
- **未通过 / 阻断：**
  - 路径错误（如 `path_suggestion.rs` 少一个 `s`、`does_not_exist_dir`）只返回裸 `Error: … does not exist.`，无 `Note: current working directory`、无 `Similar paths in repository`。根因：`Config.path_not_found_hints` 默认 `false` 且仅由 remote settings 开启，本地/第三方端点未下发，导致 P1-1 在活体不可触发。
  - `hashline_grep` 未在当前会话工具面暴露，footer 保留仅由 CI 单测 `inject_anchors_preserves_read_next_footer` 覆盖。
- **修复（随 v1.0.102 发版并部署）：** `[tools] path_not_found_hints` 与 `GROK_PATH_NOT_FOUND_HINTS` 可本地覆盖，默认改为开启，优先级 env > `[tools]` > remote > 默认 on；重启 TUI 后复验全仓候选。

### 3.3 一期实现（grep `exclude` / 多 glob）

- `GrepSearchInput`：`glob` 改为 `Option<Vec<String>>`、新增 `exclude: Option<Vec<String>>`；两者仍兼容单个字符串（自定义反序列化），schema 暴露数组。
- 归一化：`!` 前缀转为排除（`exclude` 与 `glob` 内均支持、重复 `!` 幂等），去首尾空白/`./`/前导 `/`，反斜杠转 `/`，尾部 `/` 转 `/**` 目录前缀；用户 glob 顺序保留，排除模式在其后，read-deny globs 最后（deny 仍优先）。
- 搜索根对齐：`rg` 目录搜索时设置 `current_dir(root)`，使相对路径 glob（如 `src/**/*.rs`、`!vendor/**`）在根参数为绝对路径时也正确匹配；与 content-search offer 后端的 `current_dir(root)` 语义一致。
- 传入 `RgArgs`、content-search offer、`hashline_grep`（共享输入）与 pager 解析（数组 glob 展示为逗号分隔）；`permission_access` 将多 glob 展平入 `AccessKind::Grep`；`grep`/`hashline_grep` 描述补充 glob/exclude 引导。
- 测试：`grep_glob_input_accepts_string_and_array`、`grep_glob_normalization_handles_excludes_and_prefixes`、`grep_glob_filters_multi_include_and_exclude`（含 `src/**/*.rs` 路径锚定 include 与目录 exclude）、`request_describes_the_rg_call`（含 exclude 归一与 deny 顺序），以及配置测试覆盖本地/remote 优先级；`build.yml` Linux 过滤步骤加入 `grep_glob`、`request_describes_the_rg_call`。
- CI / 发版：build `50791831195` 双绿；release `50802035462` 4 资产；本机三处部署 v1.0.102（exe sha256 `1d3ae0b4…`，`--version` = `grok2 1.0.102 (42eb4bfa8f0e)`）；详见 `docs-local/PATCHES.md` v1.0.102 节。
- 待活体：重启 TUI（v1.0.102）后复验 P1-1 全仓路径候选与 `grep` 多 glob/exclude（含字符串兼容）。

## 4. P2 候选（P1 之后评估，开工前问用户）

- **`find_files` 延迟工具**：复用 `xai-fuzzy-file-search`（nucleo + ignore 已有 daemon/结果结构），工具面可注册进 `crates/codegen/xai-grok-shell/src/session/tool_index.rs` 的 `DEFERRED_BUILTIN_TOOLS` 避免常驻 schema；若加 cursor，参考 ff-labs 的有界缓存 + 查询参数绑定 + 过期提示（并修 #825 per-file cap 与 page size 解耦问题）。
- **frecency + git-dirty 排序**：扩展 `xai-fuzzy-file-search` 的排序，供 `@` picker（`xai-grok-pager/src/views/file_search/state.rs`）和未来 `find_files`；在 `~/.grok/cache` 按 workspace 记访问频次/最近访问，walk 开始批量取 git status；保持单标签（git dirty 优先于 hot/warm/frequent）。先量收益。
- **grep `exclude` / 多 glob**：参考 ff-labs `query.ts` 的 normalizePathConstraint/normalizeExcludes（`!glob`、目录前缀、glob、排除 `!` 前缀幂等）；注意 schema token 成本。
- **索引/daemon 卫生**：若将来做索引或 finder daemon，逐条采用 compat/upstream 的防线：workspace containment（拒绝越界/不绕 read-deny globs）、默认不扫 home/根目录、watcher 预算开关与 rescan、generation guard、并发 finder 创建合并、aux finder 上限与空闲回收、严格配置校验、明确截断提示。

## 5. 明确不做（附证据）

- **FFF 引擎/常驻内容索引**：见 §2；不引入 FFF native/npm 依赖，不复刻 watcher。
- **grep fuzzy 回退 / 自动放宽**：`@nklisch/pi-fff-compat` 专门提供确定性语义；grep 结果必须可验证，不能把 0 命中变成近似命中。路径未命中给候选即可。
- **`definitions_only` 多阶段启发式**：本仓 `crates/codegen/xai-grok-tools/src/implementations/grok_build/lsp/mod.rs` 已有 `goToDefinition`/`workspaceSymbol`（延迟内置），语义更准，不在 grep 加多轮参数。
- **`fff_multi_grep` 工具**：ff-labs 源码默认关闭并注释 "the multi grep tool is only harmful"；regex `a|b` 已覆盖。
- **grep cursor 分页**：当前 `head_limit` 默认 200 行 / 40 KB + rg 重跑 + path/glob 窄化已够用；等日志显示大量重复翻页再做。
- **override 模式、`/fff-*` 命令、quiet/compact TUI 渲染**：属于 Pi 装载层与 TUI 显示层；本仓工具面与 pager 渲染独立评估。

## 6. 验证与流程约束

- 遵循 `AGENTS.md`：本机禁止 `cargo build/check/test` 与等价编译命令，除非用户当次明确授权；验证走 CI（`build.yml` Linux + Windows 双绿）或只读审查。
- 直接在 `main` 施工；攒一批改动一次 push，CI 红按族修复；禁止一提交一构建。docs-only 改动被 `paths-ignore` 跳过。
- 新增测试按现有模块组织：`path_suggestions.rs` + `tests/path_suggestions_production.rs`、`grep/mod.rs` 测试模块、`grep/card_tests.rs`/`streaming` 相关测试。
- 若作为版本发版：更新 `docs-local/PATCHES.md` 新版本节与 `AGENTS.md` 当前版本/Handoff 摘要；按仓库规则打 tag 并核对资产 sha256。
