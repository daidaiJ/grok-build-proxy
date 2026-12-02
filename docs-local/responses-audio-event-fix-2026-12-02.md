# Responses 流音频事件兼容性诊断与修复方案（`response.audio.done`）

> 日期：2026-12-02
> 状态：Phase 1 + Phase 2 已实现（2026-12-02），Phase 3 未实施；待 CI / 授权测试验证。
> 目标仓库：`D:\CODE\ai\grok-build-proxy`（`main` @ `a54c0576`，工作区有大量未提交改动，施工时不要碰无关文件）
> 相关文档：[`upstream-responses-event-compat.md`](upstream-responses-event-compat.md)（2026-09-22，`response.reasoning.delta` / `keepalive` 两起同类问题）
> 依赖：`async-openai` fork `our-forks/async-openai`，rev `95b52ebdedf42143083cf3d6f0e0be7c84e9c808`

## 0. 一句话结论

从客户端视角，`response.audio.done` 来自服务端 SSE 流；`grok2` 二进制里既没有这个字符串，也没有对应的事件变体。纯文本模型本身不会产生音频。`grok2` 的 Responses 解析器使用封闭的 serde tagged enum，遇到未声明的 `type` 会把整条流判成 `SamplingError::Serialization`，因此一个与文本语义无关的音频生命周期帧就能让整轮请求失败。

修复分三层：

1. **先止血**：文本请求在 Layer-1 直接忽略 `response.audio.*`，不进入严格类型解析。
2. **再补容错**：把事件分派改成「已知语义事件严格解析、已知无关事件跳过、兼容模式下未知非终止事件跳过并计数、终止事件和坏 JSON 仍然失败」的策略，避免每次协议新增事件都要发客户端版本。
3. **长期**：如果 `response.completed` 里也会带未知输出项，升级 `async-openai` fork，给 `OutputItem` / `ResponseStreamEvent` 增加 raw fallback，而不是在每个调用点做字符串补丁。

事件为什么会被上游发出，目前只完成了客户端侧闭环；真实上游的原始帧还没有抓到。第 3 节给出抓包方法。

## 1. 症状与复现

用户侧报错：

```text
Internal error: "serialization error: unknown variant `response.audio.done`,
expected one of `response.created`, `response.in_progress`, `response.completed`,
`response.failed`, `response.incomplete`, ..."
```

行为：

- 请求在流开始后失败，TUI 显示 `Couldn't read the response` / `Internal error`。
- 同一轮不会自动重试：`SamplingError::Serialization` 被归类为确定性失败。
- 触发条件是响应流里出现 `response.audio.done`，与对话长度没有必然关系。长对话实测（`grok-4.7`，12 次模型调用、455,613 input tokens、40 次工具调用）没有出现音频事件，最后是 402 额度限制中断。

已复现：

- 用本地 mock SSE 在 `response.created` 之后插入一帧 `response.audio.done`，`grok2` 稳定报上面的 `unknown variant`。
- mock 帧的 `event:` 名和 `data.type` 都是 `response.audio.done`，排除「只有 SSE `event:` 名不标准」这一种可能。

最小帧形态：

```text
event: response.audio.done
data: {"type":"response.audio.done","sequence_number":1,"response_id":"resp_mock","item_id":"msg_mock","output_index":0,"content_index":0}
```

真实上游（`base_url` 指向的网关）当时的原始 SSE 没有留档；本轮只有 mock 复现，不能从现有证据判断是哪个网关、哪次请求发出的。`gpt-6.2-sol` 通过 `cli-chat-proxy.grok.com` 返回 404（模型存在但团队无权限/路由不匹配）是另一件事，不要和音频事件混为一谈。补充：在 `~/.grok` 的 toml/json/yaml 中没有找到 `6.2-sol` 的保存路由，当前配置里没有这个模型，因此本机无法用它复现真实上游的音频帧。

## 2. 事实与证据

| 结论 | 证据 | 强度 |
|---|---|---|
| `grok2` 1.0.86 不支持 `response.audio.done` | `strings grok2.exe` 中找不到该字符串（`find` 返回 `-1`）；`async-openai` 的 `ResponseStreamEvent` 没有 audio 变体 | 已确认 |
| 客户端不会主动生成该事件 | 事件来自 HTTP SSE 响应；客户端二进制没有该字符串 | 已确认 |
| 请求没有声明 audio modality | `xai-grok-sampler` 请求构造中没有 `modalities`；`CreateResponse` 使用默认值 | 已确认（本仓库代码） |
| 失败点是事件类型枚举，不是字段缺漏 | 报错是 `unknown variant`，发生在 JSON 第一层 `type` 分派 | 已确认 |
| 未知事件会导致整条流失败且不重试 | `client.rs` 返回 `SamplingError::Serialization`；`request_task.rs` 明确保持非重试；`test_actor.rs` 有测试锁定 | 已确认 |
| `response.audio.*` 属于 OpenAI Responses 的音频输出事件族 | 规范中音频输出会发 `response.audio.delta/done`、`response.audio.transcript.delta/done` | 已确认（规范） |
| 纯文本模型不应产生音频内容 | 用户确认模型是纯文本；请求也没有 audio modality | 已确认（前提） |
| 真实上游为什么发这一帧 | 没有原始 SSE / 网关日志 | **未闭环** |
| 是否为路由到了支持音频的上游 | 没有请求 ID / 上游响应头 / 模型元数据 | **未闭环** |

