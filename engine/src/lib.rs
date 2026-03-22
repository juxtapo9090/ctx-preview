use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SMALL_OUTPUT_BYTES: usize = 4 * 1024;
pub const LARGE_OUTPUT_BYTES: usize = 64 * 1024;
pub const CHUNK_TEXT_BYTES: usize = 32 * 1024;
pub const CLIP_LINE_LIMIT: usize = 160;
pub const HEAD_TAIL_LINES: usize = 12;
pub const MAX_NOTABLE_LINES: usize = 20;
pub const MAX_FILE_LINES: usize = 8;
pub const MAX_WARNING_LINES: usize = 8;
pub const MAX_FAIL_LINES: usize = 12;
pub const DEFAULT_HOOK_MODE: &str = "auto";

static INTERACTIVE_SUSPECTS: &[&str] = &[
    "bash", "sh", "zsh", "fish", "vim", "nvim", "less", "more", "top", "htop",
];

static ERROR_ONLY_COMMAND_MARKERS: &[&str] = &[
    "pytest",
    "cargo test",
    "npm test",
    "pnpm test",
    "vitest",
    "ruff",
    "mypy",
    "tsc",
    "eslint",
];

static TEST_COMMAND_MARKERS: &[&str] = &[
    "pytest",
    "cargo test",
    "npm test",
    "pnpm test",
    "vitest",
    "jest",
    "go test",
    "bun test",
    "phpunit",
    "rspec",
];

static COMPILER_COMMAND_MARKERS: &[&str] = &[
    "tsc",
    "mypy",
    "ruff check",
    "eslint",
    "cargo check",
    "cargo build",
    "go build",
    "gcc",
    "clang",
];

static GIT_COMMAND_MARKERS: &[&str] = &["git status", "git diff", "git log", "git show"];
static PACKAGE_COMMAND_MARKERS: &[&str] = &[
    "npm install",
    "npm update",
    "pnpm install",
    "pnpm update",
    "yarn install",
    "pip install",
    "cargo add",
    "cargo install",
];
static LOG_COMMAND_MARKERS: &[&str] = &["journalctl", "docker logs", "kubectl logs", "tail "];

static DEFAULT_REDACTIONS: Lazy<Vec<(Regex, &'static str)>> = Lazy::new(|| {
    vec![
        (
            Regex::new(r"(?i)(authorization:\s*bearer\s+)([^\s]+)").expect("regex"),
            "$1[REDACTED]",
        ),
        (
            Regex::new(r"(?i)(bearer\s+)([A-Za-z0-9._\-]+)").expect("regex"),
            "$1[REDACTED]",
        ),
        (
            Regex::new(r#"(?i)(api[_-]?key[=:]\s*)([^\s"']+)"#).expect("regex"),
            "$1[REDACTED]",
        ),
        (
            Regex::new(r#"(?i)(token[=:]\s*)([^\s"']+)"#).expect("regex"),
            "$1[REDACTED]",
        ),
    ]
});

static ERROR_ONLY_PATTERNS: Lazy<Vec<Regex>> = Lazy::new(|| {
    vec![
        Regex::new(r"(?i)\berror\b").expect("regex"),
        Regex::new(r"(?i)\bwarn(?:ing)?\b").expect("regex"),
        Regex::new(r"(?i)\bwarning\b").expect("regex"),
        Regex::new(r"(?i)\bfailed?\b").expect("regex"),
        Regex::new(r"(?i)\bexception\b").expect("regex"),
        Regex::new(r"(?i)\btraceback\b").expect("regex"),
    ]
});

static TEST_FAIL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\b(fail(?:ed)?|error)\b").expect("regex"));
static TEST_PASS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\bpassed?\b").expect("regex"));
static TEST_SKIP_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\bskipp?ed?\b").expect("regex"));
static WARNING_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\bwarn(?:ing)?\b").expect("regex"));
static FILE_ERROR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(^|\s)([^:\s]+\.[A-Za-z0-9_]+:\d+(?::\d+)?)").expect("regex"));
static DIFFSTAT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\|\s+\d+[ +\-]+$").expect("regex"));
static LOG_LEVEL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(trace|debug|info|warn(?:ing)?|error|fatal)\b").expect("regex")
});

