# qwen-code 2026-12 上游更新评估（v0.29.x → v0.30.1）

> **状态：调研入库（2026-12-15）；纯文档。**
> 基线：上次评估 `qwen-code-1.0-2026-11.md` @ `84b5b53f`（2026-11-13）。
> 本次范围：官方 GitHub Releases `v0.29.1`–`v0.30.1`（2026-11-29 至 2026-12-15）与
> `desktop-v0.30.0` 更新说明；**依据为官方 release notes / PR 编号，未重新拉源码复核**。
> 本地 clone `D:/CODE/ai/qwen-code` 仍停在 `84b5b53f`，活体评估前需更新。
> 只列与本仓库 / 下一步 HAPI Web Shell + 移动端目标相关的特性，不追 Managed Agent 云端细节。

## 0. 结论

qwen 这一轮的增量从"CLI 插件与 token 经济"转到了 **Web Shell 多会话工作台 + 远程
daemon 治理**。对下一步多端目标最有参考价值的是四组：mid-turn 提问、boot-bounded
writer lease、Web Shell 流恢复/远程认证、定时任务会话展示；对当前 fork 可直接评估的
是两项 TUI/agent 行为：model-initiated 当前回合工具结果裁剪、Auto 模式只读命令免分类。

## 1. 与多端目标直接相关（HAPI Web Shell / 移动端）

| 设计点 | qwen 更新做法（release notes 依据） | 对本仓 / HAPI 的参考点 |
|---|---|---|
| **Mid-turn 提问** | Web Shell 可在 agent 继续工作时中途提问，答案随下一次 tool result 到达 agent（#20481） | 对应调研 B2 异步问答；比 fork 当前 `ask_user_question` 阻断回合更顺。协议上把答案并入 tool-result 数据而非新 turn |
| **Boot-bounded writer leases** | Hosted Harness 与控制面协商 boot 限定的 writer lease，续期并拒绝过期 boot；旧控制面保留 60s lease（#20479、#20471）；新增判定 Session head 存活的 helper（#20392） | HAPI runner/session 单写者、fencing token、重启接管参考；与调研 addendum 的终端/会话单写者建议同向 |
| **SSE 断线恢复** | 切换/清空会话时中止 SSE、`pagehide` 释放（#19535）；被取代的重连 runner 在退避后停止（#19742）；multiplex 失败回退 per-session SSE（#20509）；SSE 断开时对账已接受的权限投票（#19491）；会话列表 304 Not Modified、workspace 批量 `notModified` | HAPI 事件流游标重连、权限幂等对账、列表增量与多路复用降级的具体做法 |
| **远程认证与资源代理** | 远程 `qwen serve` 增加 GitHub / OIDC OAuth2 登录，签发短时、可撤销的 HttpOnly 会话 Cookie，并受 identity allowlist 限制（#20478）；远程图片走认证同源 image proxy，防 SSRF 与 DNS rebinding（#20302、#20508） | HAPI §9 的远程访问鉴权、短时凭证/撤销、资源引用代理安全；比单一 `cliApiToken` 更细 |
| **定时任务会话展示** | 定时任务会话在首次运行前从侧栏/Activity/archive/Split View 隐藏，任务卡仍可打开（#20337）；定时任务绑定会话可加入 Split View（#20063） | HAPI 移动端任务列表与调度卡片：未触发任务不占会话列表，但可从任务入口打开 |
| **会话总览与监控** | Session overview 改为 triage console（error 排在 approval/input 提示之后）+ 后台任务正交跟踪（#20447）；Live Monitor Wall 同时看 12–20+ 会话、子会话 fleet 面板（#20440、#20296） | HAPI 全局看板 / 子代理树 / 后台任务监控的呈现参考 |
| **多进程会话分片** | `qwen serve` 把活跃会话分片到多个 ACP 子进程，默认每子进程 8 个会话，`--max-sessions-per-child` 可配（#19983） | HAPI runner 同时承载多 ACP 会话时的扩展形态参考 |
| **排队消息即时反馈** | Web Shell 单条 queued mid-turn 显示 Send now、多条显示 Send all now + 计数（#20102）；结构更新绕过节流、排队消息即时显示（#20124） | HAPI 多端队列/插话 UX；与 HAPI §6.2 多设备发消息队列对应 |