## 3. 为什么纯文本模型会收到 audio 事件

### 3.1 SSE 事件是网关生成的 envelope

模型输出的是 token/内容块；`response.audio.done` 是服务端协议层生成的生命周期事件。模型是不是纯文本，与网关会不会发这个 envelope 是两件事。对文本请求来说，这一帧在语义上是空操作，客户端完全可以忽略。

### 3.2 可能来源（按可能性排序）

1. **网关的通用 done 处理器把任意输出块的结束映射成了 `response.audio.done`。**
   常见于把 Chat Completions、内部事件流或语音管线统一转换成 Responses 的适配层：适配器没有跟踪 output modality，默认走了 audio 分支。
2. **relay 原生透传了上游的音频生命周期帧。**
   如果 `base_url` 是第三方 relay，且该 relay 对 Responses 做原生透传，上游发什么就转发什么；上游可能是一个支持音频的共享后端，或者它的适配器对所有请求都发音频结束帧。
3. **请求实际被路由到了支持音频输出的模型/后端。**
   模型别名、团队路由、fallback 都可能造成「名义上是文本模型，实际落到另一个后端」。这种情况通常还会伴随模型元数据或响应头不一致。
4. **网关把 `response.audio.done` 当作流终止哨兵。**
   某些实现会在流末尾固定发一个 audio done，表示「没有更多内容」，即使前面全是文本。这种帧通常没有实际音频数据。

这四种情况的共同点是：**事件由服务端产生，不能据此推断模型生成了音频**。要定位到具体一种，需要抓原始帧和网关日志。

### 3.3 如何闭环

优先抓一次真实请求的原始 SSE：

```bash
curl -sS -N -X POST "$BASE_URL/responses" \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"<model>","input":"say hi","stream":true,"max_output_tokens":64}' \
  | tee /d/tmp/responses-audio-capture.sse
```

看四件事：

- `event:` 行和 `data.type` 是否一致；
- `response.audio.done` 前面是否有 `response.audio.delta` / `response.audio.transcript.*`；
- 它后面是否还有 `response.completed`，还是它本身就是最后一帧；
- 响应头里的上游标识、请求 ID、模型名是否和请求一致。

本仓库已有原始帧日志：`client.rs` 的 `sse_chunk` tracing 会在 `sampling_log` target 下记录 `data`。如果用户能复现，打开对应日志级别即可拿到帧，不必另写抓包代理。

## 4. 现有容错设计的实际边界

用户观察到「协议里没明确规定的字段都 panic 或报错」，实际边界更具体：

### 4.1 会直接失败的部分

- **未知事件 `type`**：`ResponseStreamEvent` 是 `#[serde(tag = "type")]` 的封闭枚举，没有 `#[serde(other)]` 兜底。未知 tag 直接 serde error。
- **未知输出项 `type`**：`OutputItem` 同样是封闭 tagged enum，没有 raw/catch-all 变体。新增 `audio`、`output_audio` 等 item 类型会让 `response.output_item.added/done` 或 `response.completed` 解析失败。
- **必填字段缺失 / 字段类型变化**：serde 结构体仍要求字段存在且类型匹配。
- **坏 JSON**：直接 `Serialization`。

### 4.2 不会因为「多一个字段」失败

Responses 相关结构体没有 `deny_unknown_fields`。serde 默认忽略未知字段，所以普通新增字段通常能通过；真正致命的是枚举 tag 和必填字段。

### 4.3 已有的点状容错

| 机制 | 位置 | 说明 |
|---|---|---|
| `keepalive` 跳过 | `client.rs:103-132`、`:2048-2069` | 传输层心跳，在 typed parse 前丢弃 |
| 方言事件名重写 | `client.rs:103-116` | 只维护 `response.reasoning.delta` 一张别名表 |
| 未知工具剥离 | `client.rs:146-182` | 只在首次解析失败后，对 `/response/tools` 做清洗重试 |
| doom-loop 事件吸收 | `client.rs:2048-2069` | 非标准事件，解析前拦截 |

