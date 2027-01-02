# T3 Code 薄渲染壳裁剪记录（ui-fork）

> 状态：**M1 先用原生薄壳，T3 fork 保留为后续可选渲染层**（2027-01-02 更新；原立项 2026-12-27）。
> 协议与职责边界见 [`README.md`](README.md) §3.6 / §3.8；M1 落点与协议面见 [`webui-lan-m1.md`](webui-lan-m1.md)。

## 0. M1 决策与落地（2027-01-02）

- M1（局域网 WebUI 多端适配）采用 **原生 ES module 薄壳**（`crates/codegen/xai-grok-gateway/web/`，无构建链、无框架，
  `include_str!` 嵌入网关二进制），直接消费 `grok-gateway` 领域协议；看板 / Inbox / Outbox 与详情抽屉均按 §3.8 的职责边界实现：
  前端只渲染投影、保留本地草稿/视图状态、按 `commandId` 重试；会话/审批/队列/账本状态机全部在网关。
- 采用原生壳的原因：移动端首屏与流量预算可控（无 Node 工具链与框架运行时体积）、验证路径短（mock + 浏览器实测）、
  协议演进时改一处 `app.js` 即可；这也符合 §3.8「T3 子集只是可替换薄渲染壳原型」的定位。
- T3 Code 裁剪 fork 不取消：当需要更丰富的时间线虚拟化/diff 查看器/主题生态时，以本协议为唯一数据源替换 `web/` 壳；
  下方保留面/删除清单/验收口径继续作为届时裁剪台账（pin commit、裁剪证据在真正 fork 时填写）。

## 1. 基线

| 项 | 值 |
|---|---|
| 上游仓库 | `pingdotgg/t3code` |
| 许可 | MIT（保留上游 `LICENSE` / 版权声明 / NOTICE） |
| pin commit | **待 S0-2 填写**（落地时冻结，不在阶段中追更） |
| fork 位置 | 待定 |
| 同步策略 | 不做双写同步；每次 rebase 重放裁剪清单并记录差异 |
| 构建授权 | 本机构建/测试需用户当次明确授权；否则走 CI 检查并记录证据 |

## 2. 保留面（薄渲染壳）

- `apps/web`（先行）；`apps/mobile`（S3-4，裁剪时保留或显式排除，避免编译面烂掉）。
- `packages/client-runtime` 的通用传输/订阅缓存/重试 owner（业务语义由 `grok-gateway` 提供）。
- `packages/contracts` 子集（只保留网关适配需要的类型）。
- UI 组件、主题、i18n、时间线虚拟化、composer/队列、审批卡、diff 查看器、设置（模型/权限/主题）、可选终端。
- 协议对接：`session shell ← sessions-index`、`thread detail ← snapshot/delta + refs`、`commands ← commandId + ACK`、
  `approvals ← approval.respond`、`tasks/agents ← task.*/agent.*`。

## 3. 删除 / 后置清单（S2-1 执行）

**产品/集成面**
- [ ] Clerk / T3 Connect 账号登录与同步
- [ ] 托管 relay / 云端环境签名（本机 token 先行；多机按可选自建方案）
- [ ] Linear / Jira / issue tracker
- [ ] Office / PDF 预览
- [ ] 语音
- [ ] GitHub / GitLab 集成
- [ ] SSH / Tailscale 多环境（后置）
- [ ] Electron 桌面壳（后置）
- [ ] 多余 provider 适配器（只保留通用 ACP 外壳；Grok 走 Local ACP command 指 `grok2 agent stdio`）

**T3 社区诟病整改（§3.6 表，按机制复核而非 issue 状态）**
- [ ] 默认 telemetry / analytics / 自动错误上报 / 设备或账号指纹
- [ ] `statev2.sqlite` 编排事件、无 retention 的 SQLite 增长、V1→V2 数据迁移
- [ ] `t3-resource-monitor`（无订阅仍定时全机进程枚举）
- [ ] 内置预览浏览器 / headless Chromium / JPEG 串流
- [ ] 重型 diff worker（改为普通懒加载高亮 / 按需受限 worker）
- [ ] 2 分钟 idle release、按空闲回收带后台任务的会话（reaper）
- [ ] 自动滚底/滚动 latch 回归：上滚即退出 follow + “回到底部”按钮
- [ ] “每回合只留最后一条 assistant”折叠：不采用（Grok 多段回答全部可见）

## 4. 验收与证据（待 S0-2 / S2-7 填写）

- [ ] 裁剪后 Web 构建通过（授权后 CI/本地），依赖树无上述被删模块与遥测/预览/diff worker/provider SDK。
- [ ] 断网/抓包零外联；设置中无默认遥测。
- [ ] 空会话静置 CPU≈0、空闲 1h 磁盘写入≈0；无 `statev2.sqlite`。
- [ ] 长会话停 10 分钟后继续无明显重建；后台任务不被回收。
- [ ] Grok 多段回答全可见；上滚不被拉回；空/等待/错误态由网关状态驱动。
- [ ] 同模型同任务相对原生 grok CLI 时长/usage 不劣化、不重复计。
- [ ] 通过后把 pin commit、实际删除/保留文件、测试/抓包证据与残余风险写入本文件并回写 `README.md` 状态。

## 5. 待确认

- pin commit 与 fork 托管位置（S0-2）。
- `apps/mobile` 在 S2 是否保留构建面（先 Web 后原生，建议保留目录但可不跑构建）。
- 裁剪后 `client-runtime` 的保留边界（通用重连/缓存 vs T3 领域 store 的拆离方式）。
