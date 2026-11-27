//! `roostly-notify` — puente local entre agentes de IA y el daemon.
//!
//! Nunca escribe en stdout: los hooks de los CLIs pueden interpretarlo.
//! En modo hook siempre sale con 0 para no bloquear al agente.

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use roostly_protocol::{
    ActivityState, AgentEvent, AgentEventKind, AttentionEvent, AttentionKind, ClientMsg,
    Confidence, EventSource, FrameKind, PROTOCOL_VERSION, SourceOrigin, UsageEvent, write_frame,
};
use serde_json::Value;
use uuid::Uuid;

fn main() {
    if let Err(error) = run()
        && (std::env::var_os("ROOSTLY_NOTIFY_DEBUG").is_some()
            || std::env::var_os("RUSTTERM_NOTIFY_DEBUG").is_some())
    {
        eprintln!("roostly-notify: {error:#}");
    }
}

fn run() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Ok(());
    }

    match args[0].as_str() {
        "attention" => {
            let kind = match flag(&args, "--kind").as_deref() {
                Some("input") => AttentionKind::NeedsInput,
                Some("error") => AttentionKind::Error,
                Some("done") => AttentionKind::Done,
                _ => AttentionKind::NeedsConfirmation,
            };
            let message =
                flag(&args, "--message").unwrap_or_else(|| "Agent needs attention".into());
            send_attention(kind, message, Confidence::High, "helper")?;
        }
        "clear" => {
            let attention_id = flag(&args, "--attention-id").and_then(|id| id.parse().ok());
            send_event(AgentEventKind::AttentionClear { attention_id }, "helper")?;
        }
        "activity" => {
            let state = match flag(&args, "--state").as_deref() {
                Some("idle") => ActivityState::Idle,
                Some("done") => ActivityState::Done,
                Some("error") => ActivityState::Error,
                _ => ActivityState::Working,
            };
            send_event(AgentEventKind::Activity { state }, "helper")?;
        }
        "usage" => {
            let input = flag(&args, "--input")
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0);
            let output = flag(&args, "--output")
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0);
            if input == 0 && output == 0 {
                return Ok(());
            }
            send_event(
                AgentEventKind::Usage(UsageEvent {
                    input_tokens: input,
                    output_tokens: output,
                    model: flag(&args, "--model"),
                    turn_id: flag(&args, "--turn"),
                }),
                "helper",
            )?;
        }
        "label" => {
            if let Some(label) = flag(&args, "--name") {
                send_label(&label)?;
            }
        }
        "hook" => {
            let provider = flag(&args, "--provider").unwrap_or_else(|| "claude".into());
            let Ok(input) = read_stdin_json() else {
                return Ok(());
            };
            match provider.as_str() {
                "claude" => claude_hook(&input)?,
                "codex" => codex_hook(&input)?,
                _ => {}
            }
        }
        "--json" => {
            if let Some(raw) = args.get(1) {
                let mut event: AgentEvent = serde_json::from_str(raw)?;
                if event.session.is_nil() {
                    event.session = session_id()?;
                }
                send_event_raw(event)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn session_id() -> anyhow::Result<Uuid> {
    let raw = std::env::var("ROOSTLY_SESSION_ID")
        .or_else(|_| std::env::var("RUSTTERM_SESSION_ID"))
        .map_err(|_| anyhow::anyhow!("ROOSTLY_SESSION_ID no definido"))?;
    Ok(raw.parse()?)
}

fn send_event(kind: AgentEventKind, source: &str) -> anyhow::Result<()> {
    let session = session_id()?;
    send_event_raw(AgentEvent {
        session,
        event_id: Uuid::new_v4(),
        timestamp: now(),
        source: EventSource {
            origin: SourceOrigin::Helper,
            name: source.into(),
        },
        kind,
    })
}

fn send_attention(
    kind: AttentionKind,
    message: String,
    confidence: Confidence,
    source: &str,
) -> anyhow::Result<()> {
    send_event(
        AgentEventKind::Attention(AttentionEvent {
            attention_id: Uuid::new_v4(),
            kind,
            message,
            confidence,
        }),
        source,
    )
}

fn send_event_raw(event: AgentEvent) -> anyhow::Result<()> {
    let socket = std::env::var_os("ROOSTLY_SOCKET")
        .or_else(|| std::env::var_os("RUSTTERM_SOCKET"))
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("ROOSTLY_SOCKET no definido"))?;
    let mut stream = UnixStream::connect(&socket)?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(1)))?;
    hello(&mut stream)?;
    let payload = serde_json::to_vec(&ClientMsg::AgentEvent { event })?;
    write_frame(&mut stream, FrameKind::Control, &payload)?;
    // No esperamos respuesta: el helper no debe bloquear al hook.
    Ok(())
}

