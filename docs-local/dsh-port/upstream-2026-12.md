# DeepSeek Harness 上游更新评估（v0.2.3 → v0.3.0-rc.2）

> **状态：调研入库（2026-12-15）；纯文档。**
> 基线：`plugin-harness-survey-2026-11` 的 dsh `v0.2.3-alpha.2`（`4b399c39`，2026-11-22）；
> 本文覆盖 `v0.2.3-alpha.3`（11-28）、`alpha.4`（12-05）、`v0.3.0-alpha.1`（12-11）、
> `rc.1`（12-12）、`rc.2`（12-14）。
> **依据：官方 GitHub Releases 的中英文更新说明；未重新拉源码复核，未运行。**
> 本文只收与本仓库 / 下一步 HAPI Web Shell + 移动端相关的设计，Cordis 内核细节仍见
> [`../plugin-harness-survey-2026-11/README.md`](../plugin-harness-survey-2026-11/README.md) §3。

## 0. 结论

DSH 0.3 的最大增量是 **Web/Desktop 多端协同与任务可见性**：远程连接设置（二维码/登录
链接/设备配对管理）、会话状态面板、时间线插件、代码审阅页、会话续跑插件。对 HAPI
目标几乎是逐项对照；对 fork 可借的是"终端接管交还"、"续跑确认"、系统指令按来源增量
与压缩后重建、可选 SQLite 会话存储。

## 1. 与 HAPI 多端目标直接对应

| DSH 更新 | 内容 | HAPI / 本仓参考点 |
|---|---|---|
| **Web 远程连接设置**（rc.1；alpha.1 起远程登录） | 二维码、登录链接、设备配对管理、已登录设备与在线状态；提供插件标准化连接鉴权 API | HAPI §9.2 设备配对/逐设备撤销；鉴权 API 供 UI 插件复用 |
| **会话状态面板**（rc.1） | 聚合环境、变更请求、子智能体、侧栏对话、后台任务，支持摘要/明细；折叠时 pill 显示图标/名称/计数，带停止操作（alpha.4） | HAPI §6.1/§6.3 任务工作台、移动端任务 Tab；对应 fork 后台任务/子代理树 |
| **会话续跑插件**（alpha.4/rc.1，实验） | 重启后可自动或显式确认续跑被中断会话 | 调研 B3/B4 重启恢复；HAPI 断线/runner 重启后任务状态衔接；安全默认应走"确认"而非自动重跑 |
| **时间线插件**（alpha.3/rc.1，实验） | 智能体任务树、阻塞事项、进展报告、会话讨论；可展开子报告；暂停/继续显示等待确认 | HAPI 任务树/阻塞原因展示；调研 B5 任务线程模型 |
| **侧栏对话**（`/side`，实验） | 从当前会话派生到右侧栏继续对话，可重命名/归档/重开；不支持嵌套 | HAPI 多窗格/并行会话；fork 已有 fork/rewind/worktree，此 UI 形态优先级低 |
| **终端接管交还**（alpha.1/rc.1） | 用户接管 Agent 终端后可点"交还给 Agent"恢复 Agent 输入权 | 调研 addendum 的终端单写者/接管：明确 owner 切换与交还动作，而非只有拒绝 |
| **弱网重连**（alpha.4/rc.1） | 修复 Web 客户端弱网断线后一直卡在重连；LiveShare 断线后原链接可重连 | HAPI SSE 重连带游标、显式失败状态 |
| **代码审阅页**（rc.1） | 集中查看本人相关 PR，可在页面内开对话与 agent 协作；单个变更请求可开右侧栏 tab；插件可注册自定义透镜/行注解/工具栏与评论框操作 | HAPI Phase 2 diff 审查 / Web IDE；与 fork hunk tracker 数据面可对照 |
| **工作树/本地变更**（rc.1） | workspace-write 下工作树内暂存/提交，远端分支创建、自定义分支名；本地变更暂存/还原/查看；工具改用 `enter_worktree`/`exit_worktree`，移除 `working_directory` | HAPI 任务工作区与 fork `xai-fast-worktree` 交互参考；写权限需额外授权 |
| **可选 SQLite 会话存储**（alpha.3→rc.1） | 默认仍 JSONL；可启用 SQLite：压缩帧 + 行事件、SQL 查询、调用统计、闲置归档、按需压缩、同批提交合并 | HAPI 事件投影日志 / 游标存储参考；fork 会话存储仍以 JSONL 为主 |