#[derive(Debug, Deserialize)]
pub struct Request {
    pub action: String,
    #[serde(default)]
    pub execute: Option<ExecuteInput>,
    #[serde(default)]
    pub reduce: Option<ReduceInput>,
    #[serde(default)]
    pub capture: Option<CaptureInput>,
    #[serde(default)]
    pub argv: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
pub struct ExecuteInput {
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReduceInput {
    pub raw_command: String,
    pub requested_mode: String,
    pub display_mode: String,
    pub run_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct CaptureInput {
    pub exit_code: i32,
    pub duration_ms: i64,
    pub stdout_b64: String,
    pub stderr_b64: String,
    #[serde(default)]
    pub events: Vec<EventInput>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EventInput {
    pub seq: u64,
    pub stream: String,
    #[serde(rename = "data_b64")]
    pub data_b64: String,
}

#[derive(Debug, Clone)]
pub struct ChunkEvent {
    pub seq: u64,
    pub stream: String,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct CaptureResult {
    pub exit_code: i32,
    pub duration_ms: i64,
    pub events: Vec<ChunkEvent>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug, Serialize)]
pub struct ErrorResponse<'a> {
    pub error: &'a str,
}

#[derive(Debug, Serialize)]
pub struct DetectBypassResponse {
    pub bypass: bool,
}

#[derive(Debug, Serialize)]
pub struct ReduceOnlyResponse {
    pub chosen_mode: String,
    pub summary: String,
    pub reduced_summary: String,
}

#[derive(Debug, Serialize)]
pub struct ExecuteAndReduceResponse {
    pub exit_code: i32,
    pub duration_ms: i64,
    pub stdout_b64: String,
    pub stderr_b64: String,
    pub stdout_size: usize,
    pub stderr_size: usize,
    pub total_size: usize,
    pub events: Vec<EventOutput>,
    pub binary_output: bool,
    pub chosen_mode: String,
    pub summary: String,
    pub reduced_summary: String,
}

#[derive(Debug, Serialize)]
pub struct EventOutput {
    pub seq: u64,
    pub stream: String,
    #[serde(rename = "data_b64")]
    pub data_b64: String,
}

pub fn run(request: Request) -> Result<Value, String> {
    match request.action.as_str() {
        "detect_bypass" => {
            let argv = request.argv.ok_or_else(|| "missing argv".to_string())?;
            serde_json::to_value(DetectBypassResponse {
                bypass: should_bypass_capture(&argv),
            })
            .map_err(|err| err.to_string())
        }
        "reduce_only" => {
            let reduce = request.reduce.ok_or_else(|| "missing reduce".to_string())?;
            let capture = request
                .capture
                .ok_or_else(|| "missing capture".to_string())?;
            let capture = decode_capture(capture)?;
            let result = reduce_capture(&capture, &reduce, &[]);
            serde_json::to_value(result).map_err(|err| err.to_string())
        }
        "execute_and_reduce" => {
            let execute = request
                .execute
                .ok_or_else(|| "missing execute".to_string())?;
            let reduce = request.reduce.ok_or_else(|| "missing reduce".to_string())?;
            let display_cmd = execute.argv.clone();
            let capture = run_and_capture(execute)?;
            let reduced = reduce_capture(&capture, &reduce, &display_cmd);
            let response = ExecuteAndReduceResponse {
                exit_code: capture.exit_code,
                duration_ms: capture.duration_ms,
                stdout_b64: BASE64.encode(&capture.stdout),
                stderr_b64: BASE64.encode(&capture.stderr),
                stdout_size: capture.stdout.len(),
                stderr_size: capture.stderr.len(),
                total_size: capture.total_size(),
                events: capture
                    .events
                    .iter()
                    .map(|event| EventOutput {
                        seq: event.seq,
                        stream: event.stream.clone(),
                        data_b64: BASE64.encode(&event.data),
                    })
                    .collect(),
                binary_output: looks_binary(&capture.combined_output()),
                chosen_mode: reduced.chosen_mode,
                summary: reduced.summary,
                reduced_summary: reduced.reduced_summary,
            };
            serde_json::to_value(response).map_err(|err| err.to_string())
        }
        _ => Err(format!("unsupported action: {}", request.action)),
    }
}

fn decode_capture(input: CaptureInput) -> Result<CaptureResult, String> {
    let stdout = BASE64
        .decode(input.stdout_b64)
        .map_err(|err| format!("invalid stdout_b64: {err}"))?;
    let stderr = BASE64
        .decode(input.stderr_b64)
        .map_err(|err| format!("invalid stderr_b64: {err}"))?;
    let events = input
        .events
        .into_iter()
        .map(|event| {
            let data = BASE64
                .decode(event.data_b64)
                .map_err(|err| format!("invalid event data_b64: {err}"))?;
            Ok(ChunkEvent {
                seq: event.seq,
                stream: event.stream,
                data,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(CaptureResult {
        exit_code: input.exit_code,
        duration_ms: input.duration_ms,
        events,
        stdout,
        stderr,
    })
}

fn run_and_capture(input: ExecuteInput) -> Result<CaptureResult, String> {
    if input.argv.is_empty() {
        return Err("execute.argv must not be empty".to_string());
    }

    let mut command = Command::new(&input.argv[0]);
    if input.argv.len() > 1 {
        command.args(&input.argv[1..]);
    }
    if let Some(cwd) = &input.cwd {
        command.current_dir(cwd);
    }
    match &input.env {
        Some(env_map) => {
            command.env_clear();
            command.envs(env_map.iter());
        }
        None => {
            command.envs(std::env::vars());
        }
    }
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());

    let started = Instant::now();
    let mut child = command
        .spawn()
        .map_err(|err| format!("failed to spawn child: {err}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "missing child stdout".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "missing child stderr".to_string())?;

    enum StreamMessage {
        Chunk { stream: &'static str, data: Vec<u8> },
        Done,
        Error(String),
    }

    let (tx, rx) = mpsc::channel::<StreamMessage>();
    let spawn_reader = |mut reader: Box<dyn Read + Send>,
                        stream: &'static str,
                        tx: mpsc::Sender<StreamMessage>| {
        thread::spawn(move || {
            let mut buffer = vec![0_u8; CHUNK_TEXT_BYTES];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => {
                        let _ = tx.send(StreamMessage::Done);
                        break;
                    }
                    Ok(count) => {
                        let _ = tx.send(StreamMessage::Chunk {
                            stream,
                            data: buffer[..count].to_vec(),
                        });
                    }
                    Err(err) => {
                        let _ = tx.send(StreamMessage::Error(format!(
                            "failed reading {stream}: {err}"
                        )));
                        break;
                    }
                }
            }
        })
    };

    let stdout_handle = spawn_reader(Box::new(stdout), "stdout", tx.clone());
    let stderr_handle = spawn_reader(Box::new(stderr), "stderr", tx);

    let mut seq = 0_u64;
    let mut done_streams = 0_usize;
    let mut events = Vec::new();
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    while done_streams < 2 {
        match rx.recv() {
            Ok(StreamMessage::Chunk { stream, data }) => {
                seq += 1;
                if stream == "stdout" {
                    stdout_bytes.extend_from_slice(&data);
                } else {
                    stderr_bytes.extend_from_slice(&data);
                }
                events.push(ChunkEvent {
                    seq,
                    stream: stream.to_string(),
                    data,
                });
            }
            Ok(StreamMessage::Done) => {
                done_streams += 1;
            }
            Ok(StreamMessage::Error(err)) => {
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                let _ = child.wait();
                return Err(err);
            }
            Err(err) => {
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                let _ = child.wait();
                return Err(format!("capture channel failed: {err}"));
            }
        }
    }

    let _ = stdout_handle.join();
    let _ = stderr_handle.join();

    let status = child
        .wait()
        .map_err(|err| format!("failed waiting for child: {err}"))?;
    let duration_ms = started.elapsed().as_millis() as i64;
    let exit_code = status.code().unwrap_or(1);

    Ok(CaptureResult {
        exit_code,
        duration_ms,
        events,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
    })
}

fn reduce_capture(
    capture: &CaptureResult,
    reduce: &ReduceInput,
    executed_cmd: &[String],
) -> ReduceOnlyResponse {
    let chosen_mode =
        choose_hook_reducer_mode(&reduce.requested_mode, &reduce.raw_command, capture);
    let summary = build_display_summary(capture, reduce, executed_cmd);
    let reduced_summary =
        build_hook_reduced_summary(capture, reduce.run_id, &chosen_mode, executed_cmd);
    ReduceOnlyResponse {
        chosen_mode,
        summary,
        reduced_summary,
    }
}

fn build_display_summary(
    capture: &CaptureResult,
    reduce: &ReduceInput,
    executed_cmd: &[String],
) -> String {
    let combined = capture.combined_output();
    if looks_binary(&combined) {
        return build_binary_summary(capture, reduce.run_id, executed_cmd);
    }
    if reduce.display_mode == "summary" {
        return build_summary(
            executed_cmd,
            capture,
            reduce.run_id,
            &apply_redactions(&safe_decode(&combined)),
        );
    }
    safe_decode(&capture.interleaved_output()).into_owned()
}

fn choose_hook_reducer_mode(
    requested_mode: &str,
    raw_command: &str,
    capture: &CaptureResult,
) -> String {
    if looks_binary(&capture.combined_output()) {
        return "binary".to_string();
    }
    if requested_mode != DEFAULT_HOOK_MODE {
        return requested_mode.to_string();
    }
    let lowered = raw_command.to_lowercase();
    if let Some(family) = detect_command_family(&lowered) {
        return family.to_string();
    }
    if ERROR_ONLY_COMMAND_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
    {
        return "errors-only".to_string();
    }
    if summarize_json_shape(&safe_decode(&capture.combined_output())).is_some() {
        return "json-shape".to_string();
    }
    if capture.total_size() >= SMALL_OUTPUT_BYTES {
        return "head-tail".to_string();
    }
    "full".to_string()
}

fn build_hook_reduced_summary(
    capture: &CaptureResult,
    run_id: Option<i64>,
    mode: &str,
    executed_cmd: &[String],
) -> String {
    let combined = capture.combined_output();
    if mode == "binary" || looks_binary(&combined) {
        return build_binary_summary(capture, run_id, executed_cmd);
    }
    if mode == "full" {
        return apply_redactions(&safe_decode(&combined));
    }
    let combined_text = apply_redactions(&safe_decode(&combined));
    match mode {
        "head-tail" => build_head_tail_summary(capture, run_id, &combined_text),
        "errors-only" => build_errors_only_summary(capture, run_id),
        "json-shape" => build_json_shape_summary(capture, run_id, &combined_text),
        "test-summary" => build_test_summary(capture, run_id, &combined_text),
        "compiler-summary" => build_compiler_summary(capture, run_id, &combined_text),
        "git-summary" => build_git_summary(capture, run_id, &combined_text),
        "package-summary" => build_package_summary(capture, run_id, &combined_text),
        "log-summary" => build_log_summary(capture, run_id, &combined_text),
        _ => build_summary(executed_cmd, capture, run_id, &combined_text),
    }
}

fn build_head_tail_summary(capture: &CaptureResult, run_id: Option<i64>, text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let head = join_and_trim(
        lines
            .iter()
            .take(HEAD_TAIL_LINES)
            .copied()
            .map(clip_line)
            .collect(),
    );
    let tail = join_and_trim(
        lines
            .iter()
            .rev()
            .take(HEAD_TAIL_LINES)
            .copied()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(clip_line)
            .collect(),
    );
    let omitted = lines.len().saturating_sub(HEAD_TAIL_LINES * 2);
    let mut parts = vec![
        format!(
            "[ctx {}] mode=head-tail exit={} duration={}ms size={}",
            run_label(run_id),
            capture.exit_code,
            capture.duration_ms,
            format_bytes(Some(capture.total_size()))
        ),
        format!("lines: {}", lines.len()),
    ];
    if !head.is_empty() {
        parts.push("head:".to_string());
        parts.push(indent_block(&head));
    }
    if !tail.is_empty() && tail != head {
        parts.push("tail:".to_string());
        parts.push(indent_block(&tail));
    }
    if omitted > 0 {
        parts.push(format!("omitted_lines: {omitted}"));
    }
    append_retrieval_hints(&mut parts, run_id, capture, false, None, None);
    join_summary(parts)
}

fn build_errors_only_summary(capture: &CaptureResult, run_id: Option<i64>) -> String {
    let stderr_text = apply_redactions(&safe_decode(&capture.stderr));
    let stderr_lines: Vec<&str> = stderr_text.lines().collect();
    let mut matched_lines = Vec::new();
    for line in &stderr_lines {
        if ERROR_ONLY_PATTERNS
            .iter()
            .any(|pattern| pattern.is_match(line))
        {
            matched_lines.push(clip_line(line));
        }
    }
    if matched_lines.is_empty() && capture.exit_code != 0 {
        for line in stderr_lines.iter().rev().take(HEAD_TAIL_LINES).rev() {
            if !line.trim().is_empty() {
                matched_lines.push(clip_line(line));
            }
        }
    }
    if matched_lines.is_empty() {
        let status = if capture.exit_code == 0 {
            "success"
        } else {
            "nonzero_exit_without_error_lines"
        };
        let mut parts = vec![
            format!(
                "[ctx {}] mode=errors-only exit={} duration={}ms size={}",
                run_label(run_id),
                capture.exit_code,
                capture.duration_ms,
                format_bytes(Some(capture.total_size()))
            ),
            format!("status: {status}"),
        ];
        append_retrieval_hints(&mut parts, run_id, capture, false, None, None);
        return join_summary(parts);
    }

    let mut parts = vec![
        format!(
            "[ctx {}] mode=errors-only exit={} duration={}ms size={}",
            run_label(run_id),
            capture.exit_code,
            capture.duration_ms,
            format_bytes(Some(capture.total_size()))
        ),
        "notable_lines:".to_string(),
        indent_block(
            &matched_lines
                .into_iter()
                .take(MAX_NOTABLE_LINES)
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    ];
    append_retrieval_hints(&mut parts, run_id, capture, false, None, None);
    join_summary(parts)
}

fn build_json_shape_summary(capture: &CaptureResult, run_id: Option<i64>, text: &str) -> String {
    let mut parts = vec![format!(
        "[ctx {}] mode=json-shape exit={} duration={}ms size={}",
        run_label(run_id),
        capture.exit_code,
        capture.duration_ms,
        format_bytes(Some(capture.total_size()))
    )];
    match summarize_json_shape(text) {
        Some(shape) => {
            parts.push(shape);
            append_retrieval_hints(
                &mut parts,
                run_id,
                capture,
                false,
                Some("json-shape"),
                Some(text),
            );
            join_summary(parts)
        }
        None => {
            parts.push("json: unable to summarize; falling back to head/tail view".to_string());
            parts.push(
                build_head_tail_summary(capture, run_id, text)
                    .trim()
                    .to_string(),
            );
            join_summary(parts)
        }
    }
}

fn build_test_summary(capture: &CaptureResult, run_id: Option<i64>, text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let fail_lines = collect_matching_lines(&lines, &TEST_FAIL_RE, MAX_FAIL_LINES);
    let pass_count = count_matches(&lines, &TEST_PASS_RE);
    let fail_count = count_matches(&lines, &TEST_FAIL_RE);
    let skip_count = count_matches(&lines, &TEST_SKIP_RE);
    let mut parts = vec![
        format!(
            "[ctx {}] mode=test-summary exit={} duration={}ms size={}",
            run_label(run_id),
            capture.exit_code,
            capture.duration_ms,
            format_bytes(Some(capture.total_size()))
        ),
        format!("signals: pass_lines={pass_count} fail_lines={fail_count} skip_lines={skip_count}"),
    ];
    if fail_lines.is_empty() {
        let status = if capture.exit_code == 0 {
            "success"
        } else {
            "nonzero_exit_without_failure_lines"
        };
        parts.push(format!("status: {status}"));
    } else {
        parts.push("notable_failures:".to_string());
        parts.push(indent_block(&fail_lines.join("\n")));
    }
    append_retrieval_hints(
        &mut parts,
        run_id,
        capture,
        false,
        Some("test-summary"),
        None,
    );
    join_summary(parts)
}

fn build_compiler_summary(capture: &CaptureResult, run_id: Option<i64>, text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let error_lines = collect_matching_lines(&lines, &TEST_FAIL_RE, MAX_FAIL_LINES);
    let warning_lines = collect_matching_lines(&lines, &WARNING_RE, MAX_WARNING_LINES);
    let file_lines = unique_preserve_order(
        lines
            .iter()
            .filter(|line| FILE_ERROR_RE.is_match(line))
            .map(|line| clip_line(line))
            .collect(),
    )
    .into_iter()
    .take(MAX_FILE_LINES)
    .collect::<Vec<_>>();

    let mut parts = vec![
        format!(
            "[ctx {}] mode=compiler-summary exit={} duration={}ms size={}",
            run_label(run_id),
            capture.exit_code,
            capture.duration_ms,
            format_bytes(Some(capture.total_size()))
        ),
        format!(
            "signals: errors={} warnings={}",
            count_matches(&lines, &TEST_FAIL_RE),
            count_matches(&lines, &WARNING_RE)
        ),
    ];
    if !file_lines.is_empty() {
        parts.push("files:".to_string());
        parts.push(indent_block(&file_lines.join("\n")));
    }
    if !error_lines.is_empty() {
        parts.push("errors:".to_string());
        parts.push(indent_block(&error_lines.join("\n")));
    } else if !warning_lines.is_empty() {
        parts.push("warnings:".to_string());
        parts.push(indent_block(&warning_lines.join("\n")));
    } else {
        parts.push(
            build_head_tail_summary(capture, run_id, text)
                .trim()
                .to_string(),
        );
    }
    append_retrieval_hints(&mut parts, run_id, capture, false, None, None);
    join_summary(parts)
}

fn build_git_summary(capture: &CaptureResult, run_id: Option<i64>, text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .filter_map(|line| {
            if line.trim().is_empty() {
                None
            } else {
                Some(line.trim_end().to_string())
            }
        })
        .collect();
    let short_status = lines
        .iter()
        .filter(|line| line.len() >= 2 && (!line[..2].trim().is_empty() || line.starts_with("??")))
        .cloned()
        .collect::<Vec<_>>();
    let diffstat = lines
        .iter()
        .filter(|line| DIFFSTAT_RE.is_match(line))
        .map(|line| clip_line(line))
        .collect::<Vec<_>>();
    let branch_lines = lines
        .iter()
        .filter(|line| line.starts_with("##") || line.to_lowercase().starts_with("on branch "))
        .map(|line| clip_line(line))
        .collect::<Vec<_>>();

    let mut parts = vec![format!(
        "[ctx {}] mode=git-summary exit={} duration={}ms size={}",
        run_label(run_id),
        capture.exit_code,
        capture.duration_ms,
        format_bytes(Some(capture.total_size()))
    )];
    if !branch_lines.is_empty() {
        parts.push("branch:".to_string());
        parts.push(indent_block(
            &branch_lines
                .into_iter()
                .take(3)
                .collect::<Vec<_>>()
                .join("\n"),
        ));
    }
    if !short_status.is_empty() {
        let counts = summarize_git_status(&short_status);
        let counts_text = counts
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(label, count)| format!("{label}={count}"))
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("status_counts: {counts_text}"));
        parts.push("files:".to_string());
        parts.push(indent_block(
            &short_status
                .iter()
                .take(HEAD_TAIL_LINES)
                .map(|line| clip_line(line))
                .collect::<Vec<_>>()
                .join("\n"),
        ));
    } else if !diffstat.is_empty() {
        parts.push("diffstat:".to_string());
        parts.push(indent_block(
            &diffstat
                .into_iter()
                .take(HEAD_TAIL_LINES)
                .collect::<Vec<_>>()
                .join("\n"),
        ));
    } else {
        parts.push(
            build_head_tail_summary(capture, run_id, text)
                .trim()
                .to_string(),
        );
    }
    append_retrieval_hints(
        &mut parts,
        run_id,
        capture,
        false,
        Some("git-summary"),
        None,
    );
    join_summary(parts)
}

fn build_package_summary(capture: &CaptureResult, run_id: Option<i64>, text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let warning_lines = collect_matching_lines(&lines, &WARNING_RE, MAX_WARNING_LINES);
    let error_lines = collect_matching_lines(&lines, &TEST_FAIL_RE, MAX_WARNING_LINES);
    let changed_lines = lines
        .iter()
        .filter(|line| {
            let lowered = line.to_lowercase();
            [
                "added", "removed", "updated", "audited", "funding", "packages",
            ]
            .iter()
            .any(|token| lowered.contains(token))
        })
        .map(|line| clip_line(line))
        .take(10)
        .collect::<Vec<_>>();

    let mut parts = vec![
        format!(
            "[ctx {}] mode=package-summary exit={} duration={}ms size={}",
            run_label(run_id),
            capture.exit_code,
            capture.duration_ms,
            format_bytes(Some(capture.total_size()))
        ),
        format!(
            "signals: errors={} warnings={}",
            count_matches(&lines, &TEST_FAIL_RE),
            count_matches(&lines, &WARNING_RE)
        ),
    ];
    if !changed_lines.is_empty() {
        parts.push("changes:".to_string());
        parts.push(indent_block(&changed_lines.join("\n")));
    }
    if !error_lines.is_empty() {
        parts.push("errors:".to_string());
        parts.push(indent_block(&error_lines.join("\n")));
    } else if !warning_lines.is_empty() {
        parts.push("warnings:".to_string());
        parts.push(indent_block(&warning_lines.join("\n")));
    }
    if changed_lines.is_empty() && error_lines.is_empty() && warning_lines.is_empty() {
        parts.push(
            build_head_tail_summary(capture, run_id, text)
                .trim()
                .to_string(),
        );
    }
    append_retrieval_hints(&mut parts, run_id, capture, false, None, None);
    join_summary(parts)
}

fn build_log_summary(capture: &CaptureResult, run_id: Option<i64>, text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let notable = lines
        .iter()
        .filter(|line| LOG_LEVEL_RE.is_match(line))
        .map(|line| clip_line(line))
        .collect::<Vec<_>>();
    let mut counts = BTreeMap::from([
        ("trace".to_string(), 0_usize),
        ("debug".to_string(), 0_usize),
        ("info".to_string(), 0_usize),
        ("warn".to_string(), 0_usize),
        ("error".to_string(), 0_usize),
        ("fatal".to_string(), 0_usize),
    ]);
    for line in &lines {
        if let Some(mat) = LOG_LEVEL_RE.find(line) {
            let mut level = mat.as_str().to_lowercase();
            if level == "warning" {
                level = "warn".to_string();
            }
            *counts.entry(level).or_insert(0) += 1;
        }
    }
    let levels = counts
        .iter()
        .filter(|(_, count)| **count > 0)
        .map(|(level, count)| format!("{level}={count}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut parts = vec![
        format!(
            "[ctx {}] mode=log-summary exit={} duration={}ms size={}",
            run_label(run_id),
            capture.exit_code,
            capture.duration_ms,
            format_bytes(Some(capture.total_size()))
        ),
        format!("levels: {levels}"),
    ];
    if !notable.is_empty() {
        parts.push("recent_notable:".to_string());
        let keep = notable.len().saturating_sub(HEAD_TAIL_LINES);
        parts.push(indent_block(
            &notable
                .into_iter()
                .skip(keep)
                .collect::<Vec<_>>()
                .join("\n"),
        ));
    } else {
        parts.push(
            build_head_tail_summary(capture, run_id, text)
                .trim()
                .to_string(),
        );
    }
    append_retrieval_hints(&mut parts, run_id, capture, false, None, None);
    join_summary(parts)
}

fn summarize_json_shape(text: &str) -> Option<String> {
    let stripped = text.trim();
    if stripped.is_empty() {
        return None;
    }
    let payload: Value = serde_json::from_str(stripped).ok()?;
    match payload {
        Value::Object(map) => {
            let keys = map.keys().cloned().collect::<Vec<_>>();
            let preview = if keys.is_empty() {
                "(none)".to_string()
            } else {
                keys.iter().take(12).cloned().collect::<Vec<_>>().join(", ")
            };
            let nested_objects = map
                .values()
                .filter(|value| matches!(value, Value::Object(_)))
                .count();
            let nested_arrays = map
                .values()
                .filter(|value| matches!(value, Value::Array(_)))
                .count();
            Some(format!(
                "json: object keys={preview} total_keys={} nested_objects={nested_objects} nested_arrays={nested_arrays}",
                keys.len()
            ))
        }
        Value::Array(items) => {
            if items.is_empty() {
                Some("json: array len=0".to_string())
            } else if let Some(Value::Object(map)) = items.first() {
                let preview = if map.is_empty() {
                    "(none)".to_string()
                } else {
                    map.keys().take(12).cloned().collect::<Vec<_>>().join(", ")
                };
                Some(format!(
                    "json: array len={} first_type=object first_object_keys={preview}",
                    items.len()
                ))
            } else {
                Some(format!(
                    "json: array len={} first_type={}",
                    items.len(),
                    python_json_type_name(items.first().unwrap())
                ))
            }
        }
        scalar => Some(format!(
            "json: scalar type={}",
            python_json_type_name(&scalar)
        )),
    }
}

fn build_summary(
    cmd: &[String],
    capture: &CaptureResult,
    run_id: Option<i64>,
    redacted_text: &str,
) -> String {
    let header = format!(
        "[ctx {}] exit={} duration={}ms size={}",
        run_label(run_id),
        capture.exit_code,
        capture.duration_ms,
        format_bytes(Some(capture.total_size()))
    );
    let lines: Vec<&str> = redacted_text.lines().collect();
    let line_count = lines.len();
    let command_line = if cmd.is_empty() {
        "(captured command)".to_string()
    } else {
        shell_join(cmd)
    };

    if capture.total_size() < LARGE_OUTPUT_BYTES {
        let head = join_and_trim(lines.iter().take(8).copied().map(clip_line).collect());
        let tail = join_and_trim(
            lines
                .iter()
                .rev()
                .take(8)
                .copied()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(clip_line)
                .collect(),
        );
        let mut parts = vec![
            header,
            format!("cmd: {command_line}"),
            format!("lines: {line_count}"),
        ];
        if !head.is_empty() {
            parts.push("head:".to_string());
            parts.push(indent_block(&head));
        }
        if !tail.is_empty() && tail != head {
            parts.push("tail:".to_string());
            parts.push(indent_block(&tail));
        }
        append_retrieval_hints(&mut parts, run_id, capture, false, None, None);
        return join_summary(parts);
    }

    let structured = summarize_json_shape(redacted_text);
    let mut parts = vec![
        header,
        format!("cmd: {command_line}"),
        format!("indexed: full body stored for run {}", run_label(run_id)),
    ];
    if let Some(structured) = structured {
        parts.push(structured);
    }
    append_retrieval_hints(&mut parts, run_id, capture, true, None, None);
    join_summary(parts)
}

fn build_binary_summary(capture: &CaptureResult, run_id: Option<i64>, cmd: &[String]) -> String {
    let command_line = if cmd.is_empty() {
        "(captured command)".to_string()
    } else {
        shell_join(cmd)
    };
    join_summary(vec![
        format!(
            "[ctx {}] mode=binary exit={} duration={}ms size={}",
            run_label(run_id),
            capture.exit_code,
            capture.duration_ms,
            format_bytes(Some(capture.total_size()))
        ),
        format!("cmd: {command_line}"),
        "binary_output: body stored as metadata only; text indexing skipped".to_string(),
    ])
}

fn detect_command_family(lowered_command: &str) -> Option<&'static str> {
    if TEST_COMMAND_MARKERS
        .iter()
        .any(|marker| lowered_command.contains(marker))
    {
        return Some("test-summary");
    }
    if COMPILER_COMMAND_MARKERS
        .iter()
        .any(|marker| lowered_command.contains(marker))
    {
        return Some("compiler-summary");
    }
    if GIT_COMMAND_MARKERS
        .iter()
        .any(|marker| lowered_command.contains(marker))
    {
        return Some("git-summary");
    }
    if PACKAGE_COMMAND_MARKERS
        .iter()
        .any(|marker| lowered_command.contains(marker))
    {
        return Some("package-summary");
    }
    if LOG_COMMAND_MARKERS
        .iter()
        .any(|marker| lowered_command.contains(marker))
    {
        return Some("log-summary");
    }
    None
}

fn count_matches(lines: &[&str], pattern: &Regex) -> usize {
    lines.iter().filter(|line| pattern.is_match(line)).count()
}

fn collect_matching_lines(lines: &[&str], pattern: &Regex, limit: usize) -> Vec<String> {
    let mut collected = Vec::new();
    for line in lines {
        if !pattern.is_match(line) {
            continue;
        }
        let clipped = clip_line(line);
        if collected.contains(&clipped) {
            continue;
        }
        collected.push(clipped);
        if collected.len() >= limit {
            break;
        }
    }
    collected
}

fn unique_preserve_order(items: Vec<String>) -> Vec<String> {
    let mut seen = Vec::new();
    let mut ordered = Vec::new();
    for item in items {
        if seen.contains(&item) {
            continue;
        }
        seen.push(item.clone());
        ordered.push(item);
    }
    ordered
}

fn summarize_git_status(lines: &[String]) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::from([
        ("modified", 0_usize),
        ("added", 0_usize),
        ("deleted", 0_usize),
        ("renamed", 0_usize),
        ("copied", 0_usize),
        ("untracked", 0_usize),
        ("conflicted", 0_usize),
    ]);
    for line in lines {
        if line.starts_with("??") {
            *counts.entry("untracked").or_insert(0) += 1;
            continue;
        }
        let status = line.chars().take(2).collect::<String>();
        if status.contains('U') {
            *counts.entry("conflicted").or_insert(0) += 1;
        }
        if status.contains('M') {
            *counts.entry("modified").or_insert(0) += 1;
        }
        if status.contains('A') {
            *counts.entry("added").or_insert(0) += 1;
        }
        if status.contains('D') {
            *counts.entry("deleted").or_insert(0) += 1;
        }
        if status.contains('R') {
            *counts.entry("renamed").or_insert(0) += 1;
        }
        if status.contains('C') {
            *counts.entry("copied").or_insert(0) += 1;
        }
    }
    counts
}

fn append_retrieval_hints(
    parts: &mut Vec<String>,
    run_id: Option<i64>,
    capture: &CaptureResult,
    allow_placeholder: bool,
    hint_mode: Option<&str>,
    text: Option<&str>,
) {
    if let Some(run_id) = run_id {
        parts.push(format!("use: ctx show {run_id}"));
        if capture.total_size() >= LARGE_OUTPUT_BYTES {
            parts.extend(build_semantic_label_hints(run_id, hint_mode, text));
            parts.push(format!("search: ctx search --run {run_id} <query>"));
        }
        return;
    }
    if allow_placeholder {
        parts.push("use: ctx show <run-id>".to_string());
    }
}

fn build_semantic_label_hints(
    run_id: i64,
    hint_mode: Option<&str>,
    text: Option<&str>,
) -> Vec<String> {
    match hint_mode {
        Some("json-shape") => {
            let mut labels = build_json_label_hints(text);
            if labels.is_empty() {
                labels = vec![
                    "json.<key>".to_string(),
                    "json.array[start:end]".to_string(),
                ];
            }
            vec![
                format!("segments: ctx show {run_id} --segments --segment-type json"),
                format!(
                    "labels: {}",
                    labels.into_iter().take(4).collect::<Vec<_>>().join(", ")
                ),
            ]
        }
        Some("test-summary") => vec![
            format!("segments: ctx show {run_id} --segments --segment-type test"),
            "labels: failure, summary, test output".to_string(),
        ],
        Some("git-summary") => vec![
            format!("segments: ctx show {run_id} --segments --segment-type git"),
            "labels: branch, status, diffstat, context".to_string(),
        ],
        _ => Vec::new(),
    }
}

fn build_json_label_hints(text: Option<&str>) -> Vec<String> {
    let Some(text) = text else {
        return Vec::new();
    };
    let stripped = text.trim();
    if stripped.is_empty() {
        return Vec::new();
    }
    let Ok(payload) = serde_json::from_str::<Value>(stripped) else {
        return Vec::new();
    };
    match payload {
        Value::Object(map) => map
            .iter()
            .take(4)
            .map(|(key, value)| match value {
                Value::Object(inner) => {
                    if inner.len() <= 8 {
                        format!("json.{key}")
                    } else {
                        format!("json.{key}{{...}}")
                    }
                }
                Value::Array(_) => format!("json.{key}[...]"),
                _ => format!("json.{key}"),
            })
            .collect(),
        Value::Array(items) => {
            if items.is_empty() {
                vec!["json[0:0]".to_string()]
            } else if matches!(items.first(), Some(Value::Object(_))) {
                vec!["json[0:n]".to_string(), "json[0].<key>".to_string()]
            } else {
                vec!["json[0:n]".to_string()]
            }
        }
        _ => vec!["json".to_string()],
    }
}

pub fn should_bypass_capture(cmd: &[String]) -> bool {
    let Some(first) = cmd.first() else {
        return false;
    };
    let name = Path::new(first)
        .file_name()
        .unwrap_or_else(|| OsStr::new(first))
        .to_string_lossy();
    INTERACTIVE_SUSPECTS
        .iter()
        .any(|candidate| name == *candidate)
}

fn run_label(run_id: Option<i64>) -> String {
    run_id
        .map(|id| format!("#{id}"))
        .unwrap_or_else(|| "#pending".to_string())
}

fn join_summary(parts: Vec<String>) -> String {
    let mut summary = parts.join("\n");
    summary.push('\n');
    summary
}

fn join_and_trim(lines: Vec<String>) -> String {
    lines.join("\n").trim().to_string()
}

fn indent_block(text: &str) -> String {
    text.lines()
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn clip_line(text: &str) -> String {
    if text.chars().count() <= CLIP_LINE_LIMIT {
        return text.to_string();
    }
    let clipped = text
        .chars()
        .take(CLIP_LINE_LIMIT.saturating_sub(3))
        .collect::<String>();
    format!("{clipped}...")
}

pub fn safe_decode(data: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(data)
}

fn looks_binary(data: &[u8]) -> bool {
    if data.is_empty() {
        return false;
    }
    data.iter().take(4096).any(|byte| *byte == 0)
}

fn apply_redactions(text: &str) -> String {
    let mut redacted = text.to_string();
    for (pattern, replacement) in DEFAULT_REDACTIONS.iter() {
        redacted = pattern.replace_all(&redacted, *replacement).into_owned();
    }
    redacted
}

pub fn format_bytes(value: Option<usize>) -> String {
    let Some(value) = value else {
        return "0B".to_string();
    };
    let mut size = value as f64;
    let units = ["B", "KB", "MB", "GB"];
    for (index, unit) in units.iter().enumerate() {
        if size < 1024.0 || index == units.len() - 1 {
            if *unit == "B" {
                return format!("{}{}", size as usize, unit);
            }
            return format!("{size:.1}{unit}");
        }
        size /= 1024.0;
    }
    format!("{value}B")
}

fn python_json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) => {
            if number.is_i64() || number.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_string();
    }
    if arg
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || "@%_-+=:,./".contains(ch))
    {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', "'\"'\"'"))
}

impl CaptureResult {
    pub fn total_size(&self) -> usize {
        self.stdout.len() + self.stderr.len()
    }

