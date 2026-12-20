use super::*;
use crate::DEFAULT_TOOL_OUTPUT_BYTES;
use crate::implementations::grok_build::grep::{
    CONTENT_LINE_DEFAULT, DEFAULT_MAX_CHARS_PER_LINE, FILE_COUNT_DEFAULT, OutputMode,
};

#[test]
fn grep_timeout_output_is_error_with_guidance() {
    let out = grep_timeout_output(20);
    assert_eq!(out.exit_code, -1);
    assert_eq!(out.match_count, 0);
    assert!(out.file_matches.is_empty());
    let msg = String::from_utf8_lossy(&out.stdout);
    assert!(msg.contains("timed out after 20 seconds"), "msg: {msg}");
    assert!(msg.contains("did not complete in time"), "msg: {msg}");
    assert!(msg.contains("more specific path or pattern"), "msg: {msg}");
}

#[test]
fn test_parse_numbered_line_prefix() {
    assert_eq!(
        parse_numbered_line_prefix("123:content"),
        Some((123, ':', "content"))
    );
    assert_eq!(
        parse_numbered_line_prefix("45-context line"),
        Some((45, '-', "context line"))
    );
    assert_eq!(parse_numbered_line_prefix("not a match"), None);
    assert_eq!(parse_numbered_line_prefix(""), None);
}

#[test]
fn test_trim_line() {
    assert_eq!(trim_line("short", DEFAULT_MAX_CHARS_PER_LINE), "short");

    let long_line = "a".repeat(2000);
    let trimmed = trim_line(&long_line, DEFAULT_MAX_CHARS_PER_LINE);
    assert!(trimmed.len() < long_line.len());
    assert!(trimmed.contains("[... truncated"));
}