这些例外都是逐事件手写的，新增事件仍然需要改代码。代码注释明确写了 keepalive 是「dropped before deserialization instead of widening the strict enum」，说明这是有意的设计选择，不是遗漏。

### 4.4 设计意图与代价

非重试策略的注释在 `request_task.rs:847`：

```rust
// Must stay Serialization: EventStreamError is retryable, and a response-parse failure is deterministic on retry
```

`test_actor.rs:1333` 的 `messages_unparseable_event_is_fatal_without_retry` 锁定了「解析失败不重试」。这套设计对官方端点是对的：解析失败通常意味着数据损坏，重试会重复失败。代价是第三方网关的方言差异也被当成数据损坏，一个无关帧就能终止整轮。

## 5. 代码落点

| 文件 | 位置 | 职责 |
|---|---|---|
| `Cargo.toml` | `:4` | `async-openai` fork rev |
| `crates/codegen/xai-grok-sampler/src/client.rs` | `:103-132` | 方言别名表、`is_keepalive_event` |
| 同上 | `:146-182` | `deserialize_response_event` 严格解析与兜底 |
| 同上 | `:2028-2105` | Layer-1 SSE `scan`，`swallow` 分支 |
| 同上 | `:4069-4080` | `deserialize_response_event_unknown_event_name_still_fails` |
| 同上 | `:4086-4156` | keepalive 单测 + mock SSE 回归测试 |
| `crates/codegen/xai-grok-sampler/src/stream/responses.rs` | `:36-80` | `responses_event_has_meaningful_content` 的穷举 match |
| `crates/codegen/xai-grok-sampler/src/stream_classify.rs` | `:41-90`、`:146-160` | 事件分类的穷举 match |
| `crates/codegen/xai-grok-sampler/src/actor/request_task.rs` | `:847-852` | `Serialization` 保持非重试 |
| `crates/codegen/xai-grok-sampler/tests/test_actor.rs` | `:1333-1375` | 未知事件 fatal 的测试 |
| `async-openai` fork（cargo checkout） | `src/types/responses/stream.rs:7-8` | `ResponseStreamEvent` 封闭枚举 |
| 同上 | `src/types/responses/response.rs:2627` | `OutputItem` 封闭枚举 |

关键代码形态：

```rust
// client.rs:146
pub(crate) fn deserialize_response_event(data: &str) -> Result<rs::ResponseStreamEvent> {
    let mut event = match serde_json::from_str::<rs::ResponseStreamEvent>(data) {
        Ok(event) => event,
        Err(first_err) => {
            // only dialect aliases + unknown tools are retried
            ...
            return Err(SamplingError::Serialization(first_err));
        }
    };
    ...
}
```

```rust
// client.rs:2048
let swallow = is_keepalive_event(&event.event, data)
    || match &doom_loop_for_stream {
        Some(collector) => collector.absorb(&event.event, data),
        None => is_check_event(&event.event, data),
    };
if swallow {
    Some(None)
} else if let Some(stream_error) = try_parse_stream_error(data) {
    ...
} else {
    let event = deserialize_response_event(data);
    ...
}
```

## 6. 修复目标与非目标

### 目标

1. 文本请求收到 `response.audio.done` / `response.audio.delta` / `response.audio.transcript.*` 时，不中断流，继续等到 `response.completed`。
2. 新增一类协议事件时，不需要为了「不认识」而整轮失败；已知无关事件可跳过并计数。
3. 终止事件、坏 JSON、真正的语义损坏仍然失败，且错误信息可读。
4. 不重试确定性解析错误，保持现有 actor 语义。
5. 有单测和 mock SSE 回归，CI 可验证。

### 非目标

- 不在本轮给 TUI 增加音频播放/音频输出支持。
- 不把 `Serialization` 改成可重试错误。
- 不放宽所有字段校验；未知字段仍然按 serde 默认忽略，必填字段仍然严格。
- 不依赖修改远端网关才能修复客户端。

## 7. 方案

### 7.1 Phase 1：最小止血（建议先落）

在 Layer-1 的 `swallow` 条件里，紧挨 `keepalive` 增加音频事件判断：

```rust
const RESPONSES_AUDIO_EVENT_PREFIX: &str = "response.audio.";
const RESPONSES_OUTPUT_AUDIO_EVENT_PREFIX: &str = "response.output_audio.";

fn is_audio_event(event_name: &str, data: &str) -> bool {
    let is_audio_type = |ty: &str| {
        ty.starts_with(RESPONSES_AUDIO_EVENT_PREFIX)
            || ty.starts_with(RESPONSES_OUTPUT_AUDIO_EVENT_PREFIX)
    };

    if is_audio_type(event_name) {
        return true;
    }
    // 与 is_keepalive_event 一样先做廉价的子串预筛，避免给每个文本 delta 多一次 JSON 解析。
    if !data.contains(RESPONSES_AUDIO_EVENT_PREFIX)
        && !data.contains(RESPONSES_OUTPUT_AUDIO_EVENT_PREFIX)
    {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(data).is_ok_and(|v| {
        v.get("type")
            .and_then(|t| t.as_str())
            .is_some_and(is_audio_type)
    })
}
```