## 2. 对 fork 设计可直接参考的机制

| 机制 | DSH 做法 | 参考价值 |
|---|---|---|
| **系统指令按来源增量更新** | 对话与轨迹按来源展示系统指令更新；轨迹可见当时生效的 prompt 与工具增删；系统指令按来源增量更新，压缩后重建（rc.1；alpha.1 起） | 与 `context-engineering-design.md` 的 in-history 能力位同向：新增"按来源增量"与压缩后重建规则，UI 可审计 |
| **压缩摘要侧栏预览** | 从对话压缩记录在右栏预览手动/自动压缩摘要（alpha.3/rc.1） | fork 交接卡/压缩记录已有文本；可评估在 Web 端提供预览入口 |
| **提问卡/排队消息丢失暂存** | 提问卡提前关闭已填答案、排队消息被取走时正在编辑的内容，丢失内容暂存到草稿框；切会话保留草稿附件；步骤开始前异常不再丢 pending message（rc.1） | 调研 addendum 的多端草稿/队列恢复；HAPI Web 端需显式定义"未提交答案回草稿" |
| **权限请求展示** | 工具请求低于当前沙箱权限时沿用当前权限而非被拒；更高权限仍需审批（rc.1）；新权限请求不覆盖屏上旧请求（opencode 同款） | 与 fork 权限门对照：只收紧不放宽原则已同向；多端审批需队列化 |
| **自动化观测接口** | 插件可向现有自动化任务提交观测数据，与已保存任务指令一起投递（alpha.3） | 对应调度 gate/事件数据：外部观测以数据附着而非指令注入，契合 B1 信任边界 |
| **插件市场 Git 源与插件页** | 插件市场支持 Git 仓库（含私有）来源；插件页统一安装/更新/启停/权限（rc.1） | HAPI Phase 3 插件管理页参考；风险提示与权限清单仍需按目标文档 §6.5 |
| **PTC 持久 REPL / 禁用 Node API** | Node PTC 默认持久 scoped REPL，可重复声明、inspect 输出、截断超限；可 `disableNodeApi` 只留标准 JS 与显式绑定模块；移除 Python PTC；会话恢复/派生/工作区切换重建变量与句柄（alpha.1–rc.1） | 与 fork Code Mode（codemode-monty）方向相关；禁用 Node API/重建环境的边界可参考 |
| **工具接口重构** | 工具执行器改为 Native/PTC 可组合注册表；`run_code` 等默认折叠摘要；会话/工具扩展接口升级（rc.1） | 与 fork 工具目录与 deferred/exposure 机制无直接冲突，作为演进方向参考 |

## 3. 产品面 / 暂不移植

- Computer Use（桌面操作、cua-mcp 模板）、IM 插件（QQ/Telegram/飞书/Lark）、Office
  预览、DeepSeek 会话导入、语音、连接器市场（Linear/Notion/飞书等）：产品面广，
  HAPI 阶段最多参考"连接器 / 配对鉴权 API"形态。
- 完整 Cordis 4.0 升级与前端插件 CSS/JS 隔离、桌面打包/AppImage：插件与打包阶段再评估；
  内核算力细节见 `plugin-harness-survey-2026-11`。
- 侧栏对话、LiveShare、时间线等实验插件：先记设计，不立项。

## 4. 建议

1. HAPI 多端阶段直接对照：设备配对与在线状态、会话状态面板、续跑确认、终端交还、
   代码审阅页、弱网重连、SQLite 事件存储。
2. fork 侧：跟进 `context-engineering-design.md` 的系统指令按来源增量与压缩后重建；
   评估提问卡/草稿暂存、插件自动化观测数据接口、PTC 禁用 Node API 边界。
3. 引用前按 `dsh-v0.3.0-rc.2` 更新本地克隆核源码（当前本地基线 `4b399c39`）。

## 来源

- GitHub Releases：`https://github.com/deepseek-ai/deepseek-harness/releases`
  （`dsh-v0.2.3-alpha.3` … `dsh-v0.3.0-rc.2`，2026-12-15 抓取）。
- 相关：[context-engineering-design.md](context-engineering-design.md)、
  [`hapi-multi-device-addendum.md`](../agent-bot-design-survey-2026-12/hapi-multi-device-addendum.md)、
  [`plugin-harness-survey-2026-11/README.md`](../plugin-harness-survey-2026-11/README.md)。