#[test]
fn test_parse_file_matches() {
    let lines: Vec<String> = vec![
        "src/main.rs",
        "10:fn main() {",
        "15:    println!(\"hello\");",
        "",
        "src/lib.rs",
        "5:pub fn greet() {",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    let matches = parse_file_matches(&lines, DEFAULT_MAX_CHARS_PER_LINE);
    let [first, second] = matches.as_slice() else {
        panic!("expected two file matches: {matches:?}");
    };
    assert_eq!(first.path, "src/main.rs");
    assert_eq!(first.matches.len(), 2);
    let Some(first_hit) = first.matches.first() else {
        panic!("expected a match in first file: {:?}", first.matches);
    };
    assert_eq!(first_hit.line_number, 10);
    assert_eq!(second.path, "src/lib.rs");
    assert_eq!(second.matches.len(), 1);
}

#[test]
fn test_count_matches() {
    let lines: Vec<String> = vec!["10:match", "11-context", "12:match", ""]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(count_matches(&lines), 2);
}

#[test]
fn test_format_content_output_not_truncated() {
    let lines: Vec<String> = vec!["src/main.rs", "10:fn main() {", ""]
        .into_iter()
        .map(String::from)
        .collect();

    let result = format_content_output(
        lines,
        false,
        DEFAULT_MAX_CHARS_PER_LINE,
        DEFAULT_TOOL_OUTPUT_BYTES,
    );
    assert!(result.starts_with("Found 1 matching lines"));
}

#[test]
fn test_format_content_output_truncated() {
    let lines: Vec<String> = vec!["src/main.rs", "10:fn main() {"]
        .into_iter()
        .map(String::from)
        .collect();

    let result = format_content_output(
        lines,
        true,
        DEFAULT_MAX_CHARS_PER_LINE,
        DEFAULT_TOOL_OUTPUT_BYTES,
    );
    assert!(result.starts_with("Found at least 1 matching lines"));
}

fn content_config(max_output_bytes: usize) -> GrepFormatConfig {
    GrepFormatConfig {
        output_mode: OutputMode::Content,
        effective_head_limit: CONTENT_LINE_DEFAULT,
        max_chars_per_line: DEFAULT_MAX_CHARS_PER_LINE,
        max_output_bytes,
        cwd_display: "/ws".to_string(),
    }
}

#[test]
fn definition_line_heuristic() {
    for line in [
        "pub fn read_file() {}",
        "pub(crate) async fn run() {}",
        "impl Foo {",
        "struct Config;",
        "enum Mode {",
        "trait Tool {}",
        "export async function foo() {",
        "export default class Foo {",
        "const Foo = () => {",
        "const Foo = async () => {",
        "let f = x => x",
        "def foo():",
        "class Foo:",
        "func (s *Server) Serve() {",
        "fun main() {}",
        "interface Foo {",
        "type Foo = string;",
        "macro_rules! foo {",
    ] {
        assert!(
            is_likely_definition_line(line),
            "expected definition line: {line}"
        );
    }
    for line in [
        "    return foo;",
        "const x = 1;",
        "let total = 0;",
        "// pub fn commented() {}",
        "foo.bar();",
        "    if x {",
    ] {
        assert!(
            !is_likely_definition_line(line),
            "expected non-definition line: {line}"
        );
    }
}

#[test]
fn read_next_footer_prefers_definition_line() {
    let raw = b"src/caller.rs\n10:    let value = helper();\n\nsrc/helper.rs\n1:pub fn helper() -> usize {\n";
    let out = finalize_grep(
        raw.to_vec(),
        false,
        Vec::new(),
        0,
        &content_config(DEFAULT_TOOL_OUTPUT_BYTES),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        stdout.contains("<workspace_result workspace_path=\"/ws\">\nFound 2 matching lines\n"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.ends_with("\n</workspace_result>\n→ Read src/helper.rs:1 (definition found)"),
        "stdout: {stdout}"
    );
    assert_eq!(out.file_matches.len(), 2);
    assert!(
        !out.file_matches
            .iter()
            .any(|file| file.path.contains("→ Read")),
        "footer must not pollute file_matches: {:?}",
        out.file_matches
    );
}

#[test]
fn read_next_footer_single_file_uses_only_match() {
    let raw = b"src/only.rs\n7:some text\n";
    let out = finalize_grep(
        raw.to_vec(),
        false,
        Vec::new(),
        0,
        &content_config(DEFAULT_TOOL_OUTPUT_BYTES),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.ends_with("\n</workspace_result>\n→ Read src/only.rs:7 (only match)"),
        "stdout: {stdout}"
    );
}

#[test]
fn read_next_footer_falls_back_to_best_match() {
    let raw = b"src/a.rs\n2:alpha\n\nsrc/b.rs\n5:beta\n";
    let out = finalize_grep(
        raw.to_vec(),
        false,
        Vec::new(),
        0,
        &content_config(DEFAULT_TOOL_OUTPUT_BYTES),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.ends_with("\n</workspace_result>\n→ Read src/a.rs:2 (best match)"),
        "stdout: {stdout}"
    );
}

#[test]
fn read_next_footer_absent_without_matches_and_for_non_content_modes() {
    let no_match = finalize_grep(
        Vec::new(),
        false,
        Vec::new(),
        1,
        &content_config(DEFAULT_TOOL_OUTPUT_BYTES),
    );
    let no_match = String::from_utf8_lossy(&no_match.stdout);
    assert!(no_match.contains("No matches found"), "{no_match}");
    assert!(!no_match.contains("→ Read"), "{no_match}");

    let files_cfg = GrepFormatConfig {
        output_mode: OutputMode::FilesWithMatches,
        effective_head_limit: FILE_COUNT_DEFAULT,
        max_chars_per_line: DEFAULT_MAX_CHARS_PER_LINE,
        max_output_bytes: DEFAULT_TOOL_OUTPUT_BYTES,
        cwd_display: "/ws".to_string(),
    };
    let files = finalize_grep(b"src/a.rs\n".to_vec(), false, Vec::new(), 0, &files_cfg);
    let files = String::from_utf8_lossy(&files.stdout);
    assert!(!files.contains("→ Read"), "{files}");

    let count_cfg = GrepFormatConfig {
        output_mode: OutputMode::Count,
        ..files_cfg
    };
    let count = finalize_grep(b"src/a.rs:2\n".to_vec(), false, Vec::new(), 0, &count_cfg);
    let count = String::from_utf8_lossy(&count.stdout);
    assert!(!count.contains("→ Read"), "{count}");
}

#[test]
fn read_next_footer_omitted_on_partial_timeout() {
    let out = grep_partial_timeout_output(
        b"src/a.rs\n1:fn a() {}\n".to_vec(),
        20,
        &content_config(DEFAULT_TOOL_OUTPUT_BYTES),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Ripgrep search timed out"), "{stdout}");
    assert!(!stdout.contains("→ Read"), "{stdout}");
}

#[test]
fn read_next_footer_stays_valid_when_output_is_truncated() {
    let out = finalize_grep(
        b"src/a.rs\n1:fn a() {}\n2:fn b() {}\n".to_vec(),
        true,
        Vec::new(),
        0,
        &content_config(DEFAULT_TOOL_OUTPUT_BYTES),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Found at least 2 matching lines"),
        "{stdout}"
    );
    assert!(
        stdout.ends_with("\n</workspace_result>\n→ Read src/a.rs:1 (only match)"),
        "stdout: {stdout}"
    );
}