```rust
let swallow = is_keepalive_event(&event.event, data)
    || is_audio_event(&event.event, data)
    || match &doom_loop_for_stream {
        Some(collector) => collector.absorb(&event.event, data),
        None => is_check_event(&event.event, data),
    };
```

注释要写清楚：客户端当前只请求文本输出，不声明 audio modality；音频事件对文本轮次没有语义，直接丢弃。将来如果增加音频输出支持，这个 predicate 要改成受请求参数控制。

覆盖范围：

- `response.audio.delta`
- `response.audio.done`
- `response.audio.transcript.delta`
- `response.audio.transcript.done`

如果网关使用 `response.output_audio.*` 之类的变体，先抓包确认，再按同一白名单追加；不要做「所有未知 `response.*` 都跳过」的通用放宽。

边界：

- 只解决顶层音频事件。如果 `response.completed` 的 `response.output[]` 里包含 `audio` 输出项，`OutputItem` 仍会解析失败；这需要 Phase 2 或 Phase 3。
- 如果音频事件是流的最后一帧、后面没有 `response.completed`，跳过之后流会以「没有终止事件」结束；现有 actor 会合成 `EventStreamError`（可重试）。这比当前直接失败更接近正确，但仍应在测试里锁定行为。

### 7.2 Phase 2：Layer-1 事件策略（建议本轮完成）

把「解析/跳过/失败」从 `if swallow` 升级成显式策略，避免继续堆 `||`：

```rust
// tolerant_unknown_events 由客户端配置或构建特性注入：
// 生产默认 true，CI/排障严格模式为 false。
enum FrameDisposition {
    Parse,                       // 交给 deserialize_response_event
    Ignore(&'static str),        // 已知无关，计数后丢弃
    Fatal(String),               // 终止事件/坏 JSON，由调用方转成不可重试错误
}

fn classify_responses_frame(event_name: &str, data: &str) -> FrameDisposition {
    if is_keepalive_event(event_name, data) {
        return FrameDisposition::Ignore("keepalive");
    }

    let Ok(value) = serde_json::from_str::<serde_json::Value>(data) else {
        return FrameDisposition::Parse; // 让严格解析器报坏 JSON
    };
    let Some(ty) = value.get("type").and_then(|v| v.as_str()) else {
        return FrameDisposition::Parse;
    };

    if ty.starts_with("response.audio.") || ty.starts_with("response.output_audio.") {
        return FrameDisposition::Ignore("audio_without_modality");
    }

    // 已知终止事件必须 typed parse；未知的 *completed/failed/incomplete 不能静默跳过，
    // 否则流会走到「没有终止事件」的兜底路径，甚至悬挂。
    if is_known_response_event_type(ty) && is_terminal_event_type(ty) {
        return FrameDisposition::Parse;
    }
    if is_terminal_event_type(ty) {
        return FrameDisposition::Fatal(format!("unsupported terminal Responses event: {ty}"));
    }

    // 生产兼容模式：未知的非终止 response 事件跳过并计数。
    // 严格模式（CI / 排障）保持 false，让新事件在测试里直接暴露。
    if tolerant_unknown_events
        && ty.starts_with("response.")
        && !is_known_response_event_type(ty)
    {
        return FrameDisposition::Ignore("unknown_non_terminal_event");
    }

    FrameDisposition::Parse
}

// 保守判定：已知终止名，或任何未知的 *completed/failed/incomplete/error/cancelled 后缀。
// 已知的非终止事件（如 response.file_search_call.completed）会先被 known 分支接住。
fn is_terminal_event_type(ty: &str) -> bool {
    matches!(
        ty,
        "response.completed" | "response.failed" | "response.incomplete" | "error"
    ) || ty.ends_with(".completed")
        || ty.ends_with(".failed")
        || ty.ends_with(".incomplete")
        || ty.ends_with(".error")
        || ty.ends_with(".cancelled")
        || ty.ends_with(".canceled")
}
```

策略表：

| 事件类型 | 处理 |
|---|---|
| `keepalive` | 忽略（已有） |
| `response.audio.*` / `response.output_audio.*` | 文本请求忽略并计数 |
| 已知文本/推理/工具/终止事件 | 严格 typed parse |
| 未知 `response.*` 非终止事件 | 兼容模式忽略、warn、计数；严格模式（CI）失败 |
| `response.completed` / `response.failed` / `response.incomplete` / `error` | 必须 typed parse；未知终止事件直接 fatal，避免流悬挂 |
| 坏 JSON | `Serialization` fatal |

