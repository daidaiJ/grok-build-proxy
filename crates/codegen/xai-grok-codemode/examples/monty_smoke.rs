//! Manual M2 spike: drive Monty through the Code Mode ABI with a fake host.
//!
//! `cargo run -p xai-grok-codemode --features codemode-monty --example monty_smoke`

use serde_json::{Value, json};
use xai_grok_codemode::{
    Catalog, CatalogTool, CodeErrorKind, CodeLanguage, CodeLimits, CodeRequest, CodeResult,
    HostCallBridge, HostCallError, MontyRuntime, MontyTool, run_request,
};

struct FakeHost {
    reject_grep: bool,
    calls: Vec<(String, Value)>,
}

impl FakeHost {
    fn new(reject_grep: bool) -> Self {
        Self {
            reject_grep,
            calls: Vec::new(),
        }
    }
}

impl HostCallBridge for FakeHost {
    fn call(&mut self, name: &str, args: Value) -> Result<Value, HostCallError> {
        self.calls.push((name.to_string(), args.clone()));
        match name {
            "read_file" => Ok(json!({
                "path": args.get("target_file").cloned().unwrap_or(Value::Null),
                "bytes": 42,
            })),
            "grep" if self.reject_grep => Err(HostCallError::Rejected {
                message: "grep denied by policy".to_string(),
            }),
            "grep" => Ok(json!(["needle"])),
            other => Err(HostCallError::UnknownTool {
                name: other.to_string(),
            }),
        }
    }

    fn emit(&mut self, text: &str) {
        print!("{text}");
    }

    fn cancelled(&self) -> bool {
        false
    }
}

fn tools() -> Vec<MontyTool> {
    let read_file = CatalogTool::new(
        "read_file",
        "Read a file from the workspace.",
        json!({
            "type": "object",
            "properties": {
                "target_file": {"type": "string"},
                "limit": {"type": ["integer", "null"]}
            },
            "required": ["target_file"]
        }),
        true,
    );
    let grep = CatalogTool::new(
        "grep",
        "Search file contents.",
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string"},
                "glob": {"type": ["string", "null"]}
            },
            "required": ["pattern"]
        }),
        true,
    );
    Catalog::new(vec![read_file, grep])
        .expect("spike catalog")
        .tools()
        .iter()
        .map(MontyTool::from_catalog)
        .collect()
}

fn request(code: &str, timeout_ms: u64) -> CodeRequest {
    CodeRequest {
        code: code.to_string(),
        language: CodeLanguage::Python,
        limits: CodeLimits {
            timeout_ms,
            ..CodeLimits::default()
        },
        parent_call_id: "monty-spike".to_string(),
        turn_id: None,
        catalog_digest: "monty-spike".to_string(),
    }
}

fn run(code: &str, timeout_ms: u64, host: &mut dyn HostCallBridge) -> CodeResult {
    let mut runtime = MontyRuntime::new(tools());
    run_request(&mut runtime, &request(code, timeout_ms), host)
}

fn main() {
    let mut host = FakeHost::new(false);
    let result = run(
        "result = read_file(target_file=\"src/main.rs\")\nprint(result)\nresult",
        5_000,
        &mut host,
    );
    println!(
        "debug value scenario: calls={:?} error={:?} value={:?} output={:?}",
        host.calls, result.error, result.value, result.output
    );
    assert!(
        result.error.is_none(),
        "value scenario failed: {:?}",
        result.error
    );
    assert_eq!(result.value, Some(json!(42)));
    assert_eq!(host.calls.len(), 1);
    assert_eq!(host.calls[0].0, "read_file");
    assert_eq!(host.calls[0].1, json!({"target_file": "src/main.rs"}));

    let result = run("print(\"hello from monty\")\n41 + 1", 5_000, &mut host);
    assert!(
        result.error.is_none(),
        "print scenario failed: {:?}",
        result.error
    );
    assert_eq!(result.value, Some(json!(42)));
    assert!(result.output.contains("hello from monty"));

    let result = run("raise ValueError(\"boom\")", 5_000, &mut host);
    let error = result.error.expect("script error");
    assert_eq!(error.kind, CodeErrorKind::Script);
    assert!(error.message.contains("ValueError"), "{:?}", error);

    let mut rejecting = FakeHost::new(true);
    let result = run("grep(pattern=\"needle\")", 5_000, &mut rejecting);
    let error = result.error.expect("host rejection error");
    assert_eq!(error.kind, CodeErrorKind::Script);
    assert!(error.message.contains("denied by policy"), "{:?}", error);
    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(result.tool_calls[0].name, "grep");

    let result = run("for _ in range(100000000):\n    pass\n", 20, &mut host);
    let error = result.error.expect("timeout error");
    assert_eq!(error.kind, CodeErrorKind::Timeout);

    println!("monty smoke: all scenarios passed");
}
