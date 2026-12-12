//! Size baseline for the M2 spike: the same catalog work without Monty.
//!
//! `cargo build -p xai-grok-codemode --release --example baseline`

use serde_json::json;
use xai_grok_codemode::{Catalog, CatalogTool, render_python_stubs};

fn main() {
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
    let catalog = Catalog::new(vec![read_file, grep]).expect("baseline catalog");
    print!("{}", render_python_stubs(&catalog));
}