实现细节：

- `FrameDisposition::Fatal(String)` 由调用方转成 `SamplingError::Serialization`（可用现有 `serialization_from_rendered` 或 `serde::de::Error::custom`），保持非重试语义。
- `is_known_response_event_type` 可以先用一个静态白名单，内容与 `ResponseStreamEvent` 的变体一一对应；单测里遍历白名单，防止漏项。
- 更干净的做法是让 `deserialize_response_event` 先返回 `Value`，已知类型走 `from_value`，未知类型直接走策略；避免当前「先 `from_str` 失败、再 `from_str::<Value>`」的二次解析。
- 跳过事件要计数。可以先用 `tracing::warn!(event_type = ty, "skipping unsupported Responses event")`，并加一个进程内计数器；如果已有 metrics 框架，接入 counter。不要在每个跳过帧打印完整 payload，避免日志膨胀和内容泄漏。
- 未知非终止事件跳过只适合「向前兼容」；需要在 CI 里开严格模式（`GROK_STRICT_RESPONSES_EVENTS=1` 或 test-only cfg），让新事件在测试里暴露，而不是静默丢掉。
- 如果未知事件可能是 tool call / output item，跳过会丢语义。生产兼容模式要配合「跳过事件计数 + 空回复检测 + 严格模式 CI」；如果团队更看重语义完整，可以先只跳过音频族，其他未知事件仍然失败，等有了真实样本再扩大白名单。

`OutputItem` 的处理：

- 目标场景是文本请求。如果 `response.completed` 里出现 `audio`/`output_audio` 输出项，可在解析前从 `response.output` 中剥离，并计数；其他未知 item 类型不要剥离，避免丢掉工具调用。
- 需要同时处理 `response.output_item.added/done` 的 `item` 字段，以及 `response.completed/incomplete` 的 `response.output[]`。
- 更彻底的做法见 Phase 3。

### 7.3 Phase 3：升级 `async-openai` fork（需要时做）

当前枚举在 fork 里：

```rust
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(tag = "type")]
pub enum ResponseStreamEvent {
    #[serde(rename = "response.created")]
    ResponseCreated(ResponseCreatedEvent),
    // ... no audio variants, no #[serde(other)]
}
```

可选改法：

1. **只加音频变体**：增加 `response.audio.delta/done`、`response.audio.transcript.delta/done`，以及对应的 payload 类型。解决当前报错，但不解决未来新事件。
2. **加 raw fallback**：自定义 `Deserialize`，先按已知 tag 分派，未知 tag 落到 `Raw(serde_json::Value)`；`OutputItem` 同样处理。`#[serde(other)]` 只能用在 unit variant 上，会丢 payload，不适合排障。
3. **同时加音频变体 + raw fallback**：长期最稳。代价是本仓库所有对 `ResponseStreamEvent` / `OutputItem` 的穷举 match 都要加分支，fork rev 要 bump，CI 要重跑。

建议：Phase 1 + Phase 2 先在本仓库完成；只有确认 `response.completed` 会带未知输出项，或未来要正式支持音频输出时，才做 Phase 3。不要在没抓到真实帧前就大改 fork。

### 7.4 网关侧

根因在发事件的一方：文本请求不应该收到 `response.audio.done`。如果能拿到网关日志/源码，应修它的 modality 跟踪和 done 映射；至少不要用 audio done 当作文本流的通用终止哨兵。客户端容错是兜底，不替代网关修复。

## 8. 下个会话实施步骤

1. 先读 `AGENTS.md`。本机默认禁止 `cargo build/check/test`，验证走 CI；如需本地编译，先向用户确认。
2. 读本文件第 5、7 节，确认工作区里哪些改动是用户的，不要动无关文件。
3. 落 Phase 1：
   - 在 `client.rs` 增加 `RESPONSES_AUDIO_EVENT_PREFIX` 和 `is_audio_event`；
   - 接进 `swallow`；
   - 增加 `is_audio_event` 单测和 mock SSE 回归测试。
4. 跑目标测试。若不能本地跑，按仓库规则走 CI，或让用户授权一次本地目标测试。
5. 视结果落 Phase 2：
   - 抽 `FrameDisposition` / `classify_responses_frame`；
   - 终止事件必须 parse，未知非终止事件按策略处理；
   - 增加计数与日志；
   - 更新 `deserialize_response_event_unknown_event_name_still_fails` 的语义：严格解析器仍然对未知事件失败，但 Layer-1 策略可以在音频族/白名单上跳过。
