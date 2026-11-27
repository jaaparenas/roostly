//! Protocolo GUI ↔ daemon: framing, mensajes de control y resultados de attach.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const PROTOCOL_VERSION: u32 = 3;
pub const MAX_CONTROL_BYTES: usize = 64 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_INPUT_BYTES: usize = 1024 * 1024;
pub const MAX_ATTACH_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    Control = 0x01,
    Output = 0x02,
    Input = 0x03,
    AttachResult = 0x04,
}

impl FrameKind {
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0x01 => Some(Self::Control),
            0x02 => Some(Self::Output),
            0x03 => Some(Self::Input),
            0x04 => Some(Self::AttachResult),
            _ => None,
        }
    }

    pub fn max_payload(self) -> usize {
        match self {
            Self::Control => MAX_CONTROL_BYTES,
            Self::Output => MAX_OUTPUT_BYTES,
            Self::Input => MAX_INPUT_BYTES,
            Self::AttachResult => MAX_ATTACH_BYTES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub kind: FrameKind,
    pub len: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    pub payload: Vec<u8>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("tipo de frame desconocido: 0x{0:02x}")]
    UnknownKind(u8),
    #[error("frame {kind:?} demasiado grande: {len} > {max}")]
    TooLarge {
        kind: FrameKind,
        len: usize,
        max: usize,
    },
    #[error("payload truncado: esperaba {expected} bytes, quedan {actual}")]
    Truncated { expected: usize, actual: usize },
    #[error("bytes sobrantes al final del payload: {0}")]
    Trailing(usize),
    #[error("texto no válido en el payload: {0}")]
    Utf8(#[from] std::str::Utf8Error),
    #[error("UUID no válido en el payload")]
    InvalidUuid,
    #[error("JSON inválido en el payload: {0}")]
    Json(#[from] serde_json::Error),
}

impl FrameKind {
    fn check_len(self, len: usize) -> Result<(), ProtocolError> {
        let max = self.max_payload();
        if len > max {
            return Err(ProtocolError::TooLarge {
                kind: self,
                len,
                max,
            });
        }
        Ok(())
    }
}

pub fn write_frame<W: Write>(writer: &mut W, kind: FrameKind, payload: &[u8]) -> io::Result<()> {
    kind.check_len(payload.len())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    let len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "payload mayor que u32"))?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(&[kind as u8])?;
    writer.write_all(payload)?;
    writer.flush()
}

