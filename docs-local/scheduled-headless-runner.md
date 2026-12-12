# 定时任务：headless 拉起与防滥用设计（2026-12-12）

目标：让"工作日下午 7 点写工作日报"这类任务在 TUI 关闭时也能执行，并且不被
本地脚本或第三方进程滥用、盗用。本文是 Phase 2（host 侧定时器 + headless
执行器）的设计；Phase 1（进程内 scheduler 修复 + 墙钟计划）已随本批代码落地。

## 1. 安全边界：模型只能建"会话内任务"，不能装系统定时器

这是整个设计的根。`scheduler_create` 是模型可调用的工具，提示注入可以让它
创建任意 prompt。它**不能**获得以下能力：

- 写 OS 定时器（`schtasks` / `systemd --user` / `launchd`）；
- 拉起独立 headless 进程；
- 指定任意可执行文件或 shell 命令；
- 在用户未确认的情况下把任务变成跨会话常驻。

因此分两条创建路径：

| 路径 | 入口 | 能力 |
|---|---|---|
| 会话内 loop | `/loop` → 模型 → `scheduler_create` | 只在当前 TUI 进程内 fire；关掉 TUI 即停 |
| 常驻计划 | 用户手输 host 命令 `grok2 schedule add ...` 或 TUI 内的 `/schedule` 确认页 | 写 job 文件、注册 OS 定时器、允许 headless 执行 |

模型永远拿不到第二条路径。即使 prompt 注入成功，也只能在已打开的会话里
安排一个 loop，不能留下跨进程后门。

## 2. 架构

```
OS timer (每分钟)
   └─ grok2 schedule run-due
        ├─ 读 ~/.grok/schedules/*.json（属主/ACL/HMAC 校验）
        ├─ 取 .lock（单飞，跨进程排他）
        ├─ 到期 → 预检 → spawn grok2 -p <prompt> --cwd <dir>
        │            └─ 超时/退出 → runs/<job>/<scheduled_at>.json
        └─ 失败 → 退避后下个 tick 重试；超限 → paused + 通知
```

### 2.1 Job 文件

`~/.grok/schedules/<job-id>.json`：

```json
{
  "version": 1,
  "id": "01J...",
  "schedule": {"kind": "weekdays", "hour": 19, "minute": 0},
  "prompt": "总结今天的工作并写入 ~/reports/$(date +%F).md",
  "cwd": "D:\\CODE\\ai\\grok-build-proxy",
  "model": "relay/deepseek-flash",
  "permission_profile": "workspace-write",
  "created_at": "2026-12-12T09:00:00Z",
  "created_by": "S-1-5-21-...",
  "signature": "hmac-sha256:..."
}
```

约束：

- 目录 Windows 用 owner-only DACL，Unix 用 `0700`/`0600`；读取前校验属主
  SID/UID，属主不符直接拒绝。
- `signature` 用 DPAPI（Windows，CurrentUser scope）或 OS keychain 里的
  本机密钥做 HMAC；密钥不落盘。手工改 JSON 会验签失败。
- 不存"直接执行的命令"，只存 prompt、cwd、模型、权限档位。可执行文件固定
  为当前 `grok2` 的 canonical path，job 文件不能指定别的 exe。

  **这不等于定时任务不能跑 shell。** prompt 仍可以让 headless agent 调
  `run_terminal_command`；区别是 shell 走 agent 的工具权限、审批规则、沙箱和
  审计，而不是 scheduler 自己 `Command::new("cmd")` 绕过这些。headless 模式
  没有交互审批，所以 shell 命令必须落在预先配置的 allow 规则/权限档位里，
  否则会被拒绝并写进 run 状态。

  如果确实需要"纯命令、不经过模型"的 job（例如只跑一个监控脚本），另设
  `kind: "command"`：argv 数组、不经 shell、必须由用户在本地显式创建并授权，
  不复用 prompt 字段，也不允许模型工具创建。

### 2.1.1 日报 skill 与多脚本管线

日报这类任务通常是一个 skill 里串了好几个脚本（索引、日志汇聚、汇总、写文件）。
推荐 job 存"skill + prompt"，不存脚本命令：

```json
{
  "kind": "agent",
  "skill": "daily-report",
  "prompt": "执行今天的日报：索引增量日志、汇聚、生成报告并写到 reports/<date>.md",
  "cwd": "D:\\CODE\\ai\\daily-report",
  "permission_profile": "daily-report",
  "allow_rules": [
    "Bash(python scripts/index_logs.py:*)",
    "Bash(python scripts/aggregate.py:*)",
    "Write(reports/**)"
  ]
}
```