## 2. 对当前 fork 可直接评估的设计

| 候选 | 上游做法 | 对本仓判断 |
|---|---|---|
| **Model-initiated 当前回合工具结果裁剪**（P1） | 新增模型工具把**当前回合**工具结果裁成一行摘要，保留此前缓存前缀，并遵守 compactable-tools allowlist（#20323） | 与 replay diet / `/compress-fast` 同域；模型主动触发而非宿主自动。可评估接入 `xai-chat-state` 现有替换/隐藏语义；缓存前缀保护与 allowlist 需照抄 |
| **Auto 模式 review 策略收紧**（P2） | Auto mode 下只读 Shell 调用可跳过分类器，项目脚本与高风险调用仍需 review（#19696） | 对应调研 B2 auto-review 分类层：先把只读 shell 从 ask 噪声中剔除，再考虑 shadow 放开 |
| **微压缩跨 resume 保留**（P1） | 自动 microcompaction 的改写持久化进 transcript，resume 时重放，避免恢复后的会话超模型输入上限（#19512） | fork 冷窗口 microcompaction 为 wire/state 派生；resume 路径是否重放需读码确认（未复核） |
| **压缩摘要清理与 PreCompact 钩子**（P2） | 重复压缩时剥掉旧摘要里生成的 resume instruction、标为 context（#20157）；PreCompact hook 可阻止压缩或改摘要（#18656） | 与 compaction 交接卡设计相关；hook 已有 PreToolUse 等，是否扩 PreCompact 可另评估 |
| **中途中输入不丢**（P1） | mid-turn input 在 ACP tool-result / steer 请求未达模型时仍保留在模型历史（#19990）；detached daemon 会话带 pending self-paced loop wakeup 时保留，不被切会话/关 tab 丢弃（#19940） | 对应调研 B3 投递账本/持久唤醒；fork 的 `prompt_queue` / interjection 可对照 |
| **ACP 流批处理**（P2） | assistant text 与 thought delta 在 24ms 窗口或 4KiB 内批量下发（#20161） | 纯传输/解析优化，和 pager ACP 事件面可对照；非功能缺口 |
| **定时任务多 Channel 投递**（P2 参考） | 持久会话定时任务可把一次运行最终回复投到最多 16 个 Channel 目标并逐目标记结果（#18855） | Tier B 未来投递目标的扩展参考；不属于 v1（v1 不做 IM/webhook） |
| **长会话/列表缓存性能** | session API 304/notModified、工作区文件状态 2s/64 条 LRU、cold catalog sidecar、Rust transcript 索引/并行前缀校验（#19529、#19984、#19163） | HAPI hub/runner 读路径性能参考，非 fork TUI 优先项 |

## 3. 不移植 / 仅作参考

- Managed Agent 云控制面（pull scheduling、MySQL/Helm、ECS runner、PR triage/CI）：
  属托管服务产品面，不进本 fork。
- Qwen Code Desktop 打包、Voice、Office 预览、PR 看板、频道对接（GitHub/GitLab）：
  属产品集成；只保留"任务/会话 triage"和"PR/CI 视图统一"的呈现思路。
- `qwen4` 模型参数映射、effort tier：模型适配面，与当前 fork 主路径无关。

## 4. 建议

1. 先做**低风险行为件**：Auto 模式只读 shell 免分类（若 fork 有分类层）、当前回合
   工具结果裁剪评估、mid-turn input 保留与 pending wake 检查（B3 同批）。
2. HAPI 多端阶段参考：mid-turn 提问、boot-bounded writer lease、SSE 断线/权限对账、
   OAuth/OIDC + HttpOnly 短时凭证、任务会话延迟展示、triage console。
3. 引用前更新本地 clone 到对应 tag 再核码；本轮未做源码/运行时验证。

## 来源

- GitHub Releases：`https://github.com/QwenLM/qwen-code/releases`（tag `v0.29.1`–`v0.30.1`，
  2026-12-15 抓取；正文含 PR 编号）。
- 同目录旧评估：[qwen-code-1.0-2026-11.md](qwen-code-1.0-2026-11.md)、[qwen-code.md](qwen-code.md)。
- 多端对照：[hapi-multi-device-addendum.md](../../agent-bot-design-survey-2026-12/hapi-multi-device-addendum.md)。