/// Lee un frame. `Ok(None)` significa EOF limpio antes del header.
pub fn read_frame<R: Read>(reader: &mut R) -> io::Result<Option<Frame>> {
    let mut header = [0_u8; 5];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }

    let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let kind = FrameKind::from_byte(header[4]).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("tipo de frame desconocido: 0x{:02x}", header[4]),
        )
    })?;
    kind.check_len(len)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;

    let mut payload = vec![0_u8; len];
    reader.read_exact(&mut payload)?;
    Ok(Some(Frame { kind, payload }))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: Uuid,
    pub pid: u32,
    pub shell: String,
    pub cwd: PathBuf,
    pub rows: u16,
    pub cols: u16,
    pub created_at: i64,
    pub updated_at: i64,
    pub state: SessionStatus,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Running,
    Exited { code: Option<i32> },
    Failed { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEvent {
    pub session: Uuid,
    pub event_id: Uuid,
    pub timestamp: i64,
    pub source: EventSource,
    pub kind: AgentEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventSource {
    pub origin: SourceOrigin,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceOrigin {
    Hook,
    Adapter,
    Helper,
    Heuristic,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEventKind {
    Attention(AttentionEvent),
    AttentionClear { attention_id: Option<Uuid> },
    Activity { state: ActivityState },
    Usage(UsageEvent),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttentionEvent {
    pub attention_id: Uuid,
    pub kind: AttentionKind,
    pub message: String,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    NeedsConfirmation,
    NeedsInput,
    Error,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityState {
    Working,
    Idle,
    Done,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttentionState {
    pub event: AttentionEvent,
    pub session: Uuid,
    pub since: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageEvent {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRecord {
    pub id: Uuid,
    pub timestamp: i64,
    pub session: Uuid,
    pub label: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello {
        proto: u32,
        client: String,
    },
    ListSessions,
    CreateSession {
        request_id: u64,
        shell: String,
        cwd: Option<PathBuf>,
        inherit_cwd_from: Option<Uuid>,
        env: std::collections::BTreeMap<String, String>,
        rows: u16,
        cols: u16,
        #[serde(default)]
        label: String,
    },
    Attach {
        session: Uuid,
    },
    Detach {
        session: Uuid,
    },
    Resize {
        session: Uuid,
        rows: u16,
        cols: u16,
    },
    Kill {
        session: Uuid,
    },
    SetKnownSessions {
        ids: Vec<Uuid>,
    },
    AgentEvent {
        event: AgentEvent,
    },
    SetSessionLabel {
        session: Uuid,
        label: String,
    },
    DismissAttention {
        session: Uuid,
        attention_id: Uuid,
    },
    Snapshot {
        session: Uuid,
    },
    Ping {
        nonce: u64,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Welcome {
        proto: u32,
        daemon_version: String,
        pid: u32,
    },
    SessionList {
        sessions: Vec<SessionMeta>,
        saved: Vec<SessionMeta>,
    },
    Created {
        request_id: u64,
        meta: SessionMeta,
    },
    Resized {
        session: Uuid,
        rows: u16,
        cols: u16,
        seq: u64,
    },
    Exited {
        session: Uuid,
        code: Option<i32>,
    },
    Error {
        request_id: Option<u64>,
        code: ErrorCode,
        message: String,
    },
    Pong {
        nonce: u64,
    },
    ResyncNeeded {
        session: Uuid,
    },
    AgentEvent {
        event: AgentEvent,
    },
    AttentionUpdated {
        session: Uuid,
        state: Option<AttentionState>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Incompatible,
    NotFound,
    SpawnFailed,
    Forbidden,
    Internal,
    BadAgentEvent,
    RateLimited,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachResult {
    pub session: Uuid,
    pub end_seq: u64,
    pub rows: u16,
    pub cols: u16,
    /// Tamaño con el que se capturó `base` (puede diferir del actual tras un checkpoint).
    pub base_rows: u16,
    pub base_cols: u16,
    pub base: String,
    pub events: Vec<JournalEvent>,
    pub label: String,
    pub attention: Option<AttentionState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEvent {
    pub seq: u64,
    pub kind: JournalEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalEventKind {
    Output(Vec<u8>),
    Resize { rows: u16, cols: u16 },
}

const EVENT_OUTPUT: u8 = 0;
const EVENT_RESIZE: u8 = 1;

/// Frame `Output`: `[session:16][seq:8][bytes...]`.
pub fn encode_output(session: Uuid, seq: u64, bytes: &[u8]) -> Result<Vec<u8>, ProtocolError> {
    let total = 16 + 8 + bytes.len();
    if total > MAX_OUTPUT_BYTES {
        return Err(ProtocolError::TooLarge {
            kind: FrameKind::Output,
            len: total,
            max: MAX_OUTPUT_BYTES,
        });
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(session.as_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(out)
}

pub fn decode_output(payload: &[u8]) -> Result<(Uuid, u64, Vec<u8>), ProtocolError> {
    let mut cursor = Cursor::new(payload);
    let session = Uuid::from_slice(cursor.take(16)?).map_err(|_| ProtocolError::InvalidUuid)?;
    let seq = cursor.u64()?;
    let bytes = cursor.take(cursor.remaining())?.to_vec();
    Ok((session, seq, bytes))
}

/// Frame `Input`: `[session:16][bytes...]`.
pub fn encode_input(session: Uuid, bytes: &[u8]) -> Result<Vec<u8>, ProtocolError> {
    let total = 16 + bytes.len();
    if total > MAX_INPUT_BYTES {
        return Err(ProtocolError::TooLarge {
            kind: FrameKind::Input,
            len: total,
            max: MAX_INPUT_BYTES,
        });
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(session.as_bytes());
    out.extend_from_slice(bytes);
    Ok(out)
}

pub fn decode_input(payload: &[u8]) -> Result<(Uuid, Vec<u8>), ProtocolError> {
    let mut cursor = Cursor::new(payload);
    let session = Uuid::from_slice(cursor.take(16)?).map_err(|_| ProtocolError::InvalidUuid)?;
    let bytes = cursor.take(cursor.remaining())?.to_vec();
    Ok((session, bytes))
}

pub fn encode_attach_result(result: &AttachResult) -> Result<Vec<u8>, ProtocolError> {
    let base = result.base.as_bytes();
    let label = result.label.as_bytes();
    let attention = match &result.attention {
        Some(attention) => serde_json::to_vec(attention)?,
        None => Vec::new(),
    };
    let mut needed =
        16 + 8 + 2 + 2 + 2 + 2 + 4 + base.len() + 4 + 4 + label.len() + 4 + attention.len();
    for event in &result.events {
        needed += 8 + 1 + 4;
        needed += match &event.kind {
            JournalEventKind::Output(bytes) => bytes.len(),
            JournalEventKind::Resize { .. } => 4,
        };
    }
    if needed > MAX_ATTACH_BYTES {
        return Err(ProtocolError::TooLarge {
            kind: FrameKind::AttachResult,
            len: needed,
            max: MAX_ATTACH_BYTES,
        });
    }

    let mut out = Vec::with_capacity(needed);
    out.extend_from_slice(result.session.as_bytes());
    out.extend_from_slice(&result.end_seq.to_le_bytes());
    out.extend_from_slice(&result.rows.to_le_bytes());
    out.extend_from_slice(&result.cols.to_le_bytes());
    out.extend_from_slice(&result.base_rows.to_le_bytes());
    out.extend_from_slice(&result.base_cols.to_le_bytes());
    out.extend_from_slice(&(base.len() as u32).to_le_bytes());
    out.extend_from_slice(base);
    out.extend_from_slice(&(result.events.len() as u32).to_le_bytes());
    for event in &result.events {
        out.extend_from_slice(&event.seq.to_le_bytes());
        match &event.kind {
            JournalEventKind::Output(bytes) => {
                out.push(EVENT_OUTPUT);
                out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                out.extend_from_slice(bytes);
            }
            JournalEventKind::Resize { rows, cols } => {
                out.push(EVENT_RESIZE);
                out.extend_from_slice(&4_u32.to_le_bytes());
                out.extend_from_slice(&rows.to_le_bytes());
                out.extend_from_slice(&cols.to_le_bytes());
            }
        }
    }
    out.extend_from_slice(&(label.len() as u32).to_le_bytes());
    out.extend_from_slice(label);
    out.extend_from_slice(&(attention.len() as u32).to_le_bytes());
    out.extend_from_slice(&attention);
    Ok(out)
}

pub fn decode_attach_result(payload: &[u8]) -> Result<AttachResult, ProtocolError> {
    let mut cursor = Cursor::new(payload);
    let session = Uuid::from_slice(cursor.take(16)?).map_err(|_| ProtocolError::InvalidUuid)?;
    let end_seq = cursor.u64()?;
    let rows = cursor.u16()?;
    let cols = cursor.u16()?;
    let base_rows = cursor.u16()?;
    let base_cols = cursor.u16()?;
    let base_len = cursor.u32()? as usize;
    let base = std::str::from_utf8(cursor.take(base_len)?)?.to_owned();
    let event_count = cursor.u32()? as usize;
    let mut events = Vec::with_capacity(event_count.min(1024));
    for _ in 0..event_count {
        let seq = cursor.u64()?;
        let kind_byte = cursor.u8()?;
        let len = cursor.u32()? as usize;
        let body = cursor.take(len)?;
        let kind = match kind_byte {
            EVENT_OUTPUT => JournalEventKind::Output(body.to_vec()),
            EVENT_RESIZE => {
                if body.len() != 4 {
                    return Err(ProtocolError::Truncated {
                        expected: 4,
                        actual: body.len(),
                    });
                }
                JournalEventKind::Resize {
                    rows: u16::from_le_bytes([body[0], body[1]]),
                    cols: u16::from_le_bytes([body[2], body[3]]),
                }
            }
            other => return Err(ProtocolError::UnknownKind(other)),
        };
        events.push(JournalEvent { seq, kind });
    }
    let label_len = cursor.u32()? as usize;
    let label = std::str::from_utf8(cursor.take(label_len)?)?.to_owned();
    let attention_len = cursor.u32()? as usize;
    let attention = if attention_len == 0 {
        None
    } else {
        Some(serde_json::from_slice(cursor.take(attention_len)?)?)
    };
    if cursor.remaining() != 0 {
        return Err(ProtocolError::Trailing(cursor.remaining()));
    }
    Ok(AttachResult {
        session,
        end_seq,
        rows,
        cols,
        base_rows,
        base_cols,
        base,
        events,
        label,
        attention,
    })
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ProtocolError> {
        if self.remaining() < len {
            return Err(ProtocolError::Truncated {
                expected: len,
                actual: self.remaining(),
            });
        }
        let start = self.pos;
        self.pos += len;
        Ok(&self.data[start..self.pos])
    }

    fn u8(&mut self) -> Result<u8, ProtocolError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, ProtocolError> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, ProtocolError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, ProtocolError> {
        let bytes = self.take(8)?;
        let mut array = [0_u8; 8];
        array.copy_from_slice(bytes);
        Ok(u64::from_le_bytes(array))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip() {
        let mut buffer = Vec::new();
        write_frame(&mut buffer, FrameKind::Output, b"hola").unwrap();
        let mut cursor = buffer.as_slice();
        let frame = read_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(frame.kind, FrameKind::Output);
        assert_eq!(frame.payload, b"hola");
        assert!(read_frame(&mut cursor).unwrap().is_none());
    }

    #[test]
    fn empty_stream_is_clean_eof() {
        let mut empty: &[u8] = &[];
        assert!(read_frame(&mut empty).unwrap().is_none());
    }

    #[test]
    fn unknown_kind_is_rejected() {
        let mut buffer: &[u8] = &[0, 0, 0, 0, 0x7f];
        assert!(read_frame(&mut buffer).is_err());
    }

    #[test]
    fn oversized_control_is_rejected() {
        let mut buffer = Vec::new();
        let payload = vec![0_u8; MAX_CONTROL_BYTES + 1];
        assert!(write_frame(&mut buffer, FrameKind::Control, &payload).is_err());
    }

    #[test]
    fn attach_result_roundtrip() {
        let result = AttachResult {
            session: Uuid::new_v4(),
            end_seq: 42,
            rows: 37,
            cols: 96,
            base_rows: 24,
            base_cols: 80,
            base: "\x1b[2J\x1b[H hola".into(),
            label: "api".into(),
            attention: None,
            events: vec![
                JournalEvent {
                    seq: 43,
                    kind: JournalEventKind::Output(b"mundo\x1b[0m".to_vec()),
                },
                JournalEvent {
                    seq: 44,
                    kind: JournalEventKind::Resize {
                        rows: 40,
                        cols: 100,
                    },
                },
            ],
        };
        let encoded = encode_attach_result(&result).unwrap();
        assert_eq!(decode_attach_result(&encoded).unwrap(), result);
    }

    #[test]
    fn attach_result_trailing_bytes_are_rejected() {
        let result = AttachResult {
            session: Uuid::new_v4(),
            end_seq: 1,
            rows: 24,
            cols: 80,
            base_rows: 24,
            base_cols: 80,
            base: String::new(),
            label: "api".into(),
            attention: None,
            events: Vec::new(),
        };
        let mut encoded = encode_attach_result(&result).unwrap();
        encoded.push(0xff);
        assert!(matches!(
            decode_attach_result(&encoded),
            Err(ProtocolError::Trailing(1))
        ));
    }

    #[test]
    fn attach_result_truncation_is_rejected() {
        let result = AttachResult {
            session: Uuid::new_v4(),
            end_seq: 1,
            rows: 24,
            cols: 80,
            base_rows: 24,
            base_cols: 80,
            base: "base".into(),
            label: "api".into(),
            attention: None,
            events: vec![JournalEvent {
                seq: 2,
                kind: JournalEventKind::Output(b"x".to_vec()),
            }],
        };
        let encoded = encode_attach_result(&result).unwrap();
        assert!(matches!(
            decode_attach_result(&encoded[..encoded.len() - 1]),
            Err(ProtocolError::Truncated { .. })
        ));
    }

    #[test]
    fn control_messages_roundtrip_as_json() {
        let message = ClientMsg::CreateSession {
            request_id: 7,
            shell: "/bin/bash".into(),
            cwd: Some(PathBuf::from("/tmp")),
            inherit_cwd_from: None,
            env: [("TERM".to_owned(), "xterm-256color".to_owned())].into(),
            rows: 24,
            cols: 80,
            label: "api".into(),
        };
        let json = serde_json::to_vec(&message).unwrap();
        let back: ClientMsg = serde_json::from_slice(&json).unwrap();
        assert_eq!(message, back);
    }
}