- skill 负责脚本顺序、参数和失败处理；scheduler 只负责"到点拉起 headless
  agent"。
- 运行器在本地解析 skill（`~/.grok/skills/<name>/SKILL.md`、项目 skill 或
  bundled），把内容注入 headless prompt；不依赖模型在 headless 模式里自己
  发现 skill。
- `allow_rules` 是创建时用户确认后固化的，headless 运行只认这份规则；模型
  在运行中不能再扩权。
- `permission_profile` 可以复用用户已有的 profile；没有 profile 时用
  `workspace-write` + 上述 allow 规则。
- 脚本路径必须在 `cwd` 内且经过 canonicalize；跨盘/网络路径拒绝。
- 这样既保留了多脚本管线，又不让 job 文件变成"任意命令执行器"。
- `cwd` 必须是已 trust 的本地路径；拒绝 UNC、网络盘、`..`、符号链接逃逸。
- `prompt` 长度上限、总 job 数上限（如 50）、单用户每分钟最多 1 次拉起。

### 2.2 定时器注册

- Windows：`schtasks /Create /SC MINUTE /TN GrokSchedule-<user> /TR "grok2 schedule run-due"`；
- Linux：systemd user timer（`OnCalendar=*:0/1`）或 crontab；
- macOS：launchd `StartInterval=60`。

注册只在用户确认页执行，页面展示将写入的完整命令、job 路径和 exe 路径。
TUI/`grok2 schedule install-timer` 之外没有入口。卸载时同时删 timer 和
job 文件。

### 2.3 单飞与幂等

- `.lock` 用 `CreateFile` 无共享 / `flock(LOCK_EX|LOCK_NB)`；拿不到锁直接退出。
- 每次到期生成 `run_key = <job-id>:<scheduled_at>`；`runs/` 下已有该 key
  的 `completed` 记录就跳过，避免 timer 抖动导致重复日报。
- headless 子进程带 `--scheduled-run <job-id>:<scheduled_at> --run-token <nonce>`；
  非该入口的 `grok2 -p` 不能被当成计划任务，也不写 `runs/`。

## 3. 防滥用 / 防盗用

1. **同用户 ACL**：防其他本机用户读 job、改 prompt、伪造 run。
2. **HMAC 验签**：防同用户下的低权限脚本/备份工具篡改 job；密钥由 DPAPI
   保护，脚本即使读到 job 也改不了签名。
3. **模型工具与 host 计划分离**：防提示注入把一次性对话变成常驻执行。
4. **不允许 job 带命令**：只跑 `grok2 -p`，杜绝把 scheduler 当通用后门。
5. **cwd allowlist + trust store**：防止在敏感目录（`.ssh`、浏览器配置、
   系统目录）自动跑 agent。
6. **权限档位固定**：默认 workspace-write，禁止 `--yolo`；需要更高权限的
   job 必须在创建时由用户显式选择并二次确认。
7. **单飞 + 频率上限 + 退避**：防脚本刷 job 造成资源耗尽或费用失控。
8. **审计**：`~/.grok/logs/schedule-audit.jsonl` 记录 job id、run key、父
   进程、exe 路径、退出码、耗时、prompt 的 sha256（不落明文 prompt）。
9. **远程/headless API 不能建计划**：`schedule add` 只接受本地交互终端；
   ACP/leader 的远程客户端只能读状态。
10. **可撤销**：`schedule remove`/`pause` 立即生效；`runs/` 与 job 文件在
    卸载时由用户确认后删除。

## 4. 首次被卡巴斯基等安全软件拦截怎么办

关键原则：**"任务提交"与"这次 fire 是否成功"解耦**。创建 job 只写文件，
fire 失败只写 run 状态，任务保持 armed，下个 tick 继续。不会因为第一次
headless 被拦就把整个计划判死。

### 4.1 创建时受控试跑（先确认，再 arm）

创建计划时不直接注册 timer。先用同一条 spawn 路径在当前终端做一次受控试跑：

1. `grok2 -p "<prompt>" --skill daily-report --cwd ... --allow ... --timeout 10m`；
2. 实时回显输出，检查退出码、报告文件、日志汇聚结果；
3. 成功 → 写 job、注册 timer；失败 → 保留 job 草稿但标记 `draft/blocked`，
   不注册 timer，用户修复后重试。