    pub fn combined_output(&self) -> Vec<u8> {
        let mut combined = Vec::with_capacity(self.total_size());
        combined.extend_from_slice(&self.stdout);
        combined.extend_from_slice(&self.stderr);
        combined
    }

    pub fn interleaved_output(&self) -> Vec<u8> {
        let mut output = Vec::new();
        for event in &self.events {
            output.extend_from_slice(&event.data);
        }
        output
    }
}

pub fn read_request_from_stdin() -> Result<Request, String> {
    let mut input = String::new();
    io::stdin()
        .read_to_string(&mut input)
        .map_err(|err| format!("failed reading stdin: {err}"))?;
    serde_json::from_str(&input).map_err(|err| format!("invalid request JSON: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(stdout: &str, stderr: &str) -> CaptureResult {
        CaptureResult {
            exit_code: 1,
            duration_ms: 12,
            events: vec![
                ChunkEvent {
                    seq: 1,
                    stream: "stdout".to_string(),
                    data: stdout.as_bytes().to_vec(),
                },
                ChunkEvent {
                    seq: 2,
                    stream: "stderr".to_string(),
                    data: stderr.as_bytes().to_vec(),
                },
            ],
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[test]
    fn format_bytes_matches_python_style() {
        assert_eq!(format_bytes(None), "0B");
        assert_eq!(format_bytes(Some(0)), "0B");
        assert_eq!(format_bytes(Some(142)), "142B");
        assert_eq!(format_bytes(Some(4096)), "4.0KB");
        assert_eq!(format_bytes(Some(1_310_720)), "1.2MB");
    }

    #[test]
    fn shell_join_matches_python_quote_shape() {
        assert_eq!(
            shell_join(&["bash".into(), "-lc".into(), "echo hi".into()]),
            "bash -lc 'echo hi'"
        );
        assert_eq!(shell_join(&["".into()]), "''");
        assert_eq!(shell_join(&["a'b".into()]), "'a'\"'\"'b'");
    }

    #[test]
    fn auto_mode_prefers_json_shape() {
        let capture = capture("{\"a\":1}\n", "");
        assert_eq!(
            choose_hook_reducer_mode("auto", "python3 -c 'print(1)'", &capture),
            "json-shape"
        );
    }

    #[test]
    fn errors_only_uses_stderr() {
        let capture = capture("", "warning: nope\nall good\n");
        let summary = build_errors_only_summary(&capture, Some(7));
        assert!(summary.contains("warning: nope"));
        assert!(!summary.contains("all good"));
    }
}