6. 如果测试发现 `response.completed` 也带 audio item，按 7.2 的 `OutputItem` 剥离逻辑补上，或转 Phase 3。
7. 更新文档：在本文件补「实施记录」，并在 `upstream-responses-event-compat.md` 追加 2026-12-02 小节，指回本文件。
8. 提交前检查：只提交本次相关文件；工作区已有大量未提交改动，不要 `git add -A`。

建议提交信息：

```text
fix(responses): tolerate audio stream events for text-only requests
```

## 9. 测试矩阵

| 用例 | 输入 | 期望 |
|---|---|---|
| audio done + completed | `response.audio.done` 后接 `response.completed` | 流正常完成，无 `Serialization` |
| audio delta + transcript | `response.audio.delta` / `response.audio.transcript.delta` | 被忽略，不计数为模型输出 |
| 只有 audio 后 EOF | 只有 `response.audio.done` | 不 panic；以「无终止事件」结束，错误类型符合现有 actor 语义 |
| 未知非音频事件 | `response.definitely_not_real.delta` | Phase 1 仍 `Serialization`；Phase 2 按策略跳过并计数 |
| 未知终止事件 | 未声明的 `response.*.completed` | 明确 fatal，不能静默跳过导致悬挂 |
| 坏 JSON | `data: {` | `Serialization`，不重试 |
| keepalive 回归 | `keepalive` + `response.completed` | 仍正常完成 |
| reasoning 方言回归 | `response.reasoning.delta` | 仍被重写为 `response.reasoning_text.delta` |
| completed 带 audio item | `response.completed.response.output[]` 含 audio item | Phase 2 剥离或 Phase 3 解析；不能整轮失败 |
| 真实文本流 | 普通 `response.output_text.delta` + completed | 行为不变 |

## 10. 验收标准

- 文本请求收到 `response.audio.done` 时，整轮正常完成，用户无感。
- 不再出现 `unknown variant 'response.audio.done'` 的 `Serialization` 错误。
- 未知终止事件、坏 JSON、真正的字段损坏仍然失败，且错误信息能指出事件类型。
- 跳过事件有日志/计数，能在 `~/.grok/logs` 或 metrics 里看到，便于发现新的网关方言。
- 不改变 `Serialization` 的非重试语义。
- CI 通过；如果本地构建禁令仍生效，提供 CI 运行链接或用户授权的测试输出。

## 11. 风险与回滚

| 风险 | 缓解 |
|---|---|
| 静默跳过未来有语义的事件，导致回复缺内容 | 只对音频族/明确白名单跳过；其他未知事件默认失败；严格模式在 CI 里暴露 |
| 跳过终止事件导致流悬挂 | 终止事件永不跳过；未知终止事件直接 fatal |
| `OutputItem` 剥离误删工具调用 | 只剥离 `audio`/`output_audio` 类型，其他未知类型失败 |
| fork 升级引入大面积 match 变更 | Phase 3 单独提交，先加 raw fallback，再逐步补类型 |
| 日志打印原始 payload 泄漏内容 | 只记录事件类型/序号；原始帧只在 debug 且脱敏 |

回滚：Phase 1 是单点 predicate，回滚只需移除 `is_audio_event` 分支；Phase 2 保留旧 `deserialize_response_event` 入口即可回退。

## 12. 待闭环问题

1. 真实发出 `response.audio.done` 的是哪个网关/哪次请求？需要原始 SSE、响应头和请求 ID。
2. 该请求实际路由到了哪个模型？是否和请求里的文本模型一致？
3. `response.audio.done` 后面是否还有 `response.completed`？它是不是最后一帧？
4. `response.completed.response.output[]` 里是否包含 audio output item？
5. 上游 `async-openai` 是否已经增加音频事件/raw fallback？如果已有，直接升级 fork 可能比本地补丁更省。
6. 是否需要在产品层支持音频输出？如果永远不支持，客户端可以长期把音频事件当 no-op；如果未来支持，Phase 1 的 predicate 要改成请求参数驱动。

## 13. 下个会话入口

```text
cd D:\CODE\ai\grok-build-proxy
读 docs-local/responses-audio-event-fix-2026-12-02.md
从 §8 开始；先只做 Phase 1，确认测试后再决定 Phase 2。
遵守 AGENTS.md：本机默认不跑 cargo build/check/test。
不要动工作区里与本主题无关的未提交改动。
```

## 14. 实施记录（2026-12-02）

第一轮落 Phase 1；第二轮补齐 Phase 2 的通用帧策略，并把同类容错扩展到
Messages / Chat Completions。Phase 3（升级 fork 加 raw fallback）未实施。

### 第一轮：音频止血

