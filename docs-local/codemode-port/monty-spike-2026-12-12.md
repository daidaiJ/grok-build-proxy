# Monty spike（M2）实测记录 — 2026-12-12

**结论：** spike 通过。Monty 1.7.0 在 Linux/Windows、Rust 1.98 下能编译并驱动
`RunProgress` 完成 value / print / 脚本异常 / host 拒绝 / timeout 五个场景；增量构建时间与
example 体积都在计划红线内。M3 起继续使用同一 `CodeRuntime` ABI，`codemode-monty`
保持默认关闭。

## 环境

- 工具链：`1.98`（`dtolnay/rust-toolchain` 安装，`RUSTUP_TOOLCHAIN=1.98` 覆盖本仓
  `rust-toolchain.toml` 固定的 `1.94.0`）。
- 运行器：`ubuntu-24.04`、`windows-latest`；profile `--release`；`--locked`。
- 工作流：`.github/workflows/codemode-monty-spike.yml`，仅 `workflow_dispatch`。
- 依赖：`monty` / `monty-types` 1.7.0，feature `codemode-monty` 默认关闭。

## 构建与体积

2026-12-12 17:11Z run `49002128424`（双绿）：

| 指标 | Linux | Windows |
|---|---:|---:|
| baseline example 构建 | 9 s | 24 s |
| `codemode-monty` example 构建 | 103 s | 243 s |
| baseline example 体积 | 683,848 B | 398,848 B |
| Monty example 体积 | 14,718,232 B | 11,281,920 B |
| 增量 | +94 s / +14.03 MB | +219 s / +10.88 MB |

同配置首跑（run `48997052079`）为 Windows 196 s / 31 s；冷缓存与 runner 波动约 ±25%。
example 不是 CLI 本体，体积差主要来自 Monty + ruff 解析器依赖；CLI 真实增量待 M3 接入后
再测。

## 验收场景

`examples/monty_smoke.rs` 在双平台全部通过：

- host 返回 dict，脚本取键得 `42`；
- `print()` 输出被 `PrintWriter::collect_string` 收集；
- `raise ValueError("boom")` → `CodeErrorKind::Script`；
- host 返回 `Rejected` → 脚本收到 `RuntimeError`，trace 记录 `Error`；
- `for _ in range(100000000)` + `timeout_ms=20` → `CodeErrorKind::Timeout`。

`cargo test --features codemode-monty -p xai-grok-codemode`：45 passed / 0 failed（含新增
JSON ↔ Monty 容器类型与 round-trip 测试）。

## 实测发现

1. **`input_names` 必须与 `start` 的 inputs 同序**。Monty 的 `populate_inputs` 按位置写
   namespace slot，`MontyRun::new` 的 `input_names` 预占槽位；传空列表会让 `read_file`
   解析到 `grep` 的槽位，host 收到错误的函数名。adapter 现按 catalog 顺序传 Python 名。
2. **in-process 堆限额未启用**。`max_heap_bytes` 只是填入 `ResourceLimits`；没有全局
   `monty-alloc` 时不会生效，与计划一致，正式版由 worker 的 `--max-memory` 承担。
3. **OS 调用默认拒绝**。`RunProgress::OsCall` 统一以 `PermissionError` resume；async
   host 函数未声明，遇到 `ResolveFutures` 直接报 `Runtime`。
4. **Rust 1.98 只影响 feature 构建**。主 CI（1.94、feature 关闭）不编译 Monty；新增依赖
   使 `Cargo.lock` 增加约 60 个包，共享 ICU 2.0→2.4 等 semver 内升级已由 build
   `48996571123` 与 release-warm `48996571238` 双绿验证。

## 决策与后续

- Monty 保留为 v1 运行时；ABI 不变，psychoscript/rquickjs 仍为后备。
- 主线 toolchain 维持 1.94。用户可见试点前需单独拍板：升主线到 1.98，或把运行时放进用
  1.98 构建的 worker 二进制。spike 工作流可继续作为回归门。
- 下一步 M3：会话服务骨架 + 嵌套权限/hook/plan-mode 门（`prepare_tool_call` 抽取
  `run_tool_gate`）。