fn send_label(label: &str) -> anyhow::Result<()> {
    let session = session_id()?;
    let socket = std::env::var_os("ROOSTLY_SOCKET")
        .or_else(|| std::env::var_os("RUSTTERM_SOCKET"))
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("ROOSTLY_SOCKET no definido"))?;
    let mut stream = UnixStream::connect(socket)?;
    hello(&mut stream)?;
    let payload = serde_json::to_vec(&ClientMsg::SetSessionLabel {
        session,
        label: label.to_owned(),
    })?;
    write_frame(&mut stream, FrameKind::Control, &payload)?;
    Ok(())
}

fn hello(stream: &mut UnixStream) -> anyhow::Result<()> {
    let payload = serde_json::to_vec(&ClientMsg::Hello {
        proto: PROTOCOL_VERSION,
        client: format!("roostly-notify/{}", env!("CARGO_PKG_VERSION")),
    })?;
    write_frame(stream, FrameKind::Control, &payload)?;
    Ok(())
}

fn read_stdin_json() -> anyhow::Result<Value> {
    let mut input = String::new();
    std::io::stdin()
        .take(1024 * 1024)
        .read_to_string(&mut input)?;
    Ok(serde_json::from_str(&input)?)
}

// ---------------------------------------------------------------------------
// Claude Code

fn claude_hook(input: &Value) -> anyhow::Result<()> {
    let event = input
        .get("hook_event_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let message = input
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("Claude needs your attention");

    match event {
        "Notification" => {
            let kind = match input.get("notification_type").and_then(Value::as_str) {
                Some("permission_prompt") => AttentionKind::NeedsConfirmation,
                Some("idle_prompt") => AttentionKind::NeedsInput,
                _ => return Ok(()),
            };
            send_attention(kind, message.to_owned(), Confidence::High, "claude-code")?;
        }
        "PermissionRequest" => {
            send_attention(
                AttentionKind::NeedsConfirmation,
                message.to_owned(),
                Confidence::Medium,
                "claude-code",
            )?;
        }
        "Stop" | "SessionEnd" => {
            send_usage_from_transcript(input, "claude-code")?;
            send_event(
                AgentEventKind::Activity {
                    state: if event == "Stop" {
                        ActivityState::Done
                    } else {
                        ActivityState::Idle
                    },
                },
                "claude-code",
            )?;
        }
        _ => {}
    }
    Ok(())
}

fn codex_hook(input: &Value) -> anyhow::Result<()> {
    let event = input
        .get("hook_event_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match event {
        event if event.contains("Permission") => {
            let message = input
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Codex needs approval");
            send_attention(
                AttentionKind::NeedsConfirmation,
                message.into(),
                Confidence::Medium,
                "codex",
            )?;
        }
        "Stop" => {
            send_codex_usage(input, "codex")?;
            send_event(
                AgentEventKind::Activity {
                    state: ActivityState::Done,
                },
                "codex",
            )?;
        }
        "SessionEnd" => {
            send_codex_usage(input, "codex")?;
            send_event(
                AgentEventKind::Activity {
                    state: ActivityState::Idle,
                },
                "codex",
            )?;
        }
        _ => {}
    }
    Ok(())
}

/// Codex puede mandar `transcript_path` o dejar que lo localicemos por `CODEX_THREAD_ID`.
fn codex_session_path(input: &Value) -> Option<PathBuf> {
    if let Some(path) = input.get("transcript_path").and_then(Value::as_str) {
        return Some(PathBuf::from(path));
    }
    let thread = std::env::var("CODEX_THREAD_ID").ok()?;
    let root = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".codex")))?
        .join("sessions");
    find_by_suffix(&root, &format!("{thread}.jsonl"), 5)
}

fn find_by_suffix(dir: &std::path::Path, suffix: &str, depth: usize) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    let mut entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries.iter().rev() {
        let path = entry.path();
        let name = entry.file_name();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if let Some(found) = find_by_suffix(&path, suffix, depth - 1) {
                return Some(found);
            }
        } else if name.to_string_lossy().ends_with(suffix) {
            return Some(path);
        }
    }
    None
}

fn send_codex_usage(input: &Value, source: &str) -> anyhow::Result<()> {
    let Some(path) = codex_session_path(input) else {
        return Ok(());
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return Ok(());
    };
    let session = session_id()?;
    let offset_path = adapter_offset_path(session, "codex");
    let start = read_offset(&offset_path, bytes.len());

    let (input_tokens, output_tokens) = codex_usage_from_bytes(&bytes, start);
    if input_tokens > 0 || output_tokens > 0 {
        send_event(
            AgentEventKind::Usage(UsageEvent {
                input_tokens,
                output_tokens,
                model: None,
                turn_id: None,
            }),
            source,
        )?;
    }
    write_offset(&offset_path, bytes.len())
}