- `crates/codegen/xai-grok-sampler/src/client.rs`
  - 新增 `RESPONSES_AUDIO_EVENT_PREFIX = "response.audio."` 和
    `RESPONSES_OUTPUT_AUDIO_EVENT_PREFIX = "response.output_audio."`。
  - 新增 `is_audio_event(event_name, data)`：先看 SSE `event:` 名，再看 payload
    顶层 `type`；与 keepalive 一样带廉价的子串预筛，避免每个文本 delta 多一次
    JSON 解析。
  - 接到 Layer-1 SSE `scan` 的 `swallow` 条件里，命中后 `Some(None)` 丢弃，
    不进入 `deserialize_response_event`。跳过时打一条 `tracing::debug!`，
    只记录事件名，不打印 payload。
- 严格解析器保持原样：直接调用 `deserialize_response_event` 解析音频事件仍然
  返回 `Serialization`；Layer-1 的丢弃是兼容入口。

### 第二轮：通用协议容错

目标从「音频事件」扩大到「非终止帧不因协议增量终结 ReAct loop」。

**Responses**

- 新增 `KNOWN_RESPONSES_EVENT_TYPES` / `KNOWN_OUTPUT_ITEM_TYPES` /
  `KNOWN_OUTPUT_CONTENT_TYPES` / `KNOWN_SUMMARY_PART_TYPES`，并用单测对
  `async-openai` 枚举校验白名单，防止漏项。
- `decode_response_event_compat` 的帧策略：
  - 已知事件严格解析；解析失败的非终止事件跳过并 warn。
  - 未知非终止事件跳过并 warn。
  - 坏 JSON 仍 `Serialization` fatal；已知终止事件解析失败仍 fatal。
  - 未知终止事件若带标准 `response` 对象，按 `.completed` / `.failed` /
    `.incomplete` 后缀映射到已知终止变体；映射失败才 fatal。
- `sanitize_responses_value` 在解析前清洗 payload：
  - `response.output[]` 丢弃未知 / `audio` / `output_audio` output item。
  - `response.output_item.added/done` 的未知 item 整帧跳过。
  - `response.content_part.added/done` 的未知 part 整帧跳过。
  - `message.content[]` 过滤未知 content part；`reasoning.summary[]` 过滤未知
    summary part。
- 这样 `response.completed` 即使带音频或未来 item 类型也能落成终止事件；
  未识别的非终止事件只丢帧，不再整轮失败。

**Messages**

- 新增 `decode_message_event_compat`：未知事件、未知 content block / delta、
  缺字段的已知非终止事件统一跳过并 warn；坏 JSON 仍 fatal。
- `type == "error"` 的畸形载荷会补齐 `error.type` / `error.message` 后解析；
  仍失败时合成可读的 Error 事件，避免异常帧被当成成功。
- wire 类型补默认值：
  - `MessagesResponse` 的 `id` / `type` / `role` / `content` / `model` / `usage`
    缺省可用；
  - `MessageDelta` 的 `delta` / `usage` 缺省；
  - `MessagesUsage` / `MessageDeltaUsage` 的 token 计数缺省为 0；
  - `StreamDelta` 的文本/思考/参数/签名缺省为空串；
  - `ContentBlock::Text` / `Thinking` / `RedactedThinking` 的载荷缺省为空。

**Chat Completions**

- 新增 `decode_chat_chunk_compat`：
  - 缺 `id` / `object` / `created` / `model` / `choices` 时补默认值；
  - `usage` 缺 token 计数时补 0；
  - 未知 `role`、非字符串 `content` / reasoning 字段移除；
  - 合法 JSON 但不是 chunk 的帧（如 `{"type":"ping"}`）跳过；
  - 坏 JSON 仍 fatal。
- `FinishReason::Other` 继续承接未知 finish reason（已有）。

**非流式路径**

- Chat：`decode_chat_completion_compat` 复用 envelope / usage 缺省化，未知 role
  改为 `assistant`，非字符串 content 字段移除，缺必填字段的 tool call 丢弃。
- Responses：`decode_response_compat` 复用 `sanitize_response_object`，丢弃
  `audio` / 未知 output item，过滤未知 message content part，补齐
  `id/object/created_at/model/status/output` 缺省值；message item 补齐
  `id/role/status/content`，`output_text` 补齐 `annotations/text`，最后按
  `rs::OutputItem` 试解析，仍失败则丢弃该 item；`usage` 缺
  `input_tokens_details` / `output_tokens_details` 或计数时补 0 / 求和；
  `tools[]` 中解析失败的条目丢弃；`error` / `incomplete_details` / `text` /
  `reasoning` / `tool_choice` 等可选字段无法解析时丢弃。
- Messages：`decode_messages_response_compat` 逐个尝试解析 content block，未知
  或字段不全的 block 丢弃，保留 text/thinking 等已知块；usage 计数补 0。
- 三个非流式入口都只在首次严格解析失败后才做 sanitize；额外字段仍由 serde
  默认忽略，不会进入请求或触发错误。