第一次被卡巴斯基拦截会在用户眼前失败，而不是第二天 19:00 静默失败。试跑与
正式 fire 共用同一套参数和权限规则，避免"手动能跑、定时跑不了"。

试跑前仍做静态预检：

- 检查 exe 存在、可读、路径未变；
- 用 5 秒超时跑 `grok2 --version`（不加载配置、不联网），确认进程能创建；
- 检查 `cwd`、skill、脚本路径都在允许范围内。

预检失败 → job 标记 `blocked`，TUI/通知给出具体原因和修复指引，不删除 job。

### 4.2 失败分类

`run-due` 记录 `error_class`：

| 现象 | 分类 |
|---|---|
| `PermissionDenied` / Windows `ERROR_ACCESS_DENIED (5)` | `access_denied` |
| Windows `ERROR_VIRUS_INFECTED (225)` / 安全软件弹窗后进程未启动 | `security_blocked` |
| `ERROR_FILE_NOT_FOUND (2)` / `ERROR_PATH_NOT_FOUND (3)` | `binary_missing` |
| 退出码 `0xC0000135` / `0xC0000142` | `loader_blocked` |
| 超过 run 超时（如 30 分钟） | `timeout` |
| 非零退出码 | `agent_failed` |

`security_blocked` / `loader_blocked` 不做密集重试：安全软件会把连续拉起
当成可疑行为。改为 1 次延迟重试（60s），仍失败则 `paused` 并通知用户。

### 4.3 退避与暂停

- 单次 occurrence 最多 3 次尝试：立即、+60s、+5m；
- 连续 3 个 occurrence 失败 → job `paused`，等用户处理；
- 暂停不影响 job 文件；`schedule resume` 后从下一个 occurrence 继续；
- 所有重试都带同一个 `run_key`，不会重复发日报。

### 4.4 用户侧修复路径

通知里直接给出：

1. 把 `grok2.exe` 和 `~/.grok` 加入卡巴斯基排除项/受信任应用；
2. 在安全软件弹窗里选"允许"；
3. 回 TUI 执行 `/schedule status` 查看 `error_class`；
4. `/schedule run-now <id>` 手动验证；成功后 `/schedule resume <id>`。

不自动修改安全软件设置，也不尝试绕过 AV。

### 4.5 兜底：会话内 fire

如果 TUI 正好开着，`blocked` 的 job 可以降级为当前进程内的 subagent fire
（和 Phase 1 一样），保证当天日报仍能出；同时保留 `blocked` 状态提醒用户
修 headless 路径。降级需要 job 上有 `allow_in_process_fallback: true`，
默认开启。

## 5. "多次确认"的判定

每次 tick 只做三件事：

1. 到期且没有同 `run_key` 的终态记录；
2. 上一个 run 没有在跑（lock + pid + 超时）；
3. 需要时先跑 completion check（job 可带 `success_file` 或
   `success_command`；后者只允许绝对路径 + 参数数组，不经 shell）。

三者都通过才拉起。headless 退出后再写终态；未完成则按 §4.3 重试。这样
"定时器反复确认 headless 能拉起并完成 goal"是可观测的，而不是盲重试。

## 6. 与 Phase 1 的关系

- Phase 1（本批）：修 `/loop` 工具可见性、支持 `19:00` / `weekdays 19:00`、
  CLI 名字跟随 argv[0]；任务仍在 TUI 进程内，关掉即停。
- Phase 2（本文）：host 侧 `schedule` 子命令 + OS timer + headless 执行器 +
  安全/失败处理。工作量大，单独一批实现，先做 Windows（用户当前平台），
  Linux/macOS 用同一 job 格式接各自 timer。

## 7. 验收

- `schedule add weekdays 19:00` 后 job 文件属主/签名正确，非属主读取被拒；
- 手改 job 的 prompt → 验签失败，`run-due` 拒绝执行；
- 删掉 exe / 模拟 `ERROR_VIRUS_INFECTED` → job 仍存在，状态 `blocked`，
  通知含 error_class；恢复后 `run-now` 成功；
- timer 每分钟跑，同一 `run_key` 只产生一份日报；
- TUI 关闭后到点仍能产出日报；
- 模型工具无法创建 `execution: headless` 或注册 timer。