fn codex_usage_from_bytes(bytes: &[u8], start: usize) -> (u64, u64) {
    let mut input_tokens = 0_u64;
    let mut output_tokens = 0_u64;
    for line in bytes[start..].split(|byte| *byte == b'\n') {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) != Some("event_msg") {
            continue;
        }
        let Some(payload) = value.get("payload") else {
            continue;
        };
        if payload.get("type").and_then(Value::as_str) != Some("token_count") {
            continue;
        }
        let Some(usage) = payload
            .get("info")
            .and_then(|info| info.get("last_token_usage"))
        else {
            continue;
        };
        input_tokens = input_tokens.saturating_add(
            usage
                .get("input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        );
        output_tokens = output_tokens.saturating_add(
            usage
                .get("output_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        );
    }
    (input_tokens, output_tokens)
}

fn send_usage_from_transcript(input: &Value, source: &str) -> anyhow::Result<()> {
    let Some(path) = input.get("transcript_path").and_then(Value::as_str) else {
        return Ok(());
    };
    let Ok(bytes) = std::fs::read(path) else {
        return Ok(());
    };
    let session = session_id()?;
    let offset_path = adapter_offset_path(session, "claude");
    let start = read_offset(&offset_path, bytes.len());
    let (input_tokens, output_tokens, model) = claude_usage_from_bytes(&bytes, start);

    if input_tokens > 0 || output_tokens > 0 {
        send_event(
            AgentEventKind::Usage(UsageEvent {
                input_tokens,
                output_tokens,
                model,
                turn_id: None,
            }),
            source,
        )?;
    }
    write_offset(&offset_path, bytes.len())
}

fn claude_usage_from_bytes(bytes: &[u8], start: usize) -> (u64, u64, Option<String>) {
    let mut input_tokens = 0_u64;
    let mut output_tokens = 0_u64;
    let mut model = None;
    for line in bytes[start..].split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(message) = value.get("message") else {
            continue;
        };
        if model.is_none() {
            model = message
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        let Some(usage) = message.get("usage") else {
            continue;
        };
        input_tokens = input_tokens.saturating_add(
            usage
                .get("input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        );
        output_tokens = output_tokens.saturating_add(
            usage
                .get("output_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        );
    }
    (input_tokens, output_tokens, model)
}

fn adapter_offset_path(session: Uuid, adapter: &str) -> PathBuf {
    let state_dir = std::env::var_os("ROOSTLY_STATE_DIR")
        .or_else(|| std::env::var_os("RUSTTERM_STATE_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    state_dir
        .join("adapters")
        .join(adapter)
        .join(format!("{session}.json"))
}

fn read_offset(path: &std::path::Path, len: usize) -> usize {
    let offset: usize = std::fs::read(path)
        .ok()
        .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
        .and_then(|value| value.get("offset").and_then(Value::as_u64))
        .unwrap_or(0) as usize;
    if offset <= len { offset } else { 0 }
}

fn write_offset(path: &std::path::Path, offset: usize) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(
        path,
        serde_json::to_vec(&serde_json::json!({ "offset": offset }))?,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_transcript_deltas() {
        let body = br#"{"type":"user","message":{"content":"hi"}}
{"type":"assistant","message":{"model":"claude-test","usage":{"input_tokens":12,"output_tokens":3}}}
{"type":"assistant","message":{"usage":{"input_tokens":8,"output_tokens":5}}}
"#;
        let (input, output, model) = claude_usage_from_bytes(body, 0);
        assert_eq!((input, output), (20, 8));
        assert_eq!(model.as_deref(), Some("claude-test"));
    }

    #[test]
    fn claude_transcript_respects_offset() {
        let first =
            br#"{"type":"assistant","message":{"usage":{"input_tokens":10,"output_tokens":1}}}
"#;
        let second =
            br#"{"type":"assistant","message":{"usage":{"input_tokens":7,"output_tokens":2}}}
"#;
        let mut body = first.to_vec();
        let offset = body.len();
        body.extend_from_slice(second);
        assert_eq!(claude_usage_from_bytes(&body, offset).0, 7);
    }

    #[test]
    fn codex_transcript_last_usage() {
        let body = br#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"output_tokens":20}}}}
{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":50,"output_tokens":7}}}}
{"type":"response_item","payload":{}}
"#;
        assert_eq!(codex_usage_from_bytes(body, 0), (150, 27));
    }

    #[test]
    fn codex_ignores_other_events() {
        let body = br#"{"type":"session_meta","payload":{"id":"x"}}
"#;
        assert_eq!(codex_usage_from_bytes(body, 0), (0, 0));
    }

    #[test]
    fn offset_reading_is_bounded() {
        let dir = std::env::temp_dir().join(format!("roostly-notify-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("offset.json");
        write_offset(&path, 42).unwrap();
        assert_eq!(read_offset(&path, 100), 42);
        assert_eq!(read_offset(&path, 10), 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