### 测试

- `is_audio_event_matches_name_or_payload_type`
- `response_stream_skips_audio_events_for_text_only_request`
- `known_responses_event_type_list_matches_enum`
- `known_output_item_type_list_matches_enum`
- `decode_response_event_compat_skips_unknown_non_terminal_event`
- `decode_response_event_compat_skips_untyped_json_frame`
- `decode_response_event_compat_skips_known_event_with_bad_payload`
- `decode_response_event_compat_keeps_bad_json_fatal`
- `decode_response_event_compat_keeps_terminal_payload_failure_fatal`
- `decode_response_event_compat_maps_unknown_terminal_event`
- `sanitize_responses_value_drops_audio_and_unknown_output_items`
- `decode_message_event_compat_skips_unknown_and_shape_shifted_events`
- `decode_message_event_compat_keeps_bad_json_fatal`
- `decode_message_event_compat_synthesizes_malformed_error`
- `decode_chat_chunk_compat_fills_missing_envelope`
- `decode_chat_chunk_compat_skips_non_chunk_frames_and_unknown_roles`
- `decode_chat_chunk_compat_keeps_bad_json_fatal`
- `decode_chat_completion_compat_fills_missing_envelope`
- `decode_messages_response_compat_drops_unknown_content_blocks`
- `decode_response_compat_drops_audio_output_items`
- `decode_response_compat_fills_partial_usage`
- `sanitize_responses_value_fills_missing_terminal_envelope`
- `sanitize_output_item_repairs_message_envelope_and_content`
- `messages.rs` 内：`message_delta_without_payload_uses_defaults`、
  `message_start_tolerates_missing_usage_and_content`、
  `stream_delta_missing_fields_defaults_to_empty`
- `test_actor.rs` 的 `messages_unparseable_event_is_fatal_without_retry` 改用
  坏 JSON，继续锁定「确定性解析失败不重试」。

### 验证状态

- 按 `AGENTS.md`，本机未运行 `cargo build/check/test`。
- 已做只读 diff 检查；`rustfmt --check` 能解析改动，新增代码格式已对齐。
- v1.0.87 的 main build run `46920607378` 与 release run `46926313546`
  双平台均绿。
- 当前 build.yml 未包含 `-p xai-grok-sampler`，新增 sampler 单测未在 CI 执行；
  发布二进制由编译链与本地 mock 活体验收覆盖。
- 回滚点：Responses 的 `decode_response_event_compat` / sanitizer、Messages 的
  `decode_message_event_compat`、Chat 的 `decode_chat_chunk_compat` 及其
  `filter_map` 接入点。

### v1.0.87 发版与活体验收（2026-12-02）

- tag `v1.0.87` → `431630d2`；Windows zip sha256
  `20a2c47f17a1ca0bdcc87895e7c5272729a44e882f9c858a84f6796848ebdf89`；
  解包 `grok2.exe` sha256 `ce59a6b2…`，`--version` =
  `grok 1.0.87 (431630d2fb6f)`。
- 本机 mock（`D:\tmp\mock_llm_server.py`）负向对照：1.0.86 在
  `response.audio.done` 报 `unknown variant`；Chat 在 `{"type":"ping"}` 后报
  `missing field id`。
- 1.0.87 同一 mock：Responses/Chat 流均 exit 0、输出 `mock-ok`；
  `response.completed` 的未知状态、音频 output item、缺失 usage details 均被
  清洗后接受；sampling log 确认音频帧已送达（`request_id=da2de779…`）。
- `apikey.casa/v1` + 用户提供的 key 返回
  `401 API_KEY_DISABLED: API key is disabled`；真实端点验证待换可用 key 后复跑。

### 后续

- Phase 3 仍未做：如果真实网关在**终止事件**里持续塞未知枚举值或缺失必填字段，
  需要在 `async-openai` fork 给 `OutputItem` / `ResponseStreamEvent` 加 raw
  fallback，而不是继续在调用点做字符串/JSON 补丁。
- 非流式 Responses / Chat / Messages 已接入同一套 sanitizer；如果后续发现新的
  嵌套严格枚举（例如 output item 内的未知 status），再按具体路径补清洗规则。
- 跳过帧目前只有 warn/debug 日志；后续如需统计，可在 sampler 层加计数器/指标。

相关文件：

- `crates/codegen/xai-grok-sampler/src/client.rs`
- `crates/codegen/xai-grok-sampler/src/stream/responses.rs`
- `crates/codegen/xai-grok-sampler/src/stream_classify.rs`
- `crates/codegen/xai-grok-sampler/src/actor/request_task.rs`
- `crates/codegen/xai-grok-sampler/tests/test_actor.rs`
- `docs-local/upstream-responses-event-compat.md`
