# issues 台账（grok-build-proxy 使用问题专题目录）

> 用途：登记**使用中发现的 bug 与行为问题**——上游源码的问题、本地补丁引入的
> 问题各占一类，issue 文件内先判归属再排查。机制深读、移植盘点类文档仍放
> `docs-local/` 平级文件，不进本目录。

## 约定

- **一 issue 一文件**：文件名 `YYYY-MM-DD-<短横线英文 slug>.md`（日期 = 发现日）。
- 文件头必填：`状态` / `严重度` / `发现方式` / `环境`（分支 + commit）。
- **状态机**：`open（待复现/待排查）` → `reproduced（已复现，根因定位中）`
  → `fixed（已修，登记 PATCHES.md）` / `upstream（确属上游，待上报或放弃）`
  / `wontfix（拍板不修，留档）`。
- **严重度**：P0 崩溃/丢数据 · P1 功能不可用 · P2 功能可用但显示/行为错误 ·
  P3 打磨项。
- **归属判定**：每个 issue 必须回答「本地补丁嫌疑还是上游自带」——先对照
  `PATCHES.md` 的本地补丁清单与 `SOURCE_REV`，能用 bypass/直连复测的就复测，
  再定上报或自修。
- 排查线索一律标注 `未证实假设`，锚到 `file:line`；修完把结论回填 issue 文件
  （不改写历史，追加「结论」小节）。

## 索引

| 日期 | 文件 | 标题 | 状态 | 严重度 |
|---|---|---|---|---|
| 2026-12-14 | [2026-12-14-compaction-post-handoff-94k.md](2026-12-14-compaction-post-handoff-94k.md) | 压缩完成行显示 94k（实际 15.6k）：deferred 事件用了 turn-end totalTokens | fixed（v1.0.93；完成行改用 shell tokens_after） | P2 |
| 2026-10-17 | [2026-10-17-binary-name-in-command-hints.md](2026-10-17-binary-name-in-command-hints.md) | 用户可见命令提示硬编码 `grok`（resume/leader kill 已修；diagnostics 别名族 open） | open（diagnostics 别名写入面单独立项；同日两处运行时提示已修） | P3 |
| 2026-10-14 | [2026-10-14-send-now-ghost-user-bubble.md](2026-10-14-send-now-ghost-user-bubble.md) | Ctrl+Enter 立即入队后对话流偶发重绘上一条输入气泡(纯显示层,落盘无重复) | open(待 GROK_DEBUG_LOG=1 取证复现;四个未证实假设已锚定) | P2 |
| 2026-10-11 | [2026-10-11-catalog-bare-ids-and-auth-panel-fixes.md](2026-10-11-catalog-bare-ids-and-auth-panel-fixes.md) | 成本列裸 id 无价 + /auth 提示行悬空 + 写回后 /model 不刷新 | fixed；v1.0.51 活回合复发（主源静默回退 + 裸 id 只认裸条目），二次修复随 v1.0.51 重指重发（真实数据仿真 11/11 命中，文末「复发与二次修复」节） | P2 |
| 2026-10-11 | [2026-10-11-status-line-stale-after-429-400.md](2026-10-11-status-line-stale-after-429-400.md) | 429/400 后状态行不再更新 | fixed（P1+P2 已合 main，随 v1.0.45 发版；活体待新客户端验证） | P2 |
